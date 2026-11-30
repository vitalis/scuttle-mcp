//! What a `render_js` call does before and after its browser runs.
use super::*;
use std::{
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    pin::pin,
    process::{Command, Output},
};

/// Set for the copy of this test binary that makes a render, so that a browser setting
/// can be given to it without changing this process's environment.
const CHILD: &str = "SCUTTLE_TEST_RENDER_DIR";

/// Runs the test called `name` again, alone, with `dir` and `settings` in its
/// environment.
fn rerun(name: &str, dir: &Path, settings: &[(&str, &OsStr)]) -> Output {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("tests::render::{name}")])
        .env(CHILD, dir)
        .envs(settings.iter().copied())
        .output()
        .unwrap();
    assert_ran_one(&output.stdout);
    output
}

fn assert_passed(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn child_directory() -> Option<PathBuf> {
    std::env::var_os(CHILD).map(PathBuf::from)
}

/// A stand-in for a supervisor whose browser is still running: whatever the server does,
/// it stays until it is told to go. It records the port of the proxy it was given, and
/// first runs `before`. It gives up by itself so that a failing test leaves nothing
/// running.
fn lingering_supervisor(dir: &Path, before: &str) -> PathBuf {
    fake_browser(
        dir,
        &format!(
            r#"exec 2>/dev/null
for argument in "$@"; do
  case "$argument" in
    --proxy-server=*) echo "${{argument##*:}}" > "$0.new"; /bin/mv "$0.new" "$0.port" ;;
  esac
done
{before}
turns=0
while [ ! -e "$0.release" ] && [ "$turns" -lt 200 ]; do
  /bin/sleep 0.05
  turns=$((turns + 1))
done
: > "$0.gone""#
        ),
    )
    .into()
}

fn rendering_with(supervisor: &Path) -> WebTools {
    WebTools {
        worker: supervisor.to_owned(),
        ..web("http://127.0.0.1:1")
    }
}

fn recorded_port(supervisor: &Path) -> Option<u16> {
    let port = std::fs::read_to_string(supervisor.with_extension("port")).ok()?;
    Some(port.trim().parse().unwrap())
}

/// Drives `render` until its supervisor has reported the proxy's port.
async fn proxy_port<T: std::fmt::Debug>(
    mut render: std::pin::Pin<&mut impl Future<Output = T>>,
    supervisor: &Path,
) -> u16 {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(port) = recorded_port(supervisor) {
            return port;
        }
        assert!(std::time::Instant::now() < deadline, "no proxy port");
        tokio::select! {
            ended = &mut render => panic!("the render ended early: {ended:?}"),
            () = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
    }
}

