//! Hostile-input and process-lifetime tests that call the tools directly, because they
//! need a local fixture that the released server refuses to fetch.
//!
//! Where a test must watch or kill "the server", another copy of this test binary
//! stands in for it (`tool_host`), so only its own children are its descendants.
use super::process::{alive, assert_all_exit, descendants, wait_for};
use super::*;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
};

/// A table whose rendering work and memory grow as spans times rows.
fn table_bomb(size: usize) -> Vec<u8> {
    format!(
        "<table><tr>{}{}</table>",
        "<td rowspan=1000000000>".repeat(size),
        "<tr><td>".repeat(size)
    )
    .into_bytes()
}

/// Forms that each draw the next one twice, so work doubles at every level.
fn pdf_bomb(depth: usize) -> Vec<u8> {
    let stream = |extra: &str, body: &str| {
        format!(
            "<< {extra} /Length {} >>\nstream\n{body}\nendstream",
            body.len()
        )
    };
    // Object 4 is the page content; forms start at object 5.
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /XObject << /F 5 0 R >> >> /Contents 4 0 R >>".to_owned(),
        stream("", "/F Do"),
    ];
    for level in 0..depth {
        let form = "/Type /XObject /Subtype /Form /BBox [0 0 10 10]";
        objects.push(if level + 1 == depth {
            stream(form, "0 0 1 1 re f")
        } else {
            let resources = format!(
                "{form} /Resources << /XObject << /F {} 0 R >> >>",
                level + 6
            );
            stream(&resources, "/F Do /F Do")
        });
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = out.len();
    let size = objects.len() + 1;
    out.extend(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    out
}

/// Serves one fixed body to every request, under the fixture name.
fn serving(content_type: &'static str, body: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 8192]);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    format!("http://{FIXTURE_HOST}:{port}/")
}

/// Tools whose parsing children are real, but may allocate only 64 MiB. Reaching the
/// production limit takes the table bomb seconds, so on a slow machine the time limit
/// could come first. This one it reaches in a fraction of a second.
fn web_with_less_parsing_memory(directory: &Path) -> WebTools {
    // The fifth argument is the memory limit. The child is started only if the server
    // asked for 1 GiB, so this also fails if that limit changes.
    let script = fake_browser(
        directory,
        &format!(
            "[ \"$5\" = 1073741824 ] || exit 1\nworker=$1 job=$2 parent=$3 time=$4\nshift 5\nexec '{}' \"$worker\" \"$job\" \"$parent\" \"$time\" {} \"$@\"",
            built_server().display(),
            64 << 20
        ),
    );
    WebTools {
        worker: script.into(),
        ..web("http://127.0.0.1:1")
    }
}

#[tokio::test]
async fn a_table_bomb_is_stopped_and_the_tools_keep_working() {
    let directory = tempfile::tempdir().unwrap();
    let tools = web_with_less_parsing_memory(directory.path());
    let url = serving("text/html", table_bomb(2500));
    let error = tools.fetch(fetch(&url)).await.unwrap_err();
    assert!(error.contains("too much memory"), "{error}");
    let fine = serving("text/html", b"<h1>still here</h1>".to_vec());
    let result = tools.fetch(fetch(&fine)).await.unwrap();
    assert!(page_text(&result).contains("still here"));
}

#[tokio::test]
async fn a_scanned_page_without_text_renders_as_an_image() {
    // A 2x2 red image, stored uncompressed as hex, drawn on the page.
    let pixels = "FF0000".repeat(4) + ">";
    // The same page with and without the drawing, so only the image can differ.
    let scanned = |content: &str| {
        pdf_from_objects(&[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /XObject << /Im1 4 0 R >> >> /Contents 5 0 R >>".into(),
            format!("<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length {} >>\nstream\n{pixels}\nendstream", pixels.len()),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ])
    };
    let pdf = scanned("q 100 0 0 100 40 40 cm /Im1 Do Q");
    let blank = render_pdf_page(scanned("q Q"), 1).unwrap();
    let url = serving("application/pdf", pdf);
    let tools = web("http://127.0.0.1:1");
    let result = tools.pdf_page_image(page(&url, 1)).await.unwrap();
    let image = serde_json::to_value(&result[1]).unwrap();
    assert_eq!(image["mimeType"], "image/png");
    let png = BASE64.decode(image["data"].as_str().unwrap()).unwrap();
    assert!(png.starts_with(b"\x89PNG"));
    assert_ne!(png, blank, "the image was not drawn");
}

#[tokio::test]
async fn a_fetched_image_is_returned_unchanged() {
    let png = b"\x89PNG\r\n\x1a\nnot really pixels".to_vec();
    let url = serving("image/png", png.clone());
    let result = web("http://127.0.0.1:1").fetch(fetch(&url)).await.unwrap();
    let image = serde_json::to_value(&result[1]).unwrap();
    assert_eq!(BASE64.decode(image["data"].as_str().unwrap()).unwrap(), png);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_few_calls_download_at_once() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{FIXTURE_HOST}:{}/",
        listener.local_addr().unwrap().port()
    );
    let open = Arc::new(AtomicUsize::new(0));
    let (count, mut held) = (open.clone(), Vec::new());
    thread::spawn(move || {
        for stream in listener.incoming() {
            count.fetch_add(1, Ordering::SeqCst);
            held.push(stream.unwrap()); // Never answered.
        }
    });
    let tools = web("http://127.0.0.1:1");
    let mut calls = tokio::task::JoinSet::new();
    for _ in 0..10 {
        let (first, second, url) = (tools.clone(), tools.clone(), url.clone());
        let other = url.clone();
        calls.spawn(async move { drop(first.fetch(fetch(&url)).await) });
        calls.spawn(async move { drop(second.pdf_page_image(page(&other, 1)).await) });
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(open.load(Ordering::SeqCst), 8);
}

const HOST_TOOL: &str = "SCUTTLE_TEST_HOST_TOOL";
const HOST_URL: &str = "SCUTTLE_TEST_HOST_URL";
const HOST_RESULT: &str = "HOST-RESULT ";

/// Stands in for the server when run by `Host::start`; otherwise does nothing. It makes
/// one tool call, cancels it if a line arrives on stdin, reports the result, and stays
/// alive until stdin closes.
#[test]
fn tool_host() {
    let (Ok(tool), Ok(url)) = (env::var(HOST_TOOL), env::var(HOST_URL)) else {
        return;
    };
    let cancelled = CancellationToken::new();
    let token = cancelled.clone();
    let (closed, wait_for_close) = mpsc::channel::<()>();
    thread::spawn(move || {
        let mut line = String::new();
        loop {
            line.clear();
            if std::io::stdin().lock().read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            token.cancel();
        }
        let _ = closed.send(());
    });
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let result = runtime.block_on(async {
        let tools = web("http://127.0.0.1:1");
        if tool == "web_fetch" {
            tools.web_fetch(Parameters(fetch(&url)), cancelled).await
        } else {
            tools.pdf_page(Parameters(page(&url, 1)), cancelled).await
        }
    });
    println!("{HOST_RESULT}{}", serde_json::to_string(&result).unwrap());
    let _ = wait_for_close.recv();
}

struct Host {
    child: Child,
    results: mpsc::Receiver<String>,
}

impl Host {
    fn start(tool: &str, url: &str) -> Self {
        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "tests::isolated::tool_host", "--nocapture"])
            .env(HOST_TOOL, tool)
            .env(HOST_URL, url)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        // Read on a thread, so waiting for a result can give up.
        let (found, results) = mpsc::channel();
        thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                if let Some((_, result)) = line.split_once(HOST_RESULT) {
                    let _ = found.send(result.to_owned());
                }
            }
        });
        Host { child, results }
    }

    /// The tool's parsing child. Seeing it proves the host test really ran.
    fn worker(&self) -> Vec<u32> {
        wait_for("a parsing child", Duration::from_secs(10), || {
            Some(descendants(self.child.id())).filter(|found| !found.is_empty())
        })
    }

    fn result(&self, limit: Duration) -> String {
        self.results
            .recv_timeout(limit)
            .unwrap_or_else(|error| panic!("no result from the host: {error}"))
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_pdf_page_that_never_finishes_is_stopped() {
    let url = serving("application/pdf", pdf_bomb(40));
    let host = Host::start("pdf_page", &url);
    let workers = host.worker();
    let result = host.result(Duration::from_secs(35));
    assert!(result.contains("PDF page took too long"), "{result}");
    assert_all_exit(&workers);
}

#[test]
fn killing_the_host_stops_its_pdf_workers() {
    for tool in ["web_fetch", "pdf_page"] {
        let url = serving("application/pdf", pdf_bomb(40));
        let mut host = Host::start(tool, &url);
        let workers = host.worker();
        host.child.kill().unwrap();
        host.child.wait().unwrap();
        assert_all_exit(&workers);
    }
}

#[test]
fn cancelling_a_pdf_call_stops_its_worker() {
    for tool in ["web_fetch", "pdf_page"] {
        let url = serving("application/pdf", pdf_bomb(40));
        let mut host = Host::start(tool, &url);
        let workers = host.worker();
        writeln!(host.child.stdin.as_mut().unwrap(), "cancel").unwrap();
        // The host is still alive, and this is well within the worker's own deadline.
        assert_all_exit(&workers);
        assert!(host.child.try_wait().unwrap().is_none());
        let result = host.result(Duration::from_secs(10));
        assert!(result.contains("cancelled"), "{tool}: {result}");
    }
}

const GUARD_FAILURE_DIR: &str = "SCUTTLE_TEST_GUARD_FAILURE_DIR";
/// The supervisor's exit status for a browser that did not start.
const NOT_STARTED: i32 = 126;

/// Stands in for the browser supervisor when run by the test below; otherwise does
/// nothing. Its guard cannot be started, because the program named for it does not
/// exist. That name is given only once the browser has recorded its processes.
#[test]
fn guard_failure_host() {
    let Some(dir) = env::var_os(GUARD_FAILURE_DIR).map(PathBuf::from) else {
        return;
    };
    let browser = dir.join("browser").to_str().unwrap().to_owned();
    let code = worker::browser_supervisor(["20000".to_owned(), browser].into_iter(), || {
        wait_for("the browser", Duration::from_secs(10), || {
            dir.join("processes").exists().then_some(())
        });
        Ok(dir.join("no-such-guard"))
    });
    std::process::exit(code.unwrap_or(1));
}

/// A process started for one test, with the processes it recorded. All of them are
/// ended when dropped, so that a failing test leaves nothing running.
struct Supervised {
    host: Child,
    browser: Vec<u32>,
}

impl Drop for Supervised {
    fn drop(&mut self) {
        let _ = self.host.kill();
        let _ = self.host.wait();
        for pid in self.browser.iter().filter(|pid| alive(**pid)) {
            let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
        }
    }
}

#[test]
fn a_guard_that_cannot_start_leaves_no_browser_or_run_directory() {
    let dir = tempfile::tempdir().unwrap();
    let temporary = dir.path().join("tmp");
    std::fs::create_dir(&temporary).unwrap();
    let record = dir.path().join("processes");
    // A browser with a child of its own, which records both and whether it was given
    // a profile. It outlasts every wait below.
    let script = format!(
        "#!/bin/sh\n/bin/sleep 60 &\n[ -d \"${{1#--user-data-dir=}}\" ] && profile=\"${{1#--user-data-dir=}}\"\necho \"$$ $!\" \"$profile\" > '{0}.new'\n/bin/mv '{0}.new' '{0}'\nwait\n",
        record.display()
    );
    // A child writes the file, so this process never has it open for writing, which
    // would stop Linux from running it ("text file busy").
    let mut writer = Command::new("/bin/sh")
        .args(["-c", "cat >\"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(dir.path().join("browser"))
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = writer.stdin.take().unwrap();
    input.write_all(script.as_bytes()).unwrap();
    drop(input);
    assert!(writer.wait().unwrap().success());

    let host = Command::new(env::current_exe().unwrap())
        .args(["--exact", "tests::isolated::guard_failure_host"])
        .env(GUARD_FAILURE_DIR, dir.path())
        .env("TMPDIR", &temporary)
        // Held open: closing it would be an order to stop the browser.
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut supervised = Supervised {
        host,
        browser: Vec::new(),
    };
    let recorded = wait_for("the browser", Duration::from_secs(10), || {
        std::fs::read_to_string(&record).ok()
    });
    let mut fields = recorded.split_whitespace();
    supervised.browser = fields
        .by_ref()
        .take(2)
        .map(|f| f.parse().unwrap())
        .collect();
    assert_eq!(supervised.browser.len(), 2, "{recorded:?}");
    // The run directory really was inside the private temporary directory.
    let profile = fields.next().expect("the browser was given no profile");
    assert!(Path::new(profile).starts_with(&temporary), "{profile}");

    let status = wait_for("the supervisor to give up", Duration::from_secs(10), || {
        supervised.host.try_wait().unwrap()
    });
    assert_eq!(status.code(), Some(NOT_STARTED));
    assert_all_exit(&supervised.browser);
    // They are gone, so their ids may be reused: don't signal them when dropping.
    supervised.browser.clear();
    let left: Vec<_> = std::fs::read_dir(&temporary)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "left in the temporary directory: {left:?}");
}
