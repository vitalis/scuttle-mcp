//! The supervisor's DevTools mode: first with stand-ins that speak the protocol over
//! descriptors 3 and 4, then with the headless shell through the real proxy.

use super::*;
use crate::cdp::{self, Outcome, Render, Stuck};
use std::os::unix::fs::PermissionsExt;
use std::time::Instant;

/// A browser that answers setup, then runs `on_navigate`. It records its process ID
/// and arguments, and the navigation command, in `directory`.
fn fake_devtools(directory: &Path, on_setup_end: &str, on_navigate: &str) -> String {
    const SCRIPT: &str = r#"#!/usr/bin/perl
use strict;
use warnings;
my $dir = 'DIRECTORY';
sub record { open(my $f, '>', "$dir/$_[0]") or die; print $f $_[1]; close $f; }
record('arguments', join("\n", @ARGV));
record('pid', $$);
open(my $in, '<&=', 3) or die "no descriptor 3";
open(my $out, '>&=', 4) or die "no descriptor 4";
sub emit { my $m = "$_[0]\0"; my $at = 0;
    while ($at < length $m) { $at += syswrite($out, $m, length($m) - $at, $at) // die } }
sub event { emit(qq({"method":"$_[0]","sessionId":"S","params":$_[1]})) }
local $/ = "\0";
while (defined(my $command = <$in>)) {
    my ($id) = $command =~ /"id":(\d+)/;
    my ($method) = $command =~ /"method":"([^"]+)"/;
    if ($method eq 'Page.navigate') {
        record('navigate', $command);
        ON_NAVIGATE;
        next;
    }
    my $result = '{}';
    $result = '{"targetInfos":[{"targetId":"T","type":"page"}]}' if $method eq 'Target.getTargets';
    $result = '{"sessionId":"S"}' if $method eq 'Target.attachToTarget';
    $result = '{"frameTree":{"frame":{"id":"F"}}}' if $method eq 'Page.getFrameTree';
    emit(qq({"id":$id,"result":$result}));
    if ($method eq 'Page.addScriptToEvaluateOnNewDocument') { ON_SETUP_END; }
}
"#;
    let path = directory.join("browser");
    let script = SCRIPT
        .replace("DIRECTORY", directory.to_str().unwrap())
        .replace("ON_SETUP_END", on_setup_end)
        .replace("ON_NAVIGATE", on_navigate);
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_owned()
}

const DOWNLOAD: &str = r#"emit(qq({"id":$id,"result":{"frameId":"F","isDownload":true}}))"#;
const PAGE_URL: &str = "https://example.org/?secret=in-the-pipe";

async fn drive(browser: &str, seconds: u64) -> Result<Outcome, String> {
    let time = Duration::from_secs(seconds);
    let server = built_server();
    let render = worker::run_devtools(&server, browser, &["--flag"], PAGE_URL, time, ());
    tokio::time::timeout(Duration::from_secs(seconds + 10), render)
        .await
        .expect("the render did not end")
}

fn recorded(directory: &Path, name: &str) -> String {
    std::fs::read_to_string(directory.join(name)).unwrap_or_default()
}

/// The run directory named in a fake browser's arguments.
fn run_directory(directory: &Path) -> PathBuf {
    let arguments = recorded(directory, "arguments");
    let profile = arguments
        .lines()
        .find_map(|line| line.strip_prefix("--user-data-dir="))
        .expect("no profile argument");
    Path::new(profile).parent().unwrap().to_owned()
}

