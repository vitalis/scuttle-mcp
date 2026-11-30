//! What callers are told, and what is left behind, when something fails.
use super::*;
use crate::network::{Network, PublicResolver, Refusal, resolve_public};
use reqwest::dns::Resolve;
use std::{
    os::unix::process::CommandExt,
    process::{Command, ExitStatus, Stdio},
    time::Instant,
};

/// Tools whose parsing children are a script that takes the input and then runs `ending`.
fn tools_with_child(directory: &Path, ending: &str) -> WebTools {
    let script = fake_browser(directory, &format!("/bin/cat >/dev/null\n{ending}"));
    WebTools {
        worker: script.into(),
        ..web("http://127.0.0.1:1")
    }
}

/// The scripts end as real children do: 124 is out of time and 125 out of memory. Tests
/// of real children show that they end this way.
#[tokio::test]
async fn each_way_a_parsing_child_fails_is_explained_to_the_caller() {
    let crashed = [
        "Could not read the HTML page",
        "Could not extract PDF text",
        "PDF page rendering failed",
    ];
    let cases = [
        (
            "exit 124",
            [
                "HTML page took too long to convert",
                "PDF text extraction took too long",
                "PDF page took too long to render",
            ],
        ),
        (
            "exit 125",
            [
                "HTML page needs too much memory to convert",
                "PDF text extraction needs too much memory",
                "PDF page needs too much memory to render",
            ],
        ),
        ("kill -KILL $$", crashed),
        // A successful exit with output must still not count without its status prefix.
        ("printf 'unmarked output'", crashed),
        ("printf '+partial output'; exit 1", crashed),
    ];
    for (ending, [html, text, image]) in cases {
        let directory = tempfile::tempdir().unwrap();
        let tools = tools_with_child(directory.path(), ending);
        let url = fixture(200, "text/html", b"<p>x</p>".to_vec(), "");
        let error = tools.fetch(fetch(&named(&url))).await.unwrap_err();
        assert_eq!(error, html, "{ending}");
        let url = fixture(200, "application/pdf", pdf(), "");
        let error = tools.fetch(fetch(&named(&url))).await.unwrap_err();
        assert_eq!(
            error,
            format!("{text}; try pdf_page for a visual page"),
            "{ending}"
        );
        let url = fixture(200, "application/pdf", pdf(), "");
        let error = tools
            .pdf_page_image(page(&named(&url), 1))
            .await
            .unwrap_err();
        assert_eq!(error, image, "{ending}");
    }
}

/// The child only sleeps, so no memory limit can end it: only the server's time limit
/// gives this answer.
#[tokio::test]
async fn html_conversion_is_stopped_after_five_seconds() {
    let directory = tempfile::tempdir().unwrap();
    let tools = tools_with_child(directory.path(), "exec /bin/sleep 30");
    let url = fixture(200, "text/html", b"<p>x</p>".to_vec(), "");
    let started = Instant::now();
    let error = tools.fetch(fetch(&named(&url))).await.unwrap_err();
    let waited = started.elapsed();
    assert_eq!(error, "HTML page took too long to convert");
    let expected = Duration::from_secs(5)..Duration::from_secs(10);
    assert!(expected.contains(&waited), "{waited:?}");
}

/// No page is known that the converter refuses, so the child's refusal is a script's.
#[tokio::test]
async fn html_that_cannot_be_converted_is_an_error() {
    let directory = tempfile::tempdir().unwrap();
    let tools = tools_with_child(directory.path(), "printf -- '-converter reason'");
    let url = fixture(200, "text/html", b"<p>x</p>".to_vec(), "");
    let result = tools.fetch(fetch(&named(&url))).await;
    assert_eq!(result.unwrap_err(), "Could not read the HTML page");
}

#[tokio::test]
async fn a_body_cut_short_is_an_error_rather_than_partial_content() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = stream.read(&mut [0; 8192]);
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 100\r\nConnection: close\r\n\r\npartial",
        );
    });
    let result = web(&url).fetch(fetch(&named(&url))).await;
    assert_eq!(result.unwrap_err(), "Could not read the response");
}

/// A resolver that cannot answer: it reports an error, or panics.
struct BrokenLookup {
    panics: bool,
}

impl Network for BrokenLookup {
    fn lookup(&self, _: &str) -> std::io::Result<Vec<IpAddr>> {
        assert!(!self.panics, "the resolver panicked, as this test asks");
        Err(std::io::Error::other("no such name"))
    }

    fn interfaces(&self) -> Option<Vec<Interface>> {
        Some(Vec::new())
    }
}

