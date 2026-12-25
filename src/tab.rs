//! Browser-process side of a page ("tab").
//!
//! The browser fetches documents and subresources and enforces the security
//! policy. Parsing, styling and layout of the untrusted page happen in a
//! separate, sandboxed renderer process (one per page), which hands back only
//! a validated display list. If the renderer crashes, hangs or sends garbage,
//! it is killed and an error page is shown; the browser keeps running.

use crate::forms::Submission;
use crate::ipc::{read_frame, write_frame, FromRenderer, ToRenderer, MAX_FRAME};
use crate::net::{self, Cancel};
use crate::net::{Dest, ScriptRequest};
use crate::network::ScriptResponse;
use crate::network::{Action, LogEntry, Nav, Network, MAX_STYLESHEETS};
use crate::page::{error_page, Page, Rendered};
use crate::page::{Host, Key};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

/// How long a renderer may take to lay out and paint a page.
const RENDERER_TIMEOUT: Duration = Duration::from_secs(20);
/// Time for parsing and styling on top of the page's network deadline.
const LOAD_EXTRA: Duration = Duration::from_secs(10);
/// Most subresource requests a renderer may make for one page. The network
/// service refuses anything past its own budget; a renderer that keeps
/// asking anyway is misbehaving.
const MAX_FETCHES: usize =
    MAX_STYLESHEETS + crate::js::MAX_SCRIPTS + crate::js::MAX_MODULES + crate::network::MAX_IMAGES * 2 + 8;
/// Longest a page with JavaScript may take to load before Brickle gives up
/// on its scripts and shows it without them.
const SCRIPT_LOAD_LIMIT: Duration = Duration::from_secs(15);
/// Bytes a renderer running scripts may send per exchange (script
/// requests carry bodies).
const SCRIPT_BYTES: usize = 16 * 1024 * 1024;
/// Bytes of pictures a renderer may hand over for decoding per exchange,
/// on top of its other messages.
const IMAGE_BYTES: usize = 64 * 1024 * 1024;
/// Messages a renderer may send per exchange.
const MAX_MESSAGES: usize = 2000;

/// The browser's [`Host`]: every request goes through the network service,
/// for the page the browser itself recorded (`page`).
struct NetHost<'a> {
    net: &'a mut Network,
    page: String,
    policy: crate::csp::Csp,
    /// The files you chose on the page (see [`Tab::uploads`]): a script's
    /// `FormData` may carry them, filled in here.
    uploads: Vec<(u32, usize, std::path::PathBuf)>,
}

impl Host for NetHost<'_> {
    fn stylesheet(
        &mut self,
        url: &str,
        integrity: &str,
        csp: &[Vec<String>],
        added: bool,
        nonce: Option<&str>,
    ) -> Result<String, String> {
        let mut lists = self.policy.style_sources(nonce);
        lists.extend_from_slice(csp);
        self.net
            .stylesheet_file(&self.page, url, integrity, added, &lists)
    }
    fn image_policy(&mut self, url: &str, added: bool, csp: &[Vec<String>]) -> Result<Vec<u8>, String> {
        let mut lists = self.policy.resource_sources(Dest::Image);
        lists.extend_from_slice(csp);
        self.net.image_policy(&self.page, url, added, &lists)
    }

    fn fetch(&mut self, url: &str, dest: Dest) -> Result<String, String> {
        if dest == Dest::Stylesheet {
            self.stylesheet(url, "", &[], false, None)
        } else {
            self.net.subresource(&self.page, url, dest)
        }
    }
    fn fetch_added(&mut self, url: &str, dest: Dest) -> Result<String, String> {
        if dest == Dest::Stylesheet {
            self.stylesheet(url, "", &[], true, None)
        } else {
            self.net.subresource_added(&self.page, url, dest)
        }
    }
    fn fetch_script(&mut self, url: &str, added: bool, csp: &[Vec<String>]) -> Result<String, String> {
        self.net.script_file(&self.page, url, added, csp)
    }
    fn fetch_module(&mut self, url: &str, added: bool, csp: &[Vec<String>]) -> Result<String, String> {
        self.net.module_file(&self.page, url, added, csp)
    }
    fn image(&mut self, url: &str) -> Result<Vec<u8>, String> {
        self.image_policy(url, false, &[])
    }
    fn image_added(&mut self, url: &str) -> Result<Vec<u8>, String> {
        self.image_policy(url, true, &[])
    }
    fn request(&mut self, url: &str, mut req: ScriptRequest) -> Result<ScriptResponse, String> {
        // A multipart body with placeholders for files you chose on this
        // page (a script's `FormData`): the files go in here.
        let multipart = req.headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("content-type")
                && v.trim().to_ascii_lowercase().starts_with("multipart/form-data")
        });
        if let (true, false, Some(body)) = (multipart, self.uploads.is_empty(), &req.body) {
            if body.contains("\u{1}brickle-upload-") {
                req.upload = Some(crate::network::fill_uploads(body, &self.uploads)?);
                req.body = None;
            }
        }
        self.net.script_request(&self.page, url, req)
    }
    fn set_cookie(&mut self, value: &str) {
        self.net.set_script_cookie(&self.page, value);
    }
    fn cookies(&mut self) -> String {
        self.net.script_cookies(&self.page)
    }
}

/// Console lines kept per tab.
const MAX_CONSOLE: usize = 1000;
/// Default window size for scripts when there's no window (command line).
pub const DEFAULT_VIEWPORT: (f32, f32) = (1024.0, 768.0);
/// Total bytes a renderer may send while a page loads (subresource
/// requests and the title): a few kilobytes is normal.
const LOAD_BYTES: usize = 1024 * 1024;

pub struct Tab {
    pub url: String,
    /// The page whose link opened this one (`None` if the user typed it).
    /// Kept so reload/back/forward re-apply the same security checks.
    pub opener: Option<String>,
    pub title: String,
    /// Every request made (or refused) for this page.
    pub log: Vec<LogEntry>,
    /// Set when this is a browser-generated warning page; its
    /// `brickle:proceed` link performs this action.
    pub interstitial: Option<Action>,
    /// The page's JavaScript runs (you allowed it for this site).
    pub scripts: bool,
    /// What the page's scripts wrote to the console.
    pub console: Vec<String>,
    /// Details of your browser the page's scripts read, of those
    /// fingerprinting scripts collect ([`crate::explain::FINGERPRINT`]).
    pub read: std::collections::BTreeSet<&'static str>,
    /// A navigation the page's scripts asked for while loading.
    pub script_navigate: Option<String>,
    /// Your text size, used when rendering.
    pub text_scale: f32,
    /// Size of the tab bar's text in px, so the renderer can draw the
    /// title for it (0 = no title wanted).
    pub title_px: f32,
    /// The form submission this page answers, if loading it again means
    /// sending the form again (a POST that wasn't redirected).
    pub resubmit: Option<Submission>,
    /// Files you chose for the page's file fields, by field. Only the
    /// browser reads them, when a form sends them.
    chosen: std::collections::HashMap<u32, Vec<std::path::PathBuf>>,
    backend: Backend,
    policy: crate::csp::Csp,
}