fn running(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// Waits a short while for the browser and its run directory to be gone.
fn assert_cleaned_up(directory: &Path) {
    let pid = recorded(directory, "pid");
    let run = run_directory(directory);
    let deadline = Instant::now() + Duration::from_secs(5);
    while running(&pid) || run.exists() {
        assert!(Instant::now() < deadline, "left behind: {pid} or {run:?}");
        thread::sleep(Duration::from_millis(50));
    }
}

#[tokio::test]
async fn the_url_goes_over_the_pipe_and_the_browser_cannot_write_the_result() {
    let dir = tempfile::tempdir().unwrap();
    // Anything the browser prints must not reach the result.
    let noisy = format!("$| = 1; print '+200 settled 0'; {DOWNLOAD}");
    let browser = fake_devtools(dir.path(), "", &noisy);
    assert_eq!(drive(&browser, 10).await, Ok(Outcome::Download));
    assert!(recorded(dir.path(), "navigate").contains(PAGE_URL));
    let arguments = recorded(dir.path(), "arguments");
    let arguments: Vec<_> = arguments.lines().skip(1).collect();
    assert_eq!(
        arguments,
        ["--flag", "--remote-debugging-pipe", "about:blank"]
    );
    assert_cleaned_up(dir.path());
}

#[tokio::test]
async fn a_closed_pipe_ends_the_render_though_the_browser_lives_on() {
    let dir = tempfile::tempdir().unwrap();
    // Ends only if no other process holds the writing end, the supervisor included.
    let browser = fake_devtools(dir.path(), "", "close $out; sleep 20");
    let started = Instant::now();
    assert_eq!(drive(&browser, 15).await, Ok(Outcome::Broken));
    assert!(started.elapsed() < Duration::from_secs(8));
    assert_cleaned_up(dir.path());
}

#[tokio::test]
async fn a_refusal_seen_before_the_browser_goes_is_still_the_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let refused = r#"event('Page.frameStartedNavigating', '{"frameId":"F","loaderId":"L","navigationType":"differentDocument"}');
        event('Network.requestWillBeSent', '{"requestId":"L","type":"Document","frameId":"F","request":{"url":"http://10.0.0.1/"}}');
        event('Network.responseReceived', '{"requestId":"L","type":"Document","frameId":"F","response":{"status":403,"headers":{"scuttle-refused":"PRIVATE_ADDRESS"}}}');
        exit 0"#;
    let browser = fake_devtools(dir.path(), "", refused);
    assert_eq!(
        drive(&browser, 10).await,
        Ok(Outcome::Refused(proxy::Refused::PrivateAddress))
    );
    assert_cleaned_up(dir.path());
}

#[tokio::test]
async fn a_message_over_the_cap_is_the_size_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let endless = format!(
        "my $block = 'x' x 1048576; for (1 .. {}) {{ syswrite($out, $block) // last }} sleep 20",
        cdp::MAX_MESSAGE_BYTES / 1_048_576 + 2
    );
    let browser = fake_devtools(dir.path(), "", &endless);
    assert_eq!(drive(&browser, 20).await, Ok(Outcome::TooLarge));
    assert_cleaned_up(dir.path());
}

#[tokio::test]
async fn a_browser_that_exits_or_does_not_start_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let browser = fake_browser(dir.path(), "exit 2");
    assert_eq!(drive(&browser, 10).await, Ok(Outcome::Broken));
    assert_eq!(
        drive("/not/a/browser", 10).await,
        Err("Could not start the browser".into())
    );
}

#[test]
fn a_browser_that_stops_reading_cannot_block_the_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let browser = fake_devtools(dir.path(), "sleep 20", "");
    let mut supervisor = std::process::Command::new(built_server())
        .arg(worker::ARG)
        .args(["devtools", "1500", &browser])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // Far more than a pipe holds, so writing the navigation cannot finish.
    let url = format!("https://example.org/{}\n", "a".repeat(1_000_000));
    let mut stdin = supervisor.stdin.take().unwrap();
    stdin.write_all(url.as_bytes()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let code = loop {
        if let Some(status) = supervisor.try_wait().unwrap() {
            break status.code();
        }
        if Instant::now() >= deadline {
            let _ = supervisor.kill();
            let _ = supervisor.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(50));
    };
    drop(stdin);
    assert_eq!(code, Some(124));
    assert_cleaned_up(dir.path());
}

#[tokio::test]
async fn an_abandoned_render_is_cleaned_up_before_what_it_held_is_released() {
    let dir = tempfile::tempdir().unwrap();
    let browser = fake_devtools(dir.path(), "", "sleep 20");
    let slots = Arc::new(Semaphore::new(1));
    let slot = slots.clone().acquire_owned().await.unwrap();
    let server = built_server();
    let time = Duration::from_secs(20);
    let render = worker::run_devtools(&server, &browser, &[], PAGE_URL, time, slot);
    let navigating = async {
        while recorded(dir.path(), "navigate").is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        ended = render => panic!("ended: {ended:?}"),
        () = navigating => {}
        () = tokio::time::sleep(Duration::from_secs(8)) => panic!("no navigation"),
    }
    let released = tokio::time::timeout(Duration::from_secs(5), slots.acquire());
    assert!(released.await.is_ok(), "the slot was never released");
    assert!(!running(&recorded(dir.path(), "pid")));
    assert!(!run_directory(dir.path()).exists());
}