#[tokio::test]
async fn a_failed_lookup_is_not_reported_as_a_blocked_address() {
    for panics in [false, true] {
        let guard = guard_with(Arc::new(BrokenLookup { panics }), "");
        let slots = crate::network::Pools::new().direct();
        let result = resolve_public(guard.clone(), "name.test".into(), 80, &slots).await;
        assert!(
            matches!(result, Err(Refusal::Lookup(_))),
            "{panics}: {result:?}"
        );
        let tools = WebTools {
            client: fetch_client_builder(guard.clone()).build().unwrap(),
            guard,
            ..web("http://127.0.0.1:1")
        };
        let error = tools.fetch(fetch("http://name.test/")).await.unwrap_err();
        assert_eq!(error, "Could not fetch the page", "{panics}");
    }
}

/// Nothing is connected to: only the addresses the client would be given are read.
#[tokio::test]
async fn the_client_is_given_the_public_addresses_of_a_name() {
    let network: Arc<dyn Network> = Arc::new(FakeNetwork {
        answer: "8.8.8.8",
        interfaces: Some(("192.168.1.2", "255.255.255.0")),
    });
    let resolver = PublicResolver(guard_with(network, ""));
    let addresses = resolver.resolve("name.test".parse().unwrap()).await;
    let addresses: Vec<SocketAddr> = addresses.unwrap_or_else(|e| panic!("{e}")).collect();
    assert_eq!(addresses, ["8.8.8.8:0".parse().unwrap()]);
}

/// Waits for a child of this test, killing it if it does not end.
fn ended(child: &mut std::process::Child) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the child did not end");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Runs a browser supervisor that makes its run directory in `temporary`, and returns
/// its exit code and what it wrote to stderr, which must be short.
fn supervise(temporary: &Path, browser: &str) -> (Option<i32>, String) {
    let mut supervisor = Command::new(built_server())
        .arg(worker::ARG)
        .args(["browser", "5000", browser])
        .env("TMPDIR", temporary)
        // Held open, as by a server that is still waiting.
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Not waited on: a supervisor that could not start closes the pipe unread.
    let _ = std::io::Write::write_all(
        supervisor.stdin.as_mut().unwrap(),
        b"https://example.org/\n",
    );
    let status = ended(&mut supervisor);
    let mut warnings = String::new();
    supervisor
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut warnings)
        .unwrap();
    (status.code(), warnings)
}

/// The exit code with which a supervisor says it could not start the browser.
const NOT_STARTED: Option<i32> = Some(126);

#[test]
fn a_browser_that_cannot_start_leaves_no_run_directory() {
    let temporary = tempfile::tempdir().unwrap();
    let missing = temporary.path().join("no-such-browser");
    let (code, warnings) = supervise(temporary.path(), missing.to_str().unwrap());
    assert_eq!(code, NOT_STARTED, "{warnings}");
    let left: Vec<_> = std::fs::read_dir(temporary.path()).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn no_browser_is_started_without_a_run_directory() {
    let directory = tempfile::tempdir().unwrap();
    let ran = directory.path().join("ran");
    let browser = fake_browser(directory.path(), &format!(": > '{}'", ran.display()));
    let (code, warnings) = supervise(&directory.path().join("missing"), &browser);
    assert_eq!(code, NOT_STARTED, "{warnings}");
    assert!(!ran.exists(), "the browser ran");
}

#[test]
fn a_run_directory_that_cannot_be_removed_is_reported_and_stays_locked() {
    let directory = tempfile::tempdir().unwrap();
    let temporary = tempfile::tempdir().unwrap();
    // A file beside the profile keeps the run directory from being removed.
    let browser = fake_browser(
        directory.path(),
        "profile=\"${1#--user-data-dir=}\"\n: > \"${profile%/profile}/late\"",
    );
    let (code, warnings) = supervise(temporary.path(), &browser);
    assert_eq!(code, Some(0), "{warnings}");
    let left: Vec<_> = std::fs::read_dir(temporary.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let [run] = left.as_slice() else {
        panic!("{left:?}")
    };
    // So that a later sweep can still finish the removal.
    assert!(run.join("owner.lock").is_file());
    let name = run.file_name().unwrap().to_str().unwrap();
    assert!(
        warnings.contains("Could not remove the browser directory") && warnings.contains(name),
        "{warnings}"
    );
}

/// Signalling group 0 would signal the guard's own group, so the guard gets a group of
/// its own: if it ever did signal, it would reach nothing else. Group 1 is not tried, as
/// signalling it as root reaches every process.
#[test]
fn a_guard_refuses_a_process_group_that_is_not_a_browsers() {
    let temporary = tempfile::tempdir().unwrap();
    let run = temporary.path().join("run");
    std::fs::create_dir_all(run.join("profile")).unwrap();
    std::fs::write(run.join("owner.lock"), "").unwrap();
    let mut guard = Command::new(built_server())
        .arg(worker::ARG)
        .args(["guard", "0"])
        .arg(&run)
        // Closed at once, which otherwise orders a cleanup.
        .stdin(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    // An exit code shows that no signal ended it.
    assert_eq!(ended(&mut guard).code(), Some(1));
    assert!(run.join("profile").is_dir());
}