/// What a click on a page did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Click {
    /// A script called `preventDefault()`: don't follow the link.
    pub prevented: bool,
    /// The page changed and needs rendering again.
    pub changed: bool,
    /// A script asked to go somewhere.
    pub navigate: Option<String>,
    /// A form was submitted: go here (the browser checks it like any
    /// navigation).
    pub submit: Option<Submission>,
    /// A form control has the keyboard.
    pub focus: bool,
    /// Text copied or cut from a field, for the clipboard (only after a
    /// Copy or Cut key, and at most [`MAX_COPIED`] bytes).
    pub copied: Option<String>,
    /// A form wasn't sent: what's wrong with a field, cleaned up and
    /// shortened (a page can set its own message).
    pub invalid: Option<String>,
    /// You clicked a file field: ask for a file (only ever after a click).
    pub choose_file: Option<crate::forms::FileAsk>,
}

/// Largest file you can send with a form.
pub const MAX_UPLOAD: u64 = 64 * 1024 * 1024;

/// One file you chose, checked: what the page may know of it.
fn chosen_file(path: &std::path::Path) -> Result<crate::forms::ChosenFile, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Can't read {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} isn't a file.", path.display()));
    }
    if meta.len() > MAX_UPLOAD {
        return Err(format!(
            "{} is too large to send (over {} MB).",
            path.display(),
            MAX_UPLOAD >> 20
        ));
    }
    let name: String = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(255)
        .collect();
    Ok(crate::forms::ChosenFile {
        mime: mime_of(&name).into(),
        name,
        size: meta.len(),
    })
}

/// A file's type, from its name, for the page and the form that sends it.
fn mime_of(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "zip" => "application/zip",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

/// Longest form-validation message shown.
pub const MAX_INVALID: usize = 200;

/// A validation message as the window shows it: one line of plain text,
/// at most [`MAX_INVALID`] characters.
fn accept_invalid(m: Option<String>) -> Option<String> {
    let m = m?;
    let line: String = crate::select::clean(&m)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if line.is_empty() {
        return None;
    }
    Some(if line.chars().count() > MAX_INVALID {
        line.chars()
            .take(MAX_INVALID - 1)
            .chain(std::iter::once('…'))
            .collect()
    } else {
        line
    })
}

/// Most text a page may hand the clipboard from one Copy or Cut.
pub const MAX_COPIED: usize = 1024 * 1024;

/// What of a renderer's copied text goes on the clipboard: nothing unless
/// you pressed Copy or Cut (`asked`), nothing too large, and never the
/// invisible characters page selections lose too.
fn accept_copied(copied: Option<String>, asked: bool) -> Option<String> {
    copied
        .filter(|c| asked && c.len() <= MAX_COPIED)
        .map(|c| crate::select::clean(&c))
}

/// Something you did to a page.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// A click at a page-space point.
    Click(f32, f32),
    Type(String),
    Key(Key),
    /// Scroll inside the box for a node by (dx, dy).
    Scroll {
        uid: u32,
        dx: f32,
        dy: f32,
    },
    /// The page is scrolled to show page-space `top..bottom` (lazy images
    /// near it are loaded).
    Reveal {
        top: f32,
        bottom: f32,
    },
    /// You dragged in the focused field to a page-space point (or, with
    /// `word`, double-clicked there).
    Select {
        x: f32,
        y: f32,
        word: bool,
    },
    /// You chose these files for a file field (in the browser's own dialog).
    Chose {
        field: u32,
        paths: Vec<std::path::PathBuf>,
    },
}

/// What the renderer reported when a page loaded.
struct Loaded {
    title: String,
    navigate: Option<String>,
    console: Vec<String>,
    read: Vec<String>,
}

enum Backend {
    Sandboxed(Renderer),
    InProcess(Box<Page>),
    Failed(String),
}

impl Tab {
    /// Bind future renderer exchanges to the UI's current document token.
    pub fn set_cancel(&mut self, cancel: Cancel) {
        if let Backend::Sandboxed(renderer) = &mut self.backend {
            renderer.cancel = cancel;
        }
    }

    /// Keep the names the renderer says scripts read, if they're ones
    /// Brickle watches (it's only told, so it only believes known names).
    fn note_read(&mut self, read: Vec<String>) {
        for name in read {
            if let Some((n, _)) = crate::explain::FINGERPRINT.iter().find(|(n, _)| *n == name) {
                self.read.insert(n);
            }
        }
    }

    /// Navigate to `url`. `from` is the page that linked here, if any.
    pub fn open(net: &mut Network, url: &str, from: Option<&str>, sandbox: bool) -> Tab {
        Tab::open_sized(net, url, from, sandbox, DEFAULT_VIEWPORT)
    }

    /// [`Tab::open`] for a window of this size.
    pub fn open_sized(
        net: &mut Network,
        url: &str,
        from: Option<&str>,
        sandbox: bool,
        viewport: (f32, f32),
    ) -> Tab {
        let nav = net.navigate(url, from);
        Tab::from_nav(net, nav, from, sandbox, viewport)
    }

    /// Submit a form from the page at `from` (the browser's own record of
    /// it) and open what comes back.
    pub fn submit(
        net: &mut Network,
        sub: &Submission,
        from: Option<&str>,
        sandbox: bool,
        viewport: (f32, f32),
    ) -> Tab {
        let nav = net.submit_form(sub, from);
        let posted = net.document_posted();
        let mut tab = Tab::from_nav(net, nav, from, sandbox, viewport);
        if posted && tab.interstitial.is_none() {
            tab.resubmit = Some(sub.clone());
        }
        tab
    }