#[test]
fn every_outcome_crosses_the_result_frame() {
    let page = |status, settled| Outcome::Page {
        status,
        url: "https://example.org/a b".into(),
        html: "<p>\u{436}\n+-</p>".into(),
        settled,
    };
    let mut outcomes = vec![
        page(Some(200), true),
        page(None, false),
        Outcome::Tunnel("[::1]:443".into()),
        Outcome::Net(None),
        Outcome::Net(Some("net::ERR_FAILED".into())),
        Outcome::Download,
        Outcome::TooLarge,
        Outcome::TimedOut,
        Outcome::Stuck(Stuck::Navigating),
        Outcome::Stuck(Stuck::Dialogs),
        Outcome::Stuck(Stuck::Unresponsive),
        Outcome::Broken,
    ];
    use proxy::Refused::*;
    outcomes.extend(
        [
            PrivateAddress,
            BadRequest,
            CannotFetch,
            CannotConnect,
            BadResponse,
            RequestLimit,
        ]
        .map(Outcome::Refused),
    );
    for outcome in outcomes {
        let frame = worker::encode(&outcome);
        assert_eq!(worker::decode(&frame), Some(outcome), "{frame:?}");
    }
    for bad in [
        &b""[..],
        b"+200 settled 9 0\nshort",
        b"+200 settled 1\nahtml",
        b"+200 settled 18446744073709551615 2\nab",
        b"-tunnel 9\na:1",
        b"-no 0\n",
    ] {
        assert_eq!(worker::decode(bad), None, "{bad:?}");
    }
}

#[test]
fn a_page_frame_cut_short_or_run_on_is_not_a_page() {
    let page = Outcome::Page {
        status: Some(200),
        url: "https://example.org/".into(),
        html: "<p>text</p>".into(),
        settled: true,
    };
    let frame = worker::encode(&page);
    assert_eq!(worker::decode(&frame), Some(page));
    for length in 0..frame.len() {
        assert_eq!(worker::decode(&frame[..length]), None, "cut at {length}");
    }
    assert_eq!(worker::decode(&[&frame[..], b"x"].concat()), None);
}

/// Records the order of calls. Each message received brings another, without end.
struct Flooded {
    more: cdp::Sender,
    calls: Vec<(&'static str, Duration)>,
}

impl worker::Machine for Flooded {
    fn receive(&mut self, now: Duration, _: &[u8]) {
        self.calls.push(("receive", now));
        // Stops a turn that would never end from hanging the test.
        if self.calls.len() < 100 {
            assert!(self.more.send(b"again".to_vec()));
        }
    }

