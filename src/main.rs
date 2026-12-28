#![forbid(unsafe_code)]

#[cfg(feature = "gui")]
mod gui;

use brickle::network::{LogEntry, Network, Outcome};
use brickle::{lists, net, paint, renderer, sandbox, tab::Tab};

const USAGE: &str = "\
brickle — Brickle Browser, a tiny from-scratch browser engine

USAGE:
  brickle [URL|FILE]                                open a browser window
  brickle render URL|FILE [-o out.png] [-w WIDTH]   render a full page to PNG
  brickle dom URL|FILE                              print the parsed DOM tree
  brickle requests URL|FILE                         list every request a page makes
  brickle security status                           local security-data ages and saved exceptions
  brickle filters update                            download the filter lists and certificate
                                                    revocation data (prints each request)
  brickle filters status                            show installed filter lists
  brickle cookies                                   list sites whose cookies are kept, and saved cookies
  brickle cookies keep|unkeep SITE                  keep a site's cookies after closing, or stop
  brickle cookies forget SITE                       delete a site's saved cookies
  brickle js                                        list sites where JavaScript is on
  brickle js allow|block SITE                       turn JavaScript on or off for a site
  brickle dns [RESOLVER|system]                     show or pick the DNS-over-HTTPS resolver
  brickle sandbox-test                              check the renderer sandbox works here
  brickle --version                                 print Brickle's version

OPTIONS:
  --strict-sandbox[=seccomp,rlimits,namespaces,landlock]
                 require all or selected sandbox layers; refuse unavailable layers
  --no-sandbox   parse pages in the browser process instead of a sandboxed
                 renderer (for debugging; less safe)
  --no-filters   don't load filter lists or your rules (for debugging)
  --panel        open the window with the request panel showing
  --js           run JavaScript on every site, this time only (it's off
                 unless you allow a site; never with --no-sandbox)

Your rules live in ~/.config/brickle/rules.txt; filter lists in
~/.local/share/brickle/filters/. Cookies are deleted when Brickle closes,
except for sites in ~/.config/brickle/keep-cookies.txt. See PRIVACY.md for what Brickle will
and won't do on the network.
";

/// The built-in start page (`about:home`).
/// Its banner is written into the page, so showing it asks for nothing.
pub(crate) fn home() -> &'static str {
    static HOME: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let banner = brickle::csp::base64(include_bytes!("../assets/home-banner.webp"));
        include_str!("../pages/home.html").replace("{{banner}}", &format!("data:image/webp;base64,{banner}"))
    });
    &HOME
}

/// Style, layout and paint recurse over the tree. The parser caps nesting
/// depth, and a roomy stack gives that cap a wide safety margin.
fn with_big_stack(f: impl FnOnce() -> i32 + Send + 'static) -> ! {
    let worker = std::thread::Builder::new()
        .name("brickle".into())
        .stack_size(256 * 1024 * 1024)
        .spawn(f)
        .expect("failed to start main thread");
    std::process::exit(worker.join().unwrap_or(101))
}