    fn from_nav(net: &mut Network, nav: Nav, from: Option<&str>, sandbox: bool, viewport: (f32, f32)) -> Tab {
        match nav {
            Nav::Page { url, html, csp } => {
                Tab::with_html_csp(net, &url, from, &html, sandbox, viewport, &csp)
            }
            Nav::Interstitial { url, html, action } => {
                // Our own trusted HTML: no renderer or subresources needed.
                let page = Page::trusted(&url, &html);
                Tab {
                    url: url.clone(),
                    opener: from.map(str::to_string),
                    title: page.title.clone(),
                    log: net.take_log(),
                    interstitial: Some(action),
                    scripts: false,
                    console: vec![],
                    read: Default::default(),
                    script_navigate: None,
                    policy: crate::csp::Csp::new(&url),
                    backend: Backend::InProcess(Box::new(page)),
                    text_scale: 1.0,
                    title_px: 0.0,
                    resubmit: None,
                    chosen: Default::default(),
                }
            }
        }
    }

    /// Show `html` as the document at `url`.
    pub fn with_html(net: &mut Network, url: &str, from: Option<&str>, html: &str, sandbox: bool) -> Tab {
        Tab::with_html_sized(net, url, from, html, sandbox, DEFAULT_VIEWPORT)
    }

    pub fn with_html_sized(
        net: &mut Network,
        url: &str,
        from: Option<&str>,
        html: &str,
        sandbox: bool,
        viewport: (f32, f32),
    ) -> Tab {
        Tab::with_html_csp(net, url, from, html, sandbox, viewport, &[])
    }

    /// `csp`: the page's `Content-Security-Policy` headers, which its
    /// scripts are held to.
    #[allow(clippy::too_many_arguments)]
    pub fn with_html_csp(
        net: &mut Network,
        url: &str,
        from: Option<&str>,
        html: &str,
        sandbox: bool,
        viewport: (f32, f32),
        csp: &[String],
    ) -> Tab {
        // JavaScript only in the sandboxed renderer, and only where you
        // allowed it.
        let scripts = sandbox && net.scripts_allowed(url);
        let mut tab = Tab {
            url: url.to_string(),
            opener: from.map(str::to_string),
            title: String::new(),
            log: Vec::new(),
            interstitial: None,
            scripts,
            console: vec![],
            read: Default::default(),
            script_navigate: None,
            backend: Backend::Failed(String::new()),
            policy: crate::csp::Csp::from_headers(url, csp),
            text_scale: 1.0,
            title_px: 0.0,
            resubmit: None,
            chosen: Default::default(),
        };
        let blocker_css = net.cosmetic_css(url);
        if !sandbox {
            let mut host = NetHost {
                net,
                page: url.to_string(),
                policy: crate::csp::Csp::from_headers(url, csp),
                uploads: Vec::new(),
            };
            let mut page = Page::parse_with_policy(url, html, &blocker_css, csp, &mut host);
            let sources = page.image_sources();
            page.load_images(&mut |u, added| host.image_policy(u, added, &sources));
            tab.title = page.title.clone();
            tab.backend = Backend::InProcess(Box::new(page));
            tab.log = net.take_log();
            return tab;
        }
        let mut result = load_sandboxed(net, url, html, &blocker_css, scripts, viewport, csp);
        if scripts && result.is_err() && !net.cancel.is_cancelled() {
            // Scripts hung or crashed the renderer: show the page without
            // them rather than not at all.
            let why = result.as_ref().err().cloned().unwrap_or_default();
            net.restart_page_budget();
            result = load_sandboxed(net, url, html, &blocker_css, false, viewport, csp);
            tab.scripts = false;
            tab.console.push(format!(
                "[brickle] JavaScript failed ({why}); showing the page without it"
            ));
        }
        match result {
            Ok((r, loaded)) => {
                tab.title = loaded.title;
                tab.script_navigate = loaded.navigate;
                tab.console.extend(loaded.console);
                tab.note_read(loaded.read);
                tab.backend = Backend::Sandboxed(r);
            }
            Err(e) => tab.backend = Backend::Failed(e),
        }
        tab.log = net.take_log();
        tab
    }

    /// Tell the page you clicked at page-space point (x, y), so its scripts
    /// and form controls can react. The caller follows the link under the
    /// click (if any) unless a script prevented it.
    pub fn click(&mut self, net: &mut Network, x: f32, y: f32) -> Click {
        self.interact(net, Input::Click(x, y))
    }

    /// A form the page sends is held to its `form-action` (the browser's
    /// record of it): here for where it goes first, by the network at
    /// every redirect after.
    fn check_form(&self, click: &mut Click) {
        let Some(sub) = click.submit.as_mut() else { return };
        sub.form_action = self.policy.form_action_sources();
        sub.files = self.uploads();
        if !self.policy.form_action(&sub.url) {
            click.invalid = Some(format!(
                "This page's security policy doesn't allow sending the form to {}",
                crate::filter::host_of(&sub.url)
            ));
            click.submit = None;
        }
    }

    /// A click, typing or a key press on the page.
    pub fn interact(&mut self, net: &mut Network, input: Input) -> Click {
        // Only a click of yours on a file field opens the file dialog.
        let clicked = matches!(input, Input::Click(..));
        let mut click = self.interact_inner(net, input);
        if !clicked {
            click.choose_file = None;
        }
        click
    }

    /// The files you chose on this page, by field and index (see
    /// [`crate::forms::upload_token`]).
    fn uploads(&self) -> Vec<(u32, usize, std::path::PathBuf)> {
        self.chosen
            .iter()
            .flat_map(|(f, ps)| ps.iter().enumerate().map(|(i, p)| (*f, i, p.clone())))
            .collect()
    }

    /// Files you chose for a field: checked here, kept by the browser; the
    /// page is told their names, sizes and types.
    fn chosen_files(
        &mut self,
        field: u32,
        paths: &[std::path::PathBuf],
    ) -> Result<Vec<crate::forms::ChosenFile>, String> {
        if paths.len() > crate::forms::MAX_FILES {
            return Err(format!("Choose at most {} files.", crate::forms::MAX_FILES));
        }
        let mut out = Vec::with_capacity(paths.len());
        let mut total = 0;
        for path in paths {
            let file = chosen_file(path)?;
            total += file.size;
            if total > MAX_UPLOAD {
                return Err(format!(
                    "Those files are too large to send (over {} MB together).",
                    MAX_UPLOAD >> 20
                ));
            }
            out.push(file);
        }
        self.chosen.insert(field, paths.to_vec());
        Ok(out)
    }

