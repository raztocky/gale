//! The renderer process: parses, styles and lays out one page inside the
//! sandbox, and answers the browser over stdin/stdout. It has no network or
//! filesystem access of its own; stylesheets are requested from the browser,
//! which applies the security policy.

use crate::ipc::{read_frame, write_frame, FromRenderer, ToRenderer};
use crate::js::{self, Runtime};
use crate::net::{Dest, ScriptRequest};
use crate::network::ScriptResponse;
use crate::page::{pump, Host, Page, ScriptOutput};
use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::rc::Rc;
use std::time::Instant;

pub fn run() -> Result<(), String> {
    serve(io::stdin().lock(), io::stdout().lock())
}

/// The renderer's pipe to the browser, shared by everything that asks it
/// something (one question at a time: the protocol is request/response).
type Pipe = Rc<RefCell<(Box<dyn Read>, Box<dyn Write>)>>;

fn tell(pipe: &Pipe, msg: FromRenderer) -> Result<(), String> {
    send(&mut pipe.borrow_mut().1, msg)
}

fn send(out: &mut impl Write, msg: FromRenderer) -> Result<(), String> {
    write_frame(out, &msg.encode()).map_err(|e| format!("renderer: write: {e}"))
}

fn recv(input: &mut impl Read) -> Result<Option<ToRenderer>, String> {
    match read_frame(input).map_err(|e| format!("renderer: read: {e}"))? {
        Some(frame) => ToRenderer::decode(&frame).map(Some),
        None => Ok(None),
    }
}

/// The browser, as the renderer sees it: every request goes over the pipe
/// and waits for its answer (the protocol is strictly request/response).
struct IpcHost {
    pipe: Pipe,
    cookies: String,
    /// A protocol error: once set, everything fails and `serve` reports it.
    broken: Option<String>,
    policy: crate::csp::Csp,
}

impl IpcHost {
    fn ask(&mut self, msg: FromRenderer) -> Result<ToRenderer, String> {
        if let Some(e) = &self.broken {
            return Err(e.clone());
        }
        let r = {
            let mut pipe = self.pipe.borrow_mut();
            let (input, output) = &mut *pipe;
            send(output, msg).and_then(|_| recv(input)?.ok_or_else(|| "browser went away".to_string()))
        };
        if let Err(e) = &r {
            self.broken = Some(e.clone());
        }
        r
    }

    fn file(&mut self, url: &str, dest: Dest, added: bool, csp: &[Vec<String>]) -> Result<String, String> {
        match self.ask(FromRenderer::Fetch {
            url: url.to_string(),
            dest,
            added,
            csp: csp.to_vec(),
        })? {
            ToRenderer::FetchReply(r) => r,
            _ => {
                self.broken = Some("protocol error: expected a fetch reply".into());
                Err("protocol error".into())
            }
        }
    }

    fn decoded(&mut self, url: &str, added: bool) -> Result<crate::image::Decoded, String> {
        let bytes = match crate::page::data_url(url) {
            Some(b) => b?,
            None if url.starts_with("data:") => return Err("unsupported data address".into()),
            None => self.picture(url, added)?,
        };
        let svg = crate::image::is_svg(&bytes).then(|| std::sync::Arc::<[u8]>::from(&bytes[..]));
        match self.ask(FromRenderer::Decode { bytes, want: None })? {
            ToRenderer::ImageReply(r) => {
                crate::decoder::unpack(&r?).map(|d| crate::image::Decoded { svg, ..d })
            }
            _ => {
                self.broken = Some("expected decoded image".into());
                Err("protocol error".into())
            }
        }
    }

    /// An SVG drawn again at `want` pixels.
    fn redraw(&mut self, bytes: &[u8], want: (u32, u32)) -> Result<crate::image::Decoded, String> {
        match self.ask(FromRenderer::Decode {
            bytes: bytes.to_vec(),
            want: Some(want),
        })? {
            ToRenderer::ImageReply(r) => crate::decoder::unpack(&r?),
            _ => {
                self.broken = Some("expected decoded image".into());
                Err("protocol error".into())
            }
        }
    }

    fn picture(&mut self, url: &str, added: bool) -> Result<Vec<u8>, String> {
        match self.ask(FromRenderer::Fetch {
            url: url.to_string(),
            dest: Dest::Image,
            added,
            csp: self.policy.resource_sources(Dest::Image),
        })? {
            ToRenderer::ImageReply(r) => r,
            _ => {
                self.broken = Some("protocol error: expected an image".into());
                Err("protocol error".into())
            }
        }
    }
}

impl Host for IpcHost {
    fn stylesheet(
        &mut self,
        url: &str,
        integrity: &str,
        csp: &[Vec<String>],
        added: bool,
        nonce: Option<&str>,
    ) -> Result<String, String> {
        match self.ask(FromRenderer::Stylesheet {
            url: url.into(),
            integrity: integrity.into(),
            csp: csp.to_vec(),
            added,
            nonce: nonce.map(str::to_string),
        })? {
            ToRenderer::FetchReply(r) => r,
            _ => {
                self.broken = Some("expected stylesheet".into());
                Err("protocol error".into())
            }
        }
    }

