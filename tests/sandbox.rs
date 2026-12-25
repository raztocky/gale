//! End-to-end tests that run the real binary, including the sandboxed
//! renderer process.

use std::process::Command;

fn brickle() -> Command {
    Command::new(env!("CARGO_BIN_EXE_brickle"))
}

#[test]
#[cfg(target_os = "linux")]
fn sandbox_blocks_files_network_and_exec() {
    let out = brickle().arg("sandbox-test").output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!stdout.contains("ALLOWED"), "{stdout}");
}

#[test]
fn sandboxed_render_matches_in_process_render() {
    let tmp = tempfile::Builder::new()
        .prefix("brickle-sandbox-")
        .tempdir()
        .unwrap();
    let dir = tmp.path();
    let page = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/pages/stress.html");
    let a = dir.join("sandboxed.png");
    let b = dir.join("inprocess.png");
    for (png, extra) in [(&a, None), (&b, Some("--no-sandbox"))] {
        let mut cmd = brickle();
        cmd.args(["render", page, "-o", png.to_str().unwrap(), "-w", "800"]);
        if let Some(x) = extra {
            cmd.arg(x);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    assert_eq!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
}

/// SVGs shown larger than they were first drawn are drawn again while the
/// page is painted, which the browser has to allow the renderer to ask for.
#[test]
fn enlarged_svgs_are_drawn_again_in_the_sandbox() {
    let tmp = tempfile::Builder::new().prefix("brickle-svg-").tempdir().unwrap();
    let svg = |colour: &str| {
        format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16' viewBox='0 0 16 16'>\
             <circle cx='8' cy='8' r='7' fill='{colour}'/></svg>"
        )
    };
    let data = |colour: &str| {
        format!(
            "data:image/svg+xml,{}",
            svg(colour).replace('<', "%3C").replace('>', "%3E")
        )
    };
    let page = tmp.path().join("page.html");
    let html = format!(
        "<title>Sharp</title><style>img, svg, div {{ display: block; width: 300px; height: 300px }} \
         div {{ background: url(\"{}\") 0 0 / 300px 300px no-repeat }}</style>\
         <img src=\"{}\">{}<div></div>",
        data("green"),
        data("red"),
        svg("blue"),
    );
    std::fs::write(&page, html).unwrap();
    let mut pngs = Vec::new();
    for extra in ["--no-sandbox", "--no-filters"] {
        let png = tmp.path().join("out.png");
        let out = brickle()
            .args(["render", page.to_str().unwrap(), "-w", "400", extra, "-o"])
            .arg(&png)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(stdout.contains("\"Sharp\""), "{extra}: {stdout}");
        pngs.push(std::fs::read(&png).unwrap());
    }
    assert!(pngs[0] == pngs[1], "the sandboxed page looks different");
}

#[test]
fn hostile_page_does_not_crash_the_browser() {
    let tmp = tempfile::Builder::new()
        .prefix("brickle-hostile-")
        .tempdir()
        .unwrap();
    let path = tmp.path().join("hostile.html");
    let html = format!(
        "<style>{} p {{ font-size: 99999px }}</style>{}<p>x",
        "div ".repeat(31),
        "<div>".repeat(200_000)
    );
    std::fs::write(&path, html).unwrap();
    let png = tmp.path().join("hostile.png");
    let out = brickle()
        .args(["render", path.to_str().unwrap(), "-o", png.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}