    fn interact_inner(&mut self, net: &mut Network, input: Input) -> Click {
        let uploads = self.uploads();
        let mut chosen = Vec::new();
        if let Input::Chose { field, paths } = &input {
            match self.chosen_files(*field, paths) {
                Ok(files) => chosen = files,
                Err(e) => {
                    return Click {
                        invalid: accept_invalid(Some(e)),
                        ..Click::default()
                    }
                }
            }
        }
        let r = match &mut self.backend {
            Backend::Failed(_) => return Click::default(),
            Backend::InProcess(page) => {
                let until = Instant::now() + crate::js::EVENT_BUDGET;
                let copy_key = matches!(input, Input::Key(Key::Copy | Key::Cut));
                let done = match input {
                    Input::Click(x, y) => page.click_at(None, x, y, until),
                    Input::Type(t) => page.type_text(None, &t),
                    Input::Key(k) => page.key(None, k),
                    Input::Scroll { uid, dx, dy } => page.scroll_box(None, uid, dx, dy),
                    Input::Select { x, y, word } => page.select_at(None, x, y, word),
                    Input::Chose { field, .. } => page.chose_file(None, field, chosen),
                    // Pages without scripts load every image at once.
                    Input::Reveal { .. } => crate::page::Interaction {
                        focus: page.focus.is_some(),
                        ..Default::default()
                    },
                };
                let mut click = Click {
                    prevented: done.prevented,
                    changed: done.changed,
                    navigate: None,
                    submit: done.submit,
                    focus: done.focus,
                    copied: accept_copied(done.copied, copy_key),
                    invalid: accept_invalid(done.invalid),
                    choose_file: done.choose_file,
                };
                self.check_form(&mut click);
                return click;
            }
            Backend::Sandboxed(r) => r,
        };
        let mut host = NetHost {
            net,
            page: self.url.clone(),
            policy: self.policy.clone(),
            uploads,
        };
        let copy_key = matches!(input, Input::Key(Key::Copy | Key::Cut));
        let msg = match input {
            Input::Click(x, y) => ToRenderer::Click { x, y },
            Input::Type(t) => ToRenderer::Type(t),
            Input::Key(k) => ToRenderer::Key(k),
            Input::Scroll { uid, dx, dy } => ToRenderer::Scroll { uid, dx, dy },
            Input::Reveal { top, bottom } => ToRenderer::Reveal { top, bottom },
            Input::Select { x, y, word } => ToRenderer::Select { x, y, word },
            Input::Chose { field, .. } => ToRenderer::Chose { field, files: chosen },
        };
        let result = r.send(msg).and_then(|_| {
            match r.serve(Instant::now() + RENDERER_TIMEOUT, SCRIPT_BYTES, &mut host)? {
                FromRenderer::Clicked {
                    prevented,
                    changed,
                    navigate,
                    console,
                    submit,
                    focus,
                    copied,
                    read,
                    invalid,
                    choose_file,
                } => Ok((
                    Click {
                        prevented,
                        changed,
                        navigate,
                        submit,
                        focus,
                        copied: accept_copied(copied, copy_key),
                        invalid: accept_invalid(invalid),
                        choose_file,
                    },
                    console,
                    read,
                )),
                _ => Err(r.kill("renderer sent an unexpected message and was killed")),
            }
        });
        match result {
            Ok((mut click, console, read)) => {
                self.check_form(&mut click);
                let room = MAX_CONSOLE.saturating_sub(self.console.len());
                self.console.extend(console.into_iter().take(room));
                self.note_read(read);
                click
            }
            Err(e) => {
                self.backend = Backend::Failed(e);
                Click {
                    changed: true,
                    ..Click::default()
                }
            }
        }
    }

    pub fn render(&mut self, width: f32, height: f32) -> Rendered {
        let result = match &mut self.backend {
            Backend::InProcess(p) => {
                p.text_scale = self.text_scale;
                p.title_px = self.title_px;
                let out = p.render(width, height);
                // (Without the sandbox, images are decoded here anyway.)
                if p.redraw_svgs(&mut |b, want| crate::image::decode_at(b, Some(want))) {
                    return p.render(width, height);
                }
                return out;
            }
            Backend::Failed(e) => Err(e.clone()),
            Backend::Sandboxed(r) => r.render(width, height, self.text_scale, self.title_px),
        };
        result.unwrap_or_else(|e| {
            self.backend = Backend::Failed(e.clone());
            self.title = "Renderer error".into();
            crashed_page(&self.url, &e).render(width, height)
        })
    }

    pub fn dom(&mut self) -> Result<String, String> {
        match &mut self.backend {
            Backend::InProcess(p) => {
                let mut s = String::new();
                p.dom.dump(0, &mut s);
                Ok(s)
            }
            Backend::Failed(e) => Err(e.clone()),
            Backend::Sandboxed(r) => {
                r.send(ToRenderer::Dom)?;
                match r.recv(Instant::now() + RENDERER_TIMEOUT, &mut { MAX_FRAME })? {
                    FromRenderer::Dom(s) => Ok(s),
                    _ => Err(r.kill("renderer sent an unexpected message and was killed")),
                }
            }
        }
    }

    pub fn link_url(&self, href: &str) -> String {
        net::resolve(&self.url, href)
    }
}

fn crashed_page(url: &str, err: &str) -> Page {
    let msg = format!(
        "The page's renderer process failed: {err}. It ran in a sandbox, so the rest of the browser \
         is unaffected. Reload to try again, or run Brickle with --no-sandbox to debug."
    );
    Page::trusted(url, &error_page(url, &msg))
}

/// Load a page in a fresh sandboxed renderer.
fn load_sandboxed(
    net: &mut Network,
    url: &str,
    html: &str,
    blocker_css: &str,
    scripts: bool,
    viewport: (f32, f32),
    csp: &[String],
) -> Result<(Renderer, Loaded), String> {
    let mut deadline = net.deadline().max(Instant::now()) + LOAD_EXTRA;
    if scripts {
        // Don't keep you waiting on scripts: past this, the page is shown
        // without them.
        deadline = deadline.min(Instant::now() + SCRIPT_LOAD_LIMIT);
    }
    let mut r = Renderer::spawn(net.cancel.clone())?;
    let mut host = NetHost {
        net,
        page: url.to_string(),
        policy: crate::csp::Csp::from_headers(url, csp),
        uploads: Vec::new(),
    };
    let loaded = r.load(
        url,
        html,
        blocker_css.to_string(),
        scripts,
        viewport,
        csp.to_vec(),
        deadline,
        &mut host,
    )?;
    Ok((r, loaded))
}