/// Whether the port is free for another listener, such as another render's proxy.
fn port_is_free(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// Requires the proxy to keep its port while the supervisor runs, and to give it up
/// once the supervisor has gone.
async fn assert_held_until_the_supervisor_exits(tools: &WebTools, supervisor: &Path, port: u16) {
    // Time for a dropped proxy's task to close its listener.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !supervisor.with_extension("gone").exists(),
        "the stand-in gave up too soon to show anything"
    );
    assert!(
        !port_is_free(port),
        "the proxy's port was freed while its browser could still use it"
    );
    assert_eq!(tools.children.available_permits(), MAX_CHILDREN - 1);
    std::fs::write(supervisor.with_extension("release"), "").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !port_is_free(port) || tools.children.available_permits() != MAX_CHILDREN {
        assert!(
            std::time::Instant::now() < deadline,
            "the proxy or its slot outlived the supervisor"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

const PAGE: &str = "http://localhost:3000/";

#[tokio::test]
async fn a_cancelled_render_keeps_its_proxy_port_until_the_browser_is_gone() {
    let Some(dir) = child_directory() else {
        let dir = tempfile::tempdir().unwrap();
        let name = "a_cancelled_render_keeps_its_proxy_port_until_the_browser_is_gone";
        let browser = [("SCUTTLE_MCP_BROWSER", OsStr::new("unused"))];
        return assert_passed(&rerun(name, dir.path(), &browser));
    };
    let supervisor = lingering_supervisor(&dir, "");
    let tools = rendering_with(&supervisor);
    let cancelled = CancellationToken::new();
    {
        let render = tools.render_javascript(PAGE, proxy::Reach::Loopback);
        let mut call = pin!(until_cancelled(&cancelled, render));
        let port = proxy_port(call.as_mut(), &supervisor).await;
        cancelled.cancel();
        assert_eq!(call.await, Err("The request was cancelled".into()));
        assert_held_until_the_supervisor_exits(&tools, &supervisor, port).await;
    }
}

#[tokio::test]
async fn a_timed_out_render_keeps_its_proxy_port_until_the_browser_is_gone() {
    let Some(dir) = child_directory() else {
        let dir = tempfile::tempdir().unwrap();
        let name = "a_timed_out_render_keeps_its_proxy_port_until_the_browser_is_gone";
        let browser = [("SCUTTLE_MCP_BROWSER", OsStr::new("unused"))];
        return assert_passed(&rerun(name, dir.path(), &browser));
    };
    let supervisor = lingering_supervisor(&dir, "");
    let tools = rendering_with(&supervisor);
    let mut render = pin!(tools.render_javascript(PAGE, proxy::Reach::Loopback));
    let port = proxy_port(render.as_mut(), &supervisor).await;
    // Skips to well past the server's own deadline for the supervisor.
    tokio::time::pause();
    tokio::time::advance(BROWSER_TIME + Duration::from_secs(10)).await;
    tokio::time::resume();
    assert_eq!(render.await, Err("The browser took too long".into()));
    assert_held_until_the_supervisor_exits(&tools, &supervisor, port).await;
}

#[tokio::test]
async fn an_oversized_render_keeps_its_proxy_port_until_the_browser_is_gone() {
    let Some(dir) = child_directory() else {
        let dir = tempfile::tempdir().unwrap();
        let name = "an_oversized_render_keeps_its_proxy_port_until_the_browser_is_gone";
        let browser = [("SCUTTLE_MCP_BROWSER", OsStr::new("unused"))];
        return assert_passed(&rerun(name, dir.path(), &browser));
    };
    let flood = format!("/usr/bin/head -c {} /dev/zero", MAX_BYTES + 1);
    let supervisor = lingering_supervisor(&dir, &flood);
    let tools = rendering_with(&supervisor);
    assert_eq!(
        tools.render_javascript(PAGE, proxy::Reach::Loopback).await,
        Err("Browser output exceeds the size limit".into())
    );
    // Written before the output that ended the render.
    let port = recorded_port(&supervisor).expect("no proxy port");
    assert_held_until_the_supervisor_exits(&tools, &supervisor, port).await;
}

#[tokio::test]
async fn a_browser_setting_that_is_not_unicode_is_refused() {
    if child_directory().is_some() {
        let tools = web("http://127.0.0.1:1");
        let result = tools.render_javascript(PAGE, proxy::Reach::Loopback).await;
        assert_eq!(
            result.map(|page| String::from_utf8_lossy(&page).into_owned()),
            Err("SCUTTLE_MCP_BROWSER is not valid Unicode".into())
        );
        return;
    }
    // A browser that discovery would find, which must not be used instead.
    let dir = tempfile::tempdir().unwrap();
    std::fs::rename(
        fake_browser(dir.path(), "printf 'the discovered browser'"),
        dir.path().join("chromium"),
    )
    .unwrap();
    let settings = [
        (
            "SCUTTLE_MCP_BROWSER",
            OsStr::from_bytes(b"/opt/\xff/chrome"),
        ),
        ("HOME", dir.path().as_os_str()),
        ("PATH", dir.path().as_os_str()),
    ];
    assert_passed(&rerun(
        "a_browser_setting_that_is_not_unicode_is_refused",
        dir.path(),
        &settings,
    ));
}

/// The footnote targets of a rendered page for which the browser printed `html`. The
/// stand-in browser prints the file beside it.
async fn rendered_targets(tools: &WebTools, dir: &Path, html: &str) -> Vec<String> {
    std::fs::write(dir.join("browser.page"), html).unwrap();
    let text = render(tools, "https://requested.test/dir/page?x=1".into()).await;
    text.lines()
        .filter_map(|line| line.strip_prefix('[')?.split_once("]: "))
        .map(|(_, target)| target.to_owned())
        .collect()
}

#[tokio::test]
async fn a_rendered_page_resolves_links_only_against_an_absolute_base() {
    let Some(dir) = child_directory() else {
        let dir = tempfile::tempdir().unwrap();
        let name = "a_rendered_page_resolves_links_only_against_an_absolute_base";
        let browser = fake_browser(dir.path(), "exec /bin/cat \"$0.page\"");
        let browser = [("SCUTTLE_MCP_BROWSER", OsStr::new(&browser))];
        return assert_passed(&rerun(name, dir.path(), &browser));
    };
    let tools = web("http://127.0.0.1:1");
    const LINKS: [&str; 7] = [
        "next",
        "/login",
        "../up",
        "?q=2",
        "#part",
        "//other.test/x",
        "http:sibling",
    ];
    let anchors: String = LINKS
        .iter()
        .map(|link| format!("<p><a href=\"{link}\">l</a></p>"))
        .collect();
    let overlong = format!(
        "<base href=\"https://base.test/{}/\">",
        "b".repeat(MAX_LINK_BYTES)
    );
    // No base, or none that says where it is without knowing the page's URL.
    for head in [
        "",
        "<base target=\"_blank\">",
        "<base href=\"\">",
        "<base href=\"/other/\">",
        "<base href=\"sub/\">",
        "<base href=\"//base.test/\">",
        "<base href=\"https:sub/\">",
        "<base href=\"http:/sub/\">",
        "<base href=\"http://[broken\">",
        "<base href=\"data:text/html,x\">",
        "<base href=\"javascript:void(0)\">",
        "<base href=\"mailto:a@b.test\">",
        // Only the first base counts, as in a browser.
        "<base href=\"/other/\"><base href=\"https://second.test/\">",
        "<noscript><base href=\"https://n.test/\"></noscript>",
        overlong.as_str(),
    ] {
        let html = format!("<html><head>{head}</head><body>{anchors}</body></html>");
        let found = rendered_targets(&tools, &dir, &html).await;
        assert_eq!(found, LINKS, "{head}");
    }
    for head in [
        "<base href=\"https://base.test/root/\">",
        "<base href=\"  HTTPS://Base.TEST/root/ \">",
        "<noscript><base href=\"https://n.test/\"></noscript><base href=\"https://base.test/root/\">",
    ] {
        let html = format!("<html><head>{head}</head><body>{anchors}</body></html>");
        let found = rendered_targets(&tools, &dir, &html).await;
        let expected = [
            "https://base.test/root/next",
            "https://base.test/login",
            "https://base.test/up",
            "https://base.test/root/?q=2",
            "https://base.test/root/#part",
            "https://other.test/x",
            // Its scheme is not the base's, so it is not relative to it.
            "http://sibling/",
        ];
        assert_eq!(found, expected, "{head}");
    }
}

#[tokio::test]
async fn a_rendered_page_is_read_in_windows() {
    let Some(dir) = child_directory() else {
        let dir = tempfile::tempdir().unwrap();
        let name = "a_rendered_page_is_read_in_windows";
        // Prints the file beside it, and counts how often it ran.
        let browser = fake_browser(
            dir.path(),
            "echo run >> \"$0.runs\"\nexec /bin/cat \"$0.page\"",
        );
        let browser = [("SCUTTLE_MCP_BROWSER", OsStr::new(&browser))];
        return assert_passed(&rerun(name, dir.path(), &browser));
    };
    let html = "<p>\u{e9}\u{6f22}\u{1f980} <a href=\"/relative\">one</a></p><p>two three four</p>";
    std::fs::write(dir.join("browser.page"), html).unwrap();
    let tools = web("http://127.0.0.1:1");
    let window = |start, max_length| FetchArgs {
        render_js: Some(true),
        start_index: Some(start),
        max_length: Some(max_length),
        ..fetch("https://requested.test/")
    };
    let whole = tools.fetch(window(0, MAX_LENGTH)).await.unwrap();
    let whole = page_text(&whole);
    assert_eq!(whole, crate::html::to_text(html.as_bytes(), None).unwrap());
    let (mut joined, mut start, mut calls) = (String::new(), 0, 1);
    loop {
        let blocks = tools.fetch(window(start, 8)).await.unwrap();
        calls += 1;
        joined.push_str(&page_text(&blocks));
        let found = description(&blocks);
        assert_eq!(found["kind"], "rendered_html");
        assert_eq!(found["total_chars"], whole.chars().count());
        match found["next_index"].as_u64() {
            Some(next) => start = next as usize,
            None => break,
        }
        assert!(calls < 20, "no end");
    }
    assert_eq!(joined, whole);
    let past = whole.chars().count();
    let error = tools.fetch(window(past, 8)).await.unwrap_err();
    assert!(error.starts_with(&format!("start_index {past} is past the end")));
    // Nothing is kept between calls, and a bad value starts no browser.
    assert!(tools.fetch(window(0, 0)).await.is_err());
    let runs = std::fs::read_to_string(dir.join("browser.runs")).unwrap();
    assert_eq!(runs.lines().count(), calls + 1);
}