    fn fetch(&mut self, url: &str, dest: Dest) -> Result<String, String> {
        self.file(url, dest, false, &[])
    }

    fn fetch_added(&mut self, url: &str, dest: Dest) -> Result<String, String> {
        self.file(url, dest, true, &[])
    }

    fn fetch_script(&mut self, url: &str, added: bool, csp: &[Vec<String>]) -> Result<String, String> {
        self.file(url, Dest::Script, added, csp)
    }

    fn fetch_module(&mut self, url: &str, added: bool, csp: &[Vec<String>]) -> Result<String, String> {
        self.file(url, Dest::Module, added, csp)
    }

    fn image(&mut self, url: &str) -> Result<Vec<u8>, String> {
        self.picture(url, false)
    }

    fn image_added(&mut self, url: &str) -> Result<Vec<u8>, String> {
        self.picture(url, true)
    }

    fn request(&mut self, url: &str, req: ScriptRequest) -> Result<ScriptResponse, String> {
        match self.ask(FromRenderer::Request {
            url: url.to_string(),
            req,
        })? {
            ToRenderer::Response { result, cookies } => {
                self.cookies = cookies;
                result
            }
            _ => {
                self.broken = Some("protocol error: expected a response".into());
                Err("protocol error".into())
            }
        }
    }

    fn set_cookie(&mut self, value: &str) {
        match self.ask(FromRenderer::SetCookie(value.to_string())) {
            Ok(ToRenderer::Cookies(c)) => self.cookies = c,
            Ok(_) => self.broken = Some("protocol error: expected cookies".into()),
            Err(_) => {}
        }
    }

    fn cookies(&mut self) -> String {
        self.cookies.clone()
    }
}