/// Hidden easter egg (not in --help): a red cap, worn backwards.
const NOOKIE: &str = r#"
                 _.-'''''-._
               .'  BRICKLE  '.
              /    _______    \
             |   .'       '.   |=================.
              \_/  (=^.^=)  \_/__________________/
                '-.._____..-'

   red cap on backwards. sandbox on forwards.
   0 trackers got through tonight. turn it up.
"#;

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--nookie") {
        use std::io::IsTerminal;
        if std::io::stdout().is_terminal() {
            println!("\x1b[1;31m{NOOKIE}\x1b[0m");
        } else {
            println!("{NOOKIE}");
        }
        return;
    }

    if args.first().map(String::as_str) == Some("--image-decoder") {
        with_big_stack(|| match brickle::decoder::serve() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("image decoder: {e}");
                3
            }
        });
    }
    if args.first().map(String::as_str) == Some("--renderer") {
        // Lock the process down *before* touching any untrusted input.
        if let Err(e) = sandbox::enter().and_then(|r| sandbox::validate_child(&r)) {
            eprintln!("brickle renderer: can't enter sandbox: {e}");
            std::process::exit(3);
        }
        with_big_stack(|| match renderer::run() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("brickle renderer: {e}");
                1
            }
        });
    }

    if args.first().map(String::as_str) == Some("--sandbox-probe") {
        // One probe per process: see sandbox::PROBES.
        let name = args
            .get(1)
            .filter(|a| !a.starts_with("--require-sandbox="))
            .cloned()
            .unwrap_or_default();
        let report = match sandbox::enter() {
            Ok(r) => r,
            Err(e) => {
                println!("FAILED to enter sandbox: {e}");
                std::process::exit(3);
            }
        };
        if let Err(e) = sandbox::validate_child(&report) {
            eprintln!("{e}");
            std::process::exit(3);
        }
        if name.is_empty() {
            println!(
                "namespaces: {}\nlandlock: {}\nrlimits: on\nseccomp: {}",
                report.namespaces,
                report.landlock,
                if report.seccomp { "on" } else { "off" }
            );
            std::process::exit(0);
        }
        // Run on a thread, like the real renderer, so thread creation under
        // the filter is exercised too.
        let blocked = std::thread::spawn(move || sandbox::probe(&name))
            .join()
            .unwrap_or(false);
        println!("{}", if blocked { "blocked" } else { "ALLOWED" });
        std::process::exit(0);
    }

    let sandboxed = !args.iter().any(|a| a == "--no-sandbox");
    let strict = args.iter().find_map(|a| {
        if a == "--strict-sandbox" {
            Some("seccomp,rlimits,namespaces,landlock".to_string())
        } else {
            a.strip_prefix("--strict-sandbox=").map(str::to_string)
        }
    });
    if let Some(layers) = strict {
        if !sandboxed {
            eprintln!("strict sandbox requires sandboxing");
            std::process::exit(2);
        }
        if let Err(e) = sandbox::configure(&layers) {
            eprintln!("{e}");
            std::process::exit(2);
        }
    }
    args.retain(|a| !a.starts_with("--strict-sandbox"));
    if sandboxed {
        if let Err(e) = sandbox::inspect() {
            eprintln!("{e}");
            std::process::exit(3);
        }
    }
    let filters = !args.iter().any(|a| a == "--no-filters");
    let panel = args.iter().any(|a| a == "--panel");
    let js = args.iter().any(|a| a == "--js");
    args.retain(|a| !matches!(a.as_str(), "--no-sandbox" | "--no-filters" | "--panel" | "--js"));
    with_big_stack(move || match run(args, sandboxed, filters, panel, js) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    })
}

/// An option Brickle doesn't have, if there is one (its own are already taken
/// out of `args`). Without this, a typo would be opened as an address, or a
/// misspelled `--strict-sandbox` silently ignored.
fn unknown_option(args: &[String]) -> Option<&str> {
    let command = args.first().map(String::as_str);
    if matches!(command, Some("-h" | "--help" | "-V" | "--version")) {
        return None;
    }
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if command == Some("render") && matches!(a.as_str(), "-o" | "-w") {
            it.next(); // its value
        } else if a.starts_with('-') {
            return Some(a);
        }
    }
    None
}

fn network(filters: bool) -> Network {
    if !filters {
        return Network::empty();
    }
    let n = Network::from_disk();
    if n.lists_loaded == 0 {
        eprintln!("brickle: no filter lists installed; run `brickle filters update` to download them");
    }
    if net::firefox_version().1 {
        eprintln!("brickle: {}", net::stale_notice());
    }
    n
}

fn run(args: Vec<String>, sandboxed: bool, filters: bool, panel: bool, js: bool) -> Result<(), String> {
    if let Some(a) = unknown_option(&args) {
        return Err(format!("brickle: unknown option {a} (see `brickle --help`)"));
    }
    let network = |filters: bool| {
        let mut n = network(filters);
        n.js_everywhere = js;
        n
    };
    match args.first().map(String::as_str) {
        Some("filters") => match args.get(1).map(String::as_str) {
            Some("update") => {
                println!("Downloading filter lists. Every request is listed:");
                lists::update(&mut |l| println!("{l}"))
            }
            Some("status") | None => {
                for l in lists::status() {
                    println!("{l}");
                }
                Ok(())
            }
            _ => Err(USAGE.to_string()),
        },
        Some("requests") => {
            let u = args.get(1).ok_or(USAGE)?;
            let mut net = network(filters);
            let mut tab = open_tab(&mut net, u, sandboxed);
            let _ = tab.render(1024.0, 768.0);
            print_log(&tab.log, &tab.url);
            if !tab.console.is_empty() {
                println!("console:");
                for l in &tab.console {
                    println!("  {l}");
                }
            }
            Ok(())
        }
        Some("cookies") => cookies_cmd(&args[1..]),
        Some("js") => js_cmd(&args[1..]),
        Some("dns") => dns_cmd(&args[1..]),
        Some("-h") | Some("--help") => {
            print!("{USAGE}");
            Ok(())
        }
        Some("-V") | Some("--version") => {
            println!("Brickle {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("render") => render(&args[1..], sandboxed, network(filters)),
        Some("compat-probe") => compat_probe(&args[1..], sandboxed, filters),
        Some("security") if args.get(1).map(String::as_str) == Some("status") => {
            for line in brickle::security::report() {
                println!("{line}");
            }
            Ok(())
        }
        Some("sandbox-test") => {
            // Each probe runs in a fresh sandboxed process; this one stays
            // unrestricted.
            use std::os::unix::process::ExitStatusExt;
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let run = |probe: &str| {
                std::process::Command::new(&exe)
                    .arg("--sandbox-probe")
                    .arg(probe)
                    .output()
            };
            let info = run("").map_err(|e| e.to_string())?;
            print!("{}", String::from_utf8_lossy(&info.stdout));
            if !info.status.success() {
                return Err("sandbox check FAILED: couldn't enter the sandbox".into());
            }
            let mut ok = true;
            for probe in sandbox::PROBES {
                let out = run(probe).map_err(|e| e.to_string())?;
                let stdout = String::from_utf8_lossy(&out.stdout);
                let verdict = if out.status.signal() == Some(31) {
                    "killed".to_string() // SIGSYS: seccomp killed it
                } else if stdout.trim() == "blocked" {
                    "blocked".to_string()
                } else {
                    ok = false;
                    format!("ALLOWED ({})", stdout.trim())
                };
                println!("  {verdict:<8} {probe}");
            }
            if ok {
                println!("sandbox OK: the renderer can't touch files, the network or other programs");
                Ok(())
            } else {
                Err("sandbox check FAILED".into())
            }
        }
        Some("dom") => {
            let u = args.get(1).ok_or(USAGE)?;
            print!("{}", open_tab(&mut network(filters), u, sandboxed).dom()?);
            Ok(())
        }
        other => open_window(other.unwrap_or("about:home"), sandboxed, network(filters), panel),
    }
}

fn js_cmd(args: &[String]) -> Result<(), String> {
    let mut n = Network::from_disk();
    match (args.first().map(String::as_str), args.get(1)) {
        (None | Some("list"), _) => {
            let sites = n.js_sites();
            if sites.is_empty() {
                println!("JavaScript is off everywhere. `brickle js allow SITE` turns it on for a site.");
            } else {
                println!("JavaScript saved for these origins (persists after closing):");
                for s in sites {
                    println!("  {s}");
                }
            }
            Ok(())
        }
        (Some("allow"), Some(site)) => {
            println!(
                "JavaScript saved for origin {}",
                n.set_scripts_allowed(site, true)?
            );
            Ok(())
        }
        (Some("block"), Some(site)) => {
            println!("JavaScript off for {}", n.set_scripts_allowed(site, false)?);
            Ok(())
        }
        _ => Err(USAGE.to_string()),
    }
}

fn dns_cmd(args: &[String]) -> Result<(), String> {
    use brickle::doh;
    match args.first() {
        None => {
            match doh::provider() {
                Some(p) => println!("Looking up sites with DNS over HTTPS: {} ({}).", p.name, p.about),
                None => println!("Looking up sites with your system's resolver, in plain text."),
            }
            println!("\nResolvers (`brickle dns NAME` picks one):");
            for p in &doh::PROVIDERS {
                println!("  {:<11} {}", p.name, p.about);
            }
            println!(
                "  {:<11} your system's resolver: your network and ISP see every site you visit",
                doh::SYSTEM
            );
            Ok(())
        }
        Some(name) => {
            let p = doh::parse_setting(name)?;
            doh::save_setting(p)?;
            match p {
                Some(p) => println!("Brickle will look up sites with {} from now on.", p.name),
                None => println!("Brickle will use your system's resolver from now on."),
            }
            Ok(())
        }
    }
}

fn cookies_cmd(args: &[String]) -> Result<(), String> {
    use brickle::network::{config_dir, data_dir};
    let mut jar = brickle::cookies::Jar::from_disk(config_dir().as_deref(), data_dir().as_deref());
    match (args.first().map(String::as_str), args.get(1)) {
        (None | Some("list"), _) => {
            let kept = jar.kept();
            if kept.is_empty() {
                println!("No sites on your keep list: all cookies are deleted when Brickle closes.");
            } else {
                println!("Cookies kept after closing Brickle for:");
                for s in kept {
                    let names: Vec<String> = jar.for_site(&s).iter().map(|c| c.name.clone()).collect();
                    println!("  {s:<30} {} saved {}", names.len(), names.join(", "));
                }
            }
            Ok(())
        }
        (Some("keep"), Some(site)) => {
            jar.set_kept(site, true)?;
            println!("keeping cookies for {}", brickle::cookies::site(site));
            Ok(())
        }
        (Some("unkeep"), Some(site)) => {
            jar.forget(site);
            jar.set_kept(site, false)?;
            println!(
                "{}: cookies will be deleted when Brickle closes",
                brickle::cookies::site(site)
            );
            Ok(())
        }
        (Some("forget"), Some(site)) => {
            let n = jar.forget(site);
            jar.save()?;
            println!("deleted {n} saved cookie(s) for {}", brickle::cookies::site(site));
            Ok(())
        }
        _ => Err(USAGE.to_string()),
    }
}

fn open_tab(net: &mut Network, input: &str, sandboxed: bool) -> Tab {
    if input == "about:home" {
        return Tab::with_html(net, "about:home", None, home(), sandboxed);
    }
    Tab::open(net, &net::normalize(input), None, sandboxed)
}

/// One line per request, as in the window's request panel.
pub fn describe(e: &LogEntry) -> (&'static str, String) {
    let mut notes = Vec::new();
    let status = match &e.outcome {
        Outcome::Loaded { status } => {
            notes.push(format!("HTTP {status}"));
            "sent"
        }
        Outcome::Local => "local",
        Outcome::Redirected { to } => {
            notes.push(format!("redirect to {to}"));
            "sent"
        }
        Outcome::Blocked { rule } => {
            notes.push(format!("filter rule {rule}"));
            "BLOCKED"
        }
        Outcome::Denied { rule } => {
            notes.push(format!("your rule {rule}"));
            "DENIED"
        }
        Outcome::MixedContent => "BLOCKED (http on https page)",
        Outcome::NeedsHttpConsent => "no HTTPS",
        Outcome::NotAllowed => "BLOCKED (not allowed)",
        Outcome::OverLimit => "SKIPPED (page budget)",
        Outcome::LocalNetwork => "BLOCKED (local network)",
        Outcome::CrossSite { .. } => "BLOCKED (script sending to another site)",
        Outcome::BadCertificate(err) => {
            notes.push(err.clone());
            "BLOCKED (bad certificate)"
        }
        Outcome::Failed(err) => {
            notes.push(err.clone());
            "failed"
        }
    };
    if e.upgraded {
        notes.push("upgraded to https".into());
    }
    if e.insecure {
        notes.push("INSECURE http".into());
    }
    if !e.stripped.is_empty() {
        notes.push(format!("stripped {}", e.stripped.join(", ")));
    }
    if let Some(r) = &e.allowed_by {
        notes.push(format!("allowed by {r}"));
    }
    if !e.cookies_sent.is_empty() {
        notes.push(format!("sent cookies {}", e.cookies_sent.join(", ")));
    }
    if !e.cookies_set.is_empty() {
        notes.push(format!("set cookies {}", e.cookies_set.join(", ")));
    }
    if e.cors_blocked {
        notes.push("response hidden from the page (CORS)".into());
    }
    if !e.cookies_refused.is_empty() {
        notes.push(format!("refused cookies {}", e.cookies_refused.join(", ")));
    }
    (status, notes.join("; "))
}

fn print_log(log: &[LogEntry], page_url: &str) {
    let kind = |e: &LogEntry| match e.dest {
        net::Dest::Document => "page",
        net::Dest::Stylesheet => "css",
        net::Dest::Script | net::Dest::Module => "js",
        net::Dest::Xhr => "xhr",
        net::Dest::Image => "img",
        net::Dest::Download => "list",
    };
    for e in log {
        let (status, notes) = describe(e);
        println!(
            "{:<8} {:<5} {}{}",
            status,
            kind(e),
            e.url,
            if notes.is_empty() {
                String::new()
            } else {
                format!("\n               {notes}")
            }
        );
        for why in brickle::explain::explain(e, page_url) {
            println!("               > {why}");
        }
    }
    let sent = log.iter().filter(|e| e.was_sent()).count();
    let t = brickle::network::tally(log);
    println!(
        "{} requests: {} sent, {} blocked or denied, {} skipped (page budget)",
        t.total, sent, t.blocked, t.skipped
    );
}

fn render(args: &[String], sandboxed: bool, mut net: Network) -> Result<(), String> {
    let mut url = None;
    let mut out = "out.png".to_string();
    let mut width = 1024.0f32;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-o" => out = it.next().ok_or("-o needs a path")?.clone(),
            "-w" => {
                width = it
                    .next()
                    .and_then(|w| w.parse().ok())
                    .ok_or("-w needs a number")?;
                width = width.clamp(100.0, 8000.0);
            }
            u => url = Some(u.to_string()),
        }
    }
    let mut tab = open_tab(&mut net, &url.ok_or(USAGE)?, sandboxed);
    // Follow the page's own redirects (scripts, `<meta http-equiv=refresh>`)
    // as the window does.
    for _ in 0..5 {
        let Some(to) = tab.script_navigate.take() else {
            break;
        };
        tab = Tab::open(&mut net, &to, Some(&tab.url), sandboxed);
    }
    let r = tab.render(width, 768.0);
    let height = (r.height.ceil() as usize).clamp(1, 20_000);
    let mut canvas = paint::Canvas::new(width as usize, height, r.background);
    canvas.paint(&r.list, &r.atlas, 0.0, 0.0);
    canvas.write_png(&out).map_err(|e| e.to_string())?;
    println!("{out}: {}x{height} \"{}\"", width as usize, tab.title);
    Ok(())
}

#[cfg(feature = "gui")]
fn open_window(input: &str, sandboxed: bool, net: Network, panel: bool) -> Result<(), String> {
    let start = net::normalize(input);
    gui::run(&start, sandboxed, net, panel)
}

#[cfg(not(feature = "gui"))]
fn open_window(_: &str, _: bool, _: Network, _: bool) -> Result<(), String> {
    Err(format!("built without the `gui` feature\n\n{USAGE}"))
}

/// Machine-readable compatibility diagnostic. Does not follow meta navigation or links.
/// The runner supplies a disposable profile and a local capture-only proxy.
fn compat_probe(args: &[String], sandboxed: bool, filters: bool) -> Result<(), String> {
    if !sandboxed {
        return Err("compatibility probe requires the renderer sandbox".into());
    }
    if args.len() != 2 {
        return Err("compat-probe needs URL and PNG output path".into());
    }
    let start = std::time::Instant::now();
    let mut net = network(filters);
    if !net.js_sites().is_empty() {
        return Err("compatibility probe requires a profile without saved JavaScript grants".into());
    }
    net.js_everywhere = false;
    let mut tab = open_tab(&mut net, &args[0], true);
    let rendered = tab.render(800.0, 768.0);
    let text = rendered
        .texts
        .iter()
        .map(|t| t.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let failed = tab.interstitial.is_some() || text.contains("Couldn't load this page");
    let document_status = tab
        .log
        .iter()
        .rev()
        .find(|r| r.dest == net::Dest::Document)
        .and_then(|r| match r.outcome {
            Outcome::Loaded { status } => Some(status),
            Outcome::Local => Some(200),
            _ => None,
        });
    let height = (rendered.height.ceil() as usize).clamp(1, 4096);
    let mut canvas = paint::Canvas::new(800, height, rendered.background);
    canvas.paint(&rendered.list, &rendered.atlas, 0.0, 0.0);
    canvas.write_png(&args[1]).map_err(|e| e.to_string())?;
    let requests:Vec<_>=tab.log.iter().map(|r|serde_json::json!({"url":r.url,"dest":format!("{:?}",r.dest),"outcome":format!("{:?}",r.outcome),"sent":r.was_sent()})).collect();
    println!(
        "{}",
        serde_json::json!({"title":tab.title,"url":tab.url,"text":text,"links":rendered.links.len(),"page_height":rendered.height,"scripts":tab.scripts,"failed":failed,"document_status":document_status,"requests":requests,"elapsed_ms":start.elapsed().as_millis(),"proposed_navigation":tab.script_navigate})
    );
    Ok(())
}