    fn tick(&mut self, now: Duration) {
        self.calls.push(("tick", now));
    }
}

#[test]
fn a_turn_takes_what_was_queued_then_ticks_even_in_an_endless_flood() {
    let (sender, messages) = cdp::queue(cdp::QUEUE_BYTES);
    for _ in 0..5 {
        assert!(sender.send(b"event".to_vec()));
    }
    let mut machine = Flooded {
        more: sender,
        calls: Vec::new(),
    };
    let now = Duration::from_secs(1);
    assert!(worker::turn(
        &messages,
        Duration::ZERO,
        || now,
        &mut machine
    ));
    let mut expected = vec![("receive", now); 5];
    expected.push(("tick", now));
    assert_eq!(machine.calls, expected);
}

/// A render whose dialog command is awaiting its reply, which is due within 2 s.
fn awaiting_a_dialog() -> (Render, u64) {
    let mut render = Render::new(PAGE_URL.into());
    let results = [
        r#"{"targetInfos":[{"targetId":"T","type":"page"}]}"#,
        r#"{"sessionId":"S"}"#,
        "{}",
        "{}",
        "{}",
        r#"{"frameTree":{"frame":{"id":"F"}}}"#,
        "{}",
        "{}",
        "{}",
        "{}",
    ];
    for (index, result) in results.iter().enumerate() {
        let reply = format!(r#"{{"id":{},"result":{result}}}"#, index + 1);
        render.receive(Duration::ZERO, reply.as_bytes());
    }
    render.take_output();
    let dialog =
        br#"{"method":"Page.javascriptDialogOpening","sessionId":"S","params":{"type":"alert"}}"#;
    render.receive(Duration::ZERO, dialog);
    let sent = render.take_output().concat();
    let sent: serde_json::Value = serde_json::from_slice(&sent[..sent.len() - 1]).unwrap();
    assert_eq!(sent["method"], "Page.handleJavaScriptDialog");
    (render, sent["id"].as_u64().unwrap())
}

#[test]
fn a_reply_already_queued_behind_a_flood_is_not_unresponsive() {
    let late = Duration::from_secs(10);
    let (mut unanswered, _) = awaiting_a_dialog();
    unanswered.tick(late);
    assert_eq!(
        unanswered.outcome(),
        Some(&Outcome::Stuck(Stuck::Unresponsive))
    );
    let (mut render, id) = awaiting_a_dialog();
    let (sender, messages) = cdp::queue(cdp::QUEUE_BYTES);
    for _ in 0..500 {
        assert!(sender.send(br#"{"method":"Page.other","sessionId":"S"}"#.to_vec()));
    }
    assert!(sender.send(format!(r#"{{"id":{id},"result":{{}}}}"#).into_bytes()));
    assert!(worker::turn(
        &messages,
        Duration::ZERO,
        || late,
        &mut render
    ));
    assert_eq!(render.outcome(), None);
}

// ------------------------------------------------------------------ headless shell

/// Renders with the headless shell through the real proxy, as a local call would.
async fn render_local(url: &str) -> (Outcome, proxy::Refusals) {
    let browser = env::var("SCUTTLE_MCP_BROWSER")
        .ok()
        .or_else(find_browser)
        .expect("these tests need headless Chromium");
    assert!(browser.ends_with("headless-shell") || browser.ends_with("headless_shell"));
    let reach = proxy::Reach::for_call(&Url::parse(url).unwrap(), true, true).unwrap();
    let proxy = proxy::start(reach, open_guard()).await.unwrap();
    let refusals = proxy.refusals.clone();
    let proxy_args = proxy::browser_args(proxy.address);
    let mut arguments = vec![
        "--headless=new",
        "--disable-gpu",
        "--disable-background-networking",
        "--no-first-run",
        "--no-default-browser-check",
    ];
    arguments.extend(proxy_args.iter().map(String::as_str));
    let server = built_server();
    let render = worker::run_devtools(&server, &browser, &arguments, url, BROWSER_TIME, proxy);
    let outcome = tokio::time::timeout(BROWSER_TIME + Duration::from_secs(10), render)
        .await
        .expect("the render did not end")
        .unwrap();
    (outcome, refusals)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs headless Chromium"]
async fn the_headless_shell_renders_a_local_page_over_the_pipe() {
    let body =
        "<p id=t></p><script>t.textContent='script ran \\u0436\\u20ac\\ud83d\\ude00'</script>";
    let url = fixture(200, "text/html; charset=utf-8", body.into(), "");
    let (outcome, _) = render_local(&url).await;
    let Outcome::Page {
        status,
        url: reached,
        html,
        settled,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!((status, reached, settled), (Some(200), url, true));
    assert!(
        html.contains("script ran \u{436}\u{20ac}\u{1f600}"),
        "{html}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs headless Chromium"]
async fn the_headless_shell_reports_redirects_that_the_proxy_refuses() {
    let plain = fixture(
        302,
        "text/plain",
        Vec::new(),
        "Location: http://10.255.255.1/\r\n",
    );
    let (outcome, _) = render_local(&plain).await;
    assert_eq!(outcome, Outcome::Refused(proxy::Refused::PrivateAddress));
    let tls = fixture(
        302,
        "text/plain",
        Vec::new(),
        "Location: https://10.255.255.1/\r\n",
    );
    let (outcome, refusals) = render_local(&tls).await;
    assert_eq!(outcome, Outcome::Tunnel("10.255.255.1:443".into()));
    let target = Url::parse("https://10.255.255.1:443").unwrap();
    assert_eq!(
        refusals.tunnel(&target),
        Some(proxy::Refused::PrivateAddress)
    );
}

/// Chromium escapes every character outside ASCII in its JSON, so this 15 MB page is
/// a message of about 45 MB.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs headless Chromium"]
async fn the_headless_shell_returns_a_large_page_that_is_not_ascii() {
    let text = "\u{436}".repeat(7_500_000);
    let body = format!("<script type=\"text/plain\">{text}</script>");
    let url = fixture(200, "text/html; charset=utf-8", body.into_bytes(), "");
    let (outcome, _) = render_local(&url).await;
    let Outcome::Page { html, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(html.contains(&text), "{} bytes", html.len());
}