pub fn serve(input: impl Read + 'static, output: impl Write + 'static) -> Result<(), String> {
    let pipe: Pipe = Rc::new(RefCell::new((Box::new(input), Box::new(output))));
    // Modules a running script imports from an address it made up are
    // asked for there and then, as a script's request.
    let fetcher = pipe.clone();
    crate::js::set_module_fetcher(Some(Box::new(move |url, csp| {
        let mut host = IpcHost {
            pipe: fetcher.clone(),
            cookies: String::new(),
            broken: None,
            policy: crate::csp::Csp::new(""),
        };
        host.file(url, Dest::Module, true, csp)
    })));
    struct Forget;
    impl Drop for Forget {
        fn drop(&mut self) {
            crate::js::set_module_fetcher(None);
        }
    }
    let _forget = Forget;
    let mut page: Option<Page> = None;
    // The page's scripts, if it has any (only for sites you allowed).
    let mut rt: Option<Runtime> = None;
    let mut cookies = String::new();
    let mut policy = crate::csp::Csp::new("");
    // The stylesheets scripts last got for `getComputedStyle`.
    let mut sheets_key = (usize::MAX, 0, 0);
    loop {
        let next = recv(&mut pipe.borrow_mut().0)?;
        let Some(msg) = next else { break };
        match msg {
            ToRenderer::Load {
                url,
                html,
                blocker_css,
                scripts,
                viewport,
                cookies: start_cookies,
                csp,
            } => {
                cookies = start_cookies;
                policy = crate::csp::Csp::from_headers(&url, &csp);
                policy.add_meta(&crate::html::parse(&html));
                let mut host = IpcHost {
                    pipe: pipe.clone(),
                    cookies: cookies.clone(),
                    broken: None,
                    policy: policy.clone(),
                };
                let (mut p, new_rt, out) = if scripts {
                    Page::load_with_scripts(&url, &html, &blocker_css, viewport, &csp, &mut host)
                } else {
                    let p = Page::parse_with_policy(&url, &html, &blocker_css, &csp, &mut host);
                    (p, None, ScriptOutput::default())
                };
                if viewport.0.is_finite() && viewport.1.is_finite() && viewport.0 > 0.0 && viewport.1 > 0.0 {
                    // Rounded as scripts see it, so which picture is
                    // requested doesn't reveal the exact window size.
                    let (w, h) = js::rounded_viewport(viewport.0, viewport.1);
                    p.viewport = (w as f32, h as f32);
                }
                p.load_images_decoded(&mut |u, added| host.decoded(u, added));
                if let Some(e) = host.broken {
                    return Err(e);
                }
                cookies = host.cookies;
                // Boxes scripts scrolled while loading (applied when laid out).
                let mut new_rt = new_rt;
                if let Some(rt) = new_rt.as_mut() {
                    p.apply_script_scrolls(rt);
                }
                tell(
                    &pipe,
                    FromRenderer::Loaded {
                        title: p.title.clone(),
                        navigate: out.navigate.or_else(|| p.redirect.clone()),
                        console: out.console,
                        read: out.read,
                    },
                )?;
                page = Some(p);
                rt = new_rt;
            }
            ToRenderer::Render {
                width,
                height,
                text_scale,
                title_px,
            } => {
                let p = page.as_mut().ok_or("render before load")?;
                p.text_scale = text_scale;
                p.title_px = if title_px.is_finite() {
                    title_px.clamp(0.0, 64.0)
                } else {
                    0.0
                };
                let width = width.clamp(1.0, 16_000.0);
                let mut rendered = p.render(width, height.clamp(1.0, 16_000.0));
                // SVGs shown larger than they were drawn: drawn again at
                // their size by the browser's decoder, then painted again.
                let mut host = IpcHost {
                    pipe: pipe.clone(),
                    cookies: cookies.clone(),
                    broken: None,
                    policy: policy.clone(),
                };
                if p.redraw_svgs(&mut |b, want| host.redraw(b, want)) {
                    rendered = p.render(width, height.clamp(1.0, 16_000.0));
                }
                if let Some(e) = host.broken {
                    return Err(e);
                }
                if let Some(rt) = rt.as_mut() {
                    rt.set_boxes(p.boxes());
                    rt.set_scrollers(p.scroll_info());
                    if p.sheets_key() != sheets_key {
                        sheets_key = p.sheets_key();
                        rt.set_sheets(p.script_sheets());
                    }
                }
                tell(&pipe, FromRenderer::Rendered(rendered))?;
            }
            ToRenderer::Reveal { top, bottom } => {
                let p = page.as_mut().ok_or("input before load")?;
                let mut host = IpcHost {
                    pipe: pipe.clone(),
                    cookies: cookies.clone(),
                    broken: None,
                    policy: policy.clone(),
                };
                let finite = top.is_finite() && bottom.is_finite();
                let changed = finite && p.reveal(top, bottom, &mut |u, added| host.decoded(u, added));
                if let Some(e) = host.broken {
                    return Err(e);
                }
                tell(
                    &pipe,
                    FromRenderer::Clicked {
                        prevented: false,
                        changed,
                        navigate: None,
                        console: vec![],
                        submit: None,
                        // A field you're typing in keeps the keyboard.
                        focus: p.focus.is_some(),
                        copied: None,
                        read: vec![],
                        invalid: None,
                        choose_file: None,
                    },
                )?;
            }
            msg @ (ToRenderer::Click { .. }
            | ToRenderer::Type(_)
            | ToRenderer::Key(_)
            | ToRenderer::Select { .. }
            | ToRenderer::Chose { .. }
            | ToRenderer::Scroll { .. }) => {
                let p = page.as_mut().ok_or("input before load")?;
                let until = Instant::now() + js::EVENT_BUDGET;
                if let Some(r) = rt.as_mut() {
                    r.set_deadline(Some(until));
                }
                let before = rt.as_ref().map(|r| r.version());
                let mut done = match msg {
                    ToRenderer::Click { x, y } => p.click_at(rt.as_mut(), x, y, until),
                    ToRenderer::Type(t) => p.type_text(rt.as_mut(), &t),
                    ToRenderer::Key(k) => p.key(rt.as_mut(), k),
                    ToRenderer::Scroll { uid, dx, dy } => p.scroll_box(rt.as_mut(), uid, dx, dy),
                    ToRenderer::Select { x, y, word } => p.select_at(rt.as_mut(), x, y, word),
                    ToRenderer::Chose { field, files } => p.chose_file(rt.as_mut(), field, files),
                    _ => unreachable!(),
                };
                let (mut navigate, mut console, mut read) = (None, vec![], vec![]);
                if let Some(rt) = rt.as_mut() {
                    // Handlers may have made requests or set timers.
                    let mut host = IpcHost {
                        pipe: pipe.clone(),
                        cookies: cookies.clone(),
                        broken: None,
                        policy: policy.clone(),
                    };
                    pump(rt, &mut host, until);
                    if Some(rt.version()) != before {
                        p.refresh(rt);
                        done.changed = true;
                        // Scripts may have added images.
                        p.load_images_decoded(&mut |u, added| host.decoded(u, added));
                    }
                    if let Some(e) = host.broken {
                        return Err(e);
                    }
                    cookies = host.cookies;
                    if p.apply_script_scrolls(rt) {
                        done.changed = true;
                    }
                    navigate = rt.take_navigate();
                    console = rt.take_console();
                    read = rt.take_read();
                }
                if let Some(r) = rt.as_mut() {
                    r.set_deadline(None);
                }
                tell(
                    &pipe,
                    FromRenderer::Clicked {
                        prevented: done.prevented,
                        changed: done.changed,
                        navigate,
                        console,
                        submit: done.submit,
                        focus: done.focus,
                        copied: done.copied,
                        read,
                        invalid: done.invalid,
                        choose_file: done.choose_file,
                    },
                )?;
            }
            ToRenderer::Dom => {
                let mut s = String::new();
                if let Some(p) = &page {
                    p.dom.dump(0, &mut s);
                }
                tell(&pipe, FromRenderer::Dom(s))?;
            }
            ToRenderer::FetchReply(_)
            | ToRenderer::ImageReply(_)
            | ToRenderer::Response { .. }
            | ToRenderer::Cookies(_) => return Err("protocol error: unexpected reply".into()),
        }
    }
    Ok(())
}
