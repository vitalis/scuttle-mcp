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