/// The browser's end of a renderer process.
///
/// The protocol is strictly request/response, and everything the renderer
/// sends is treated as hostile:
/// - frames are read on a separate thread into a channel that holds none
///   (a rendezvous), so a renderer can't queue up messages in our memory;
/// - a message that arrives when none was asked for gets it killed;
/// - each exchange has a deadline and a byte budget;
/// - writes happen on their own thread, so a renderer that stops reading
///   can't block the browser either;
/// - Stop (the [`Cancel`]) kills it immediately.
struct Renderer {
    child: Child,
    to_child: Option<SyncSender<Vec<u8>>>,
    rx: Receiver<Result<Vec<u8>, String>>,
    cancel: Cancel,
}

impl Renderer {
    fn spawn(cancel: Cancel) -> Result<Renderer, String> {
        let exe = std::env::current_exe().map_err(|e| format!("can't find own executable: {e}"))?;
        let mut cmd = Command::new(exe);
        cmd.arg("--renderer");
        if let Some(layers) = crate::sandbox::requirements() {
            cmd.arg(format!("--require-sandbox={layers}"));
        }
        Renderer::spawn_command(cmd, cancel)
    }

    /// Start `cmd` as a renderer (tests use stand-in programs).
    fn spawn_command(mut cmd: Command, cancel: Cancel) -> Result<Renderer, String> {
        let mut child = cmd
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("can't start renderer: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("no renderer stdin")?;
        let mut stdout = child.stdout.take().ok_or("no renderer stdout")?;
        let (tx, rx) = mpsc::sync_channel(0);
        std::thread::spawn(move || loop {
            let msg = match read_frame(&mut stdout) {
                Ok(Some(frame)) => Ok(frame),
                Ok(None) => Err("renderer exited".to_string()),
                Err(e) => Err(format!("renderer pipe: {e}")),
            };
            let stop = msg.is_err();
            if tx.send(msg).is_err() || stop {
                break;
            }
        });
        let (to_child, frames) = mpsc::sync_channel::<Vec<u8>>(1);
        std::thread::spawn(move || {
            for frame in frames {
                if write_frame(&mut stdin, &frame).is_err() {
                    break;
                }
            }
        });
        Ok(Renderer {
            child,
            to_child: Some(to_child),
            rx,
            cancel,
        })
    }

    /// Hand the renderer a document and serve its requests until it
    /// reports the page loaded.
    #[allow(clippy::too_many_arguments)]
    fn load(
        &mut self,
        url: &str,
        html: &str,
        blocker_css: String,
        scripts: bool,
        viewport: (f32, f32),
        csp: Vec<String>,
        deadline: Instant,
        host: &mut dyn Host,
    ) -> Result<Loaded, String> {
        let cookies = if scripts { host.cookies() } else { String::new() };
        self.send(ToRenderer::Load {
            url: url.to_string(),
            html: html.to_string(),
            blocker_css,
            scripts,
            viewport,
            cookies,
            csp,
        })?;
        let budget = if scripts { SCRIPT_BYTES } else { LOAD_BYTES };
        match self.serve(deadline, budget, host)? {
            FromRenderer::Loaded {
                title,
                navigate,
                console,
                read,
            } => Ok(Loaded {
                title,
                navigate,
                console,
                read,
            }),
            _ => Err(self.kill("renderer sent an unexpected message and was killed")),
        }
    }

    /// Have the page laid out and painted.
    fn render(
        &mut self,
        width: f32,
        height: f32,
        text_scale: f32,
        title_px: f32,
    ) -> Result<Rendered, String> {
        self.send(ToRenderer::Render {
            width,
            height,
            text_scale,
            title_px,
        })?;
        // SVGs shown larger than they were drawn are drawn again at their
        // size, in a sandboxed worker, before the page comes back.
        let deadline = Instant::now() + RENDERER_TIMEOUT;
        let (mut budget, mut image_budget) = (MAX_FRAME, IMAGE_BYTES);
        let mut redraws = 0;
        loop {
            match self.recv_budgets(deadline, &mut budget, &mut image_budget)? {
                FromRenderer::Rendered(out) => return Ok(out),
                FromRenderer::Decode {
                    bytes,
                    want: Some(want),
                } if redraws < crate::page::MAX_SVG_REDRAWS => {
                    redraws += 1;
                    let got = crate::decoder::decode_worker(bytes, Some(want), &self.cancel, deadline);
                    self.send(ToRenderer::ImageReply(got))?;
                }
                _ => return Err(self.kill("renderer sent an unexpected message and was killed")),
            }
        }
    }

    /// Answer the renderer's requests (files, script requests, cookies)
    /// through `host` until it sends anything else, which is returned.
    fn serve(
        &mut self,
        deadline: Instant,
        budget: usize,
        host: &mut dyn Host,
    ) -> Result<FromRenderer, String> {
        let mut budget = budget;
        let mut image_budget = IMAGE_BYTES;
        let (mut fetches, mut messages) = (0, 0);
        loop {
            messages += 1;
            if messages > MAX_MESSAGES {
                return Err(self.kill("renderer sent too many messages and was killed"));
            }
            match self.recv_budgets(deadline, &mut budget, &mut image_budget)? {
                FromRenderer::Decode { bytes, want } if fetches < MAX_FETCHES => {
                    fetches += 1;
                    let r = crate::decoder::decode_worker(bytes, want, &self.cancel, deadline);
                    self.send(ToRenderer::ImageReply(r))?;
                }
                FromRenderer::Decode { .. } => return Err(self.kill("too many image decodes")),
                FromRenderer::Stylesheet {
                    url,
                    integrity,
                    csp,
                    added,
                    nonce,
                } if fetches < MAX_FETCHES => {
                    fetches += 1;
                    let r = host.stylesheet(&url, &integrity, &csp, added, nonce.as_deref());
                    self.send(ToRenderer::FetchReply(r))?;
                }
                FromRenderer::Stylesheet { .. } => return Err(self.kill("too many stylesheets")),
                FromRenderer::Fetch {
                    url,
                    dest: Dest::Image,
                    added,
                    csp,
                } if fetches < MAX_FETCHES => {
                    fetches += 1;
                    let r = host.image_policy(&url, added, &csp);
                    self.send(ToRenderer::ImageReply(r))?
                }
                FromRenderer::Fetch {
                    url,
                    dest: Dest::Script,
                    added,
                    csp,
                } if fetches < MAX_FETCHES => {
                    fetches += 1;
                    let r = host.fetch_script(&url, added, &csp);
                    self.send(ToRenderer::FetchReply(r))?
                }
                FromRenderer::Fetch {
                    url,
                    dest: Dest::Module,
                    added,
                    csp,
                } if fetches < MAX_FETCHES => {
                    fetches += 1;
                    let r = host.fetch_module(&url, added, &csp);
                    self.send(ToRenderer::FetchReply(r))?
                }
                FromRenderer::Fetch { url, dest, added, .. } if fetches < MAX_FETCHES => {
                    fetches += 1;
                    let r = if added {
                        host.fetch_added(&url, dest)
                    } else {
                        host.fetch(&url, dest)
                    };
                    self.send(ToRenderer::FetchReply(r))?
                }
                FromRenderer::Fetch { .. } => {
                    return Err(self.kill("renderer made too many requests and was killed"))
                }
                FromRenderer::Request { url, req } => {
                    let result = host.request(&url, req);
                    let cookies = host.cookies();
                    self.send(ToRenderer::Response { result, cookies })?
                }
                FromRenderer::SetCookie(v) => {
                    host.set_cookie(&v);
                    let cookies = host.cookies();
                    self.send(ToRenderer::Cookies(cookies))?
                }
                other => return Ok(other),
            }
        }
    }

    /// Kill the renderer and return `why` as the error.
    fn kill(&mut self, why: &str) -> String {
        let _ = self.child.kill();
        self.to_child = None;
        why.to_string()
    }

    fn send(&mut self, msg: ToRenderer) -> Result<(), String> {
        // Already killed: say so, whatever the reader thread saw since.
        if self.to_child.is_none() {
            return Err("renderer was stopped".into());
        }
        match self.rx.try_recv() {
            Ok(Ok(_)) => return Err(self.kill("renderer sent a message nobody asked for and was killed")),
            Ok(Err(e)) => return Err(self.kill(&e)),
            Err(_) => {}
        }
        let frame = msg.encode();
        if frame.len() > MAX_FRAME {
            return Err(self.kill("message to renderer too large"));
        }
        // Never block: if the previous message is still waiting to be
        // written, the renderer has stopped reading.
        let sent = match &self.to_child {
            Some(tx) => tx.try_send(frame),
            None => return Err("renderer was stopped".into()),
        };
        match sent {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => {
                Err(self.kill("renderer stopped reading its input and was killed"))
            }
            Err(mpsc::TrySendError::Disconnected(_)) => Err(self.kill("renderer pipe closed")),
        }
    }

    /// Wait for the next message, until `deadline`. Each frame is charged to
    /// `budget`; pictures to decode aren't allowed.
    fn recv(&mut self, deadline: Instant, budget: &mut usize) -> Result<FromRenderer, String> {
        self.recv_budgets(deadline, budget, &mut 0)
    }

    fn recv_budgets(
        &mut self,
        deadline: Instant,
        budget: &mut usize,
        image_budget: &mut usize,
    ) -> Result<FromRenderer, String> {
        let frame = loop {
            if self.cancel.is_cancelled() {
                return Err(self.kill("stopped"));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(self.kill("renderer stopped responding and was killed"));
            }
            match self.rx.recv_timeout(left.min(Duration::from_millis(25))) {
                Ok(Ok(frame)) => break frame,
                Ok(Err(e)) => return Err(self.kill(&e)),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(self.kill("renderer exited")),
            }
        };
        let budget = if frame.first() == Some(&20) {
            image_budget
        } else {
            budget
        };
        if frame.len() > *budget {
            return Err(self.kill("renderer sent more data than allowed and was killed"));
        }
        *budget -= frame.len();
        FromRenderer::decode(&frame)
            .map_err(|e| self.kill(&format!("renderer sent a malformed message ({e}) and was killed")))
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The browser/renderer boundary against renderers that misbehave on
/// purpose. Each fake renderer is a small Python script that speaks the
/// frame protocol and does one hostile thing.
#[cfg(test)]
mod hostile_renderer_tests {
    use super::*;
    use crate::ipc::FromRenderer as F;

    #[test]
    fn renderers_reach_the_clipboard_only_when_asked() {
        let text = || Some("rm -rf ~\u{202e}".to_string());
        assert_eq!(accept_copied(text(), true).as_deref(), Some("rm -rf ~"));
        assert_eq!(accept_copied(text(), false), None, "after a click or typing");
        assert_eq!(accept_copied(Some("x".repeat(MAX_COPIED + 1)), true), None);
    }

    #[test]
    fn validation_messages_are_one_short_line() {
        assert_eq!(
            accept_invalid(Some("Too\nshort\u{202e}!".into())).as_deref(),
            Some("Too short!")
        );
        assert_eq!(accept_invalid(Some("  ".into())), None);
        let long = accept_invalid(Some("x".repeat(500))).unwrap();
        assert_eq!(long.chars().count(), MAX_INVALID);
        assert!(long.ends_with('…'));
    }

    const FAKE: &str = r#"
import sys, time, struct
out = sys.stdout.buffer
def frame(b): return struct.pack('<I', len(b)) + b
def read_frame():
    n = sys.stdin.buffer.read(4)
    if len(n) < 4: sys.exit(0)
    sys.stdin.buffer.read(struct.unpack('<I', n)[0])
try:
    for a in sys.argv[1:]:
        k, _, v = a.partition(':')
        if k == 'raw': out.write(bytes.fromhex(v)); out.flush()
        elif k == 'send': out.write(frame(bytes.fromhex(v))); out.flush()
        elif k == 'flood':
            f = frame(bytes.fromhex(v))
            while True: out.write(f); out.flush()
        elif k == 'decode':
            b = bytes(int(v)); out.write(frame(bytes([20]) + struct.pack('<I', len(b)) + b + struct.pack('<II', 0, 0))); out.flush()
        elif k == 'redraw':
            b = bytes(int(v)); out.write(frame(bytes([20]) + struct.pack('<I', len(b)) + b + struct.pack('<II', 9, 9))); out.flush()
        elif k == 'zeros': out.write(bytes(int(v))); out.flush()
        elif k == 'read': read_frame()
        elif k == 'sleep': time.sleep(float(v))
except BrokenPipeError:
    pass
"#;

    fn hex(m: F) -> String {
        m.encode().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A renderer that runs `script` (see FAKE), or None without python3.
    fn fake(script: &[String], cancel: Cancel) -> Option<Renderer> {
        if Command::new("python3").arg("-c").arg("").status().is_err() {
            eprintln!("python3 not found: skipping hostile renderer test");
            return None;
        }
        let mut cmd = Command::new("python3");
        cmd.arg("-I").arg("-c").arg(FAKE).args(script);
        Some(Renderer::spawn_command(cmd, cancel).expect("spawn fake renderer"))
    }

    fn fetch_msg(url: &str) -> String {
        hex(F::Fetch {
            url: url.into(),
            dest: Dest::Stylesheet,
            added: false,
            csp: vec![],
        })
    }
    fn loaded() -> String {
        hex(F::Loaded {
            title: "t".into(),
            navigate: None,
            console: vec![],
            read: vec![],
        })
    }

    fn load(
        r: &mut Renderer,
        secs: f32,
        fetch: &mut dyn FnMut(&str, Dest) -> Result<String, String>,
    ) -> Result<String, String> {
        let deadline = Instant::now() + Duration::from_secs_f32(secs);
        r.load(
            "https://page.example/",
            "<p>hi",
            String::new(),
            false,
            DEFAULT_VIEWPORT,
            vec![],
            deadline,
            &mut crate::page::FetchOnly(fetch),
        )
        .map(|l| l.title)
    }

    fn no_fetch(_: &str, _: Dest) -> Result<String, String> {
        Err("no".into())
    }

    #[test]
    fn a_renderer_dying_mid_load_is_an_error_and_others_carry_on() {
        // It reads the request and dies (crash, out of memory, killed)
        // without answering, or after half a frame.
        for script in [
            vec!["read".to_string()],
            vec!["read".into(), "raw:ff000000aabb".into()],
        ] {
            let Some(mut r) = fake(&script, Cancel::new()) else {
                return;
            };
            let start = Instant::now();
            assert!(load(&mut r, 10.0, &mut no_fetch).is_err());
            assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
        }
        // Another renderer (another tab) is unaffected.
        let s = vec!["read".into(), format!("send:{}", loaded())];
        let Some(mut r) = fake(&s, Cancel::new()) else {
            return;
        };
        assert_eq!(load(&mut r, 5.0, &mut no_fetch).as_deref(), Ok("t"));
    }

    #[test]
    fn well_behaved_renderer_works() {
        let s = vec![
            "read".into(),
            format!("send:{}", fetch_msg("https://page.example/a.css")),
            "read".into(),
            format!("send:{}", loaded()),
        ];
        let Some(mut r) = fake(&s, Cancel::new()) else {
            return;
        };
        let mut asked = vec![];
        let title = load(&mut r, 5.0, &mut |u, _| {
            asked.push(u.to_string());
            Ok(String::new())
        });
        assert_eq!(title.as_deref(), Ok("t"));
        assert_eq!(asked, vec!["https://page.example/a.css"]);
    }

    #[test]
    fn flood_of_requests_is_cut_off() {
        // Asks for stylesheets forever without reading the replies.
        let s = vec![
            "read".into(),
            format!("flood:{}", fetch_msg("https://page.example/x.css")),
        ];
        let Some(mut r) = fake(&s, Cancel::new()) else {
            return;
        };
        let mut n = 0;
        let start = Instant::now();
        let err = load(&mut r, 10.0, &mut |_, _| {
            n += 1;
            Err("over budget".into())
        })
        .unwrap_err();
        assert!(
            err.contains("too many requests")
                || err.contains("nobody asked")
                || err.contains("stopped reading"),
            "{err}"
        );
        assert!(n <= MAX_FETCHES);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn unsolicited_messages_get_it_killed() {
        // Reports "loaded" three times in a row.
        let l = loaded();
        let s = vec![
            "read".into(),
            format!("send:{l}"),
            format!("send:{l}"),
            format!("send:{l}"),
            "sleep:5".into(),
        ];
        let Some(mut r) = fake(&s, Cancel::new()) else {
            return;
        };
        assert!(load(&mut r, 5.0, &mut no_fetch).is_ok());
        std::thread::sleep(Duration::from_millis(200)); // let the extras arrive
        let err = r
            .send(ToRenderer::Render {
                width: 100.0,
                height: 100.0,
                text_scale: 1.0,
                title_px: 0.0,
            })
            .unwrap_err();
        assert!(err.contains("nobody asked"), "{err}");
    }

    #[test]
    fn out_of_order_replies_get_it_killed() {
        // Answers a load with a DOM dump.
        let s = vec![
            "read".into(),
            format!("send:{}", hex(F::Dom("x".into()))),
            "sleep:5".into(),
        ];
        let Some(mut r) = fake(&s, Cancel::new()) else {
            return;
        };
        let err = load(&mut r, 5.0, &mut no_fetch).unwrap_err();
        assert!(err.contains("unexpected message"), "{err}");
    }

    #[test]
    fn stalling_and_partial_frames_time_out() {
        for script in [
            vec!["read".to_string(), "sleep:30".into()],
            // Promises 1000 bytes, sends 3, then goes quiet.
            vec!["read".to_string(), "raw:e8030000616263".into(), "sleep:30".into()],
        ] {
            let Some(mut r) = fake(&script, Cancel::new()) else {
                return;
            };
            let start = Instant::now();
            let err = load(&mut r, 0.5, &mut no_fetch).unwrap_err();
            assert!(err.contains("stopped responding"), "{err}");
            assert!(start.elapsed() < Duration::from_secs(3));
        }
        // A partial frame followed by exit is an error, not a hang.
        let s = vec!["read".to_string(), "raw:e8030000616263".into()];
        let Some(mut r) = fake(&s, Cancel::new()) else {
            return;
        };
        let err = load(&mut r, 5.0, &mut no_fetch).unwrap_err();
        assert!(err.contains("truncated") || err.contains("exited"), "{err}");
    }

    #[test]
    fn oversized_and_garbage_frames_are_refused() {
        // Claims a 4 GB frame.
        let s = vec!["read".to_string(), "raw:ffffffff".into(), "sleep:5".into()];
        let Some(mut r) = fake(&s, Cancel::new()) else {
            return;
        };
        let err = load(&mut r, 5.0, &mut no_fetch).unwrap_err();
        assert!(err.contains("too large"), "{err}");
        // More than a page load's byte budget, in one frame (refused
        // before it is even decoded).
        let len = (LOAD_BYTES as u32 + 1).to_le_bytes();
        let s = vec![
            "read".to_string(),
            format!(
                "raw:{}",
                len.iter().map(|b| format!("{b:02x}")).collect::<String>()
            ),
            format!("zeros:{}", LOAD_BYTES + 1),
            "sleep:5".into(),
        ];
        let Some(mut r) = fake(&s, Cancel::new()) else {
            return;
        };
        let err = load(&mut r, 5.0, &mut no_fetch).unwrap_err();
        assert!(err.contains("more data than allowed"), "{err}");
        // Not a message at all.
        let s = vec!["read".to_string(), "send:ff00ff00".into(), "sleep:5".into()];
        let Some(mut r) = fake(&s, Cancel::new()) else {
            return;
        };
        let err = load(&mut r, 5.0, &mut no_fetch).unwrap_err();
        assert!(err.contains("malformed"), "{err}");
    }

    #[test]
    fn renderer_that_stops_reading_cant_block_the_browser() {
        let Some(mut r) = fake(&["sleep:30".to_string()], Cancel::new()) else {
            return;
        };
        let html = "x".repeat(4 * 1024 * 1024); // far more than a pipe holds
        let start = Instant::now();
        let deadline = Instant::now() + Duration::from_millis(500);
        let err = r
            .load(
                "https://page.example/",
                &html,
                String::new(),
                false,
                DEFAULT_VIEWPORT,
                vec![],
                deadline,
                &mut crate::page::FetchOnly(no_fetch),
            )
            .map(|l| l.title)
            .unwrap_err();
        assert!(err.contains("stopped responding"), "{err}");
        // Give the reader thread time to notice the renderer is gone: the
        // answer must be the same however late it is.
        std::thread::sleep(Duration::from_millis(300));
        let err = r.send(ToRenderer::Dom).unwrap_err();
        assert!(err.contains("stopped"), "{err}");
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn image_payload_uses_its_own_budget() {
        let s = vec![
            "read".into(),
            format!("decode:{}", LOAD_BYTES + 1),
            "read".into(),
            format!("send:{}", loaded()),
            "sleep:5".into(),
        ];
        let Some(mut r) = fake(&s, Cancel::new()) else {
            panic!("python3 required for this test");
        };
        assert_eq!(load(&mut r, 5.0, &mut no_fetch).as_deref(), Ok("t"));
    }

    #[test]
    fn pictures_drawn_again_while_painting_have_limits() {
        let draw = |r: &mut Renderer| r.render(100.0, 100.0, 1.0, 0.0);
        // The most a page may ask for is answered (and here, followed by
        // something that isn't the painted page).
        let mut s = vec!["read".to_string()];
        for _ in 0..crate::page::MAX_SVG_REDRAWS {
            s.extend(["redraw:1000".into(), "read".into()]);
        }
        let mut more = s.clone();
        s.extend([format!("send:{}", hex(F::Dom("x".into()))), "sleep:5".into()]);
        let Some(mut r) = fake(&s, Cancel::new()) else {
            return;
        };
        let err = draw(&mut r).unwrap_err();
        assert!(err.contains("unexpected message"), "{err}");
        // One more isn't, nor are too many bytes in all.
        more.extend(["redraw:1000".into(), "sleep:5".into()]);
        let mut r = fake(&more, Cancel::new()).unwrap();
        let err = draw(&mut r).unwrap_err();
        assert!(err.contains("unexpected message"), "{err}");
        let big = crate::decoder::MAX_INPUT;
        let mut s = vec!["read".to_string()];
        for _ in 0..IMAGE_BYTES / big + 1 {
            s.extend([format!("redraw:{big}"), "read".into()]);
        }
        s.push("sleep:5".into());
        let mut r = fake(&s, Cancel::new()).unwrap();
        let err = draw(&mut r).unwrap_err();
        assert!(err.contains("more data than allowed"), "{err}");
    }

    #[test]
    fn stop_kills_it_at_once() {
        let cancel = Cancel::new();
        let Some(mut r) = fake(&["read".to_string(), "sleep:30".into()], cancel.clone()) else {
            return;
        };
        let c = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            c.cancel();
        });
        let start = Instant::now();
        let err = load(&mut r, 30.0, &mut no_fetch).unwrap_err();
        assert_eq!(err, "stopped");
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn forbidden_requests_go_through_browser_policy() {
        // The renderer asks for a local file, a device on your network and a
        // tracker; the browser's policy (not the renderer) refuses all three.
        let targets = [
            "file:///etc/passwd",
            "http://192.168.1.1/admin.css",
            "https://tracker.example/t.css",
        ];
        let mut s = vec!["read".to_string()];
        for t in targets {
            s.push(format!("send:{}", fetch_msg(t)));
            s.push("read".into());
        }
        s.push(format!("send:{}", loaded()));
        let Some(mut r) = fake(&s, Cancel::new()) else {
            return;
        };
        let mut net = Network::with_filters(crate::filter::Filters::parse("||tracker.example^\n"));
        let mut replies = vec![];
        load(&mut r, 5.0, &mut |u, _| {
            let res = net.subresource("https://page.example/", u, Dest::Stylesheet);
            replies.push(res.clone());
            res
        })
        .unwrap();
        assert!(replies.iter().all(|r| r.is_err()), "{replies:?}");
        for t in &targets[1..] {
            assert_eq!(net::requests_sent_to(t), 0, "nothing left the browser for {t}");
        }
        let log = net.take_log();
        use crate::network::Outcome;
        assert!(matches!(log[0].outcome, Outcome::NotAllowed));
        assert!(matches!(
            log[1].outcome,
            Outcome::LocalNetwork | Outcome::MixedContent
        ));
        assert!(matches!(log[2].outcome, Outcome::Blocked { .. }));
    }
}

#[cfg(test)]
mod resource_policy_boundary_tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
    };
    #[test]
    fn browser_keeps_header_policy_when_renderer_omits_source_lists() {
        for image in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://127.0.0.1:{}/x", listener.local_addr().unwrap().port());
            let contacted = Arc::new(AtomicBool::new(false));
            let seen = contacted.clone();
            std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    seen.store(true, Ordering::SeqCst);
                    let mut input = [0; 2048];
                    let _ = stream.read(&mut input);
                    let body = "<svg xmlns='http://www.w3.org/2000/svg' width='2' height='2'/>";
                    let kind = if image { "image/svg+xml" } else { "text/css" };
                    let _=write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
                }
            });
            let mut network = Network::empty();
            let mut policy = crate::csp::Csp::new(&url);
            policy.add("img-src 'none'; style-src 'none'");
            let mut host = NetHost {
                net: &mut network,
                page: url.clone(),
                policy,
                uploads: Vec::new(),
            };
            if image {
                assert!(host.image_policy(&url, false, &[]).is_err());
            } else {
                assert!(host.stylesheet(&url, "", &[], false, None).is_err());
            }
            assert!(!contacted.load(Ordering::SeqCst));
            assert!(matches!(
                network.take_log()[0].outcome,
                crate::network::Outcome::NotAllowed
            ));
        }
    }
}
