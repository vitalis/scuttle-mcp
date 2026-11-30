use super::*;

#[path = "../tests/support/environment.rs"]
mod environment;
#[path = "../tests/support/process.rs"]
mod process;

mod conversion;
mod devtools;
mod failures;
mod isolated;
mod paging;
mod queue;
mod render;
mod search;
mod sweep;
mod switch;

use crate::network::{Guard, Interface, is_public, is_reachable_target, vet_answer};
use std::net::{IpAddr, SocketAddr};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    thread,
};

fn fixture(status: u16, content_type: &str, body: Vec<u8>, extra: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let content_type = content_type.to_owned();
    let extra = extra.to_owned();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 8192];
        let _ = stream.read(&mut request);
        let header = format!(
            "HTTP/1.1 {status} Test\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
            body.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(&body);
    });
    format!("http://{addr}/")
}
/// A made-up name that the test client alone resolves to this machine. Production code
/// has no way to do this: literals, other names and redirects stay filtered.
const FIXTURE_HOST: &str = "fixture.test";

/// The same local fixture, addressed by the fixture name.
fn named(url: &str) -> String {
    url.replacen("127.0.0.1", FIXTURE_HOST, 1)
}

fn web(url: &str) -> WebTools {
    WebTools {
        client: fetch_client_builder(open_guard())
            // Port 0 leaves the URL's port in charge.
            .resolve(FIXTURE_HOST, ([127, 0, 0, 1], 0).into())
            .build()
            .unwrap(),
        search_client: search_client_builder(&http_url(url).unwrap())
            .build()
            .unwrap(),
        search_endpoint: http_url(url).unwrap(),
        local_render: false,
        worker: built_server(),
        children: Arc::new(Semaphore::new(MAX_CHILDREN)),
        requests: Arc::new(Semaphore::new(MAX_REQUESTS)),
        admitted: Arc::new(Semaphore::new(MAX_REQUESTS + MAX_WAITING)),
        searches: Arc::new(Semaphore::new(MAX_SEARCHES)),
        searches_admitted: Arc::new(Semaphore::new(MAX_SEARCHES + MAX_WAITING)),
        guard: open_guard(),
    }
}
/// A guard with an empty block list.
fn open_guard() -> Guard {
    guard_with(network::system(), "")
}
/// A guard whose block list is read as the server reads `SCUTTLE_MCP_BLOCK`.
pub(crate) fn guard_with(network: Arc<dyn network::Network>, block: &str) -> Guard {
    let config =
        config::Config::load(|name| (name == "SCUTTLE_MCP_BLOCK").then(|| block.into())).unwrap();
    Guard {
        network,
        block: config.block,
    }
}
/// The server binary, which Cargo builds for the targets in `tests/`.
pub(crate) fn built_server() -> PathBuf {
    let test_binary = std::env::current_exe().unwrap();
    // How deep the test binary sits depends on the Cargo version. The newer layout also
    // has a directory with the server's name, so only a file counts.
    let server = test_binary
        .ancestors()
        .skip(1)
        .map(|folder| folder.join("scuttle-mcp"))
        .find(|candidate| candidate.is_file())
        .expect("run `cargo test`, which builds the server");
    let modified = |path: &Path| std::fs::metadata(path).and_then(|file| file.modified());
    let built = modified(&server).expect("run `cargo test`, which builds the server");
    for source in [
        "src/cdp.rs",
        "src/config.rs",
        "src/html.rs",
        "src/main.rs",
        "src/network.rs",
        "src/proxy.rs",
        "src/sweep.rs",
        "src/window.rs",
        "src/worker.rs",
    ] {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(source);
        assert!(
            built >= modified(&source).unwrap(),
            "the server is older than its source; run `cargo test`, not `cargo test --bins`"
        );
    }
    server
}
fn guarded(search_url: &str) -> WebTools {
    WebTools {
        client: fetch_client_builder(open_guard()).build().unwrap(),
        ..web(search_url)
    }
}
fn search(query: &str, limit: Option<usize>) -> SearchArgs {
    SearchArgs {
        query: query.into(),
        max_results: limit,
    }
}
fn fetch(url: &str) -> FetchArgs {
    FetchArgs {
        url: url.into(),
        render_js: None,
        start_index: None,
        max_length: None,
    }
}
fn page(url: &str, page: u32) -> PdfPageArgs {
    PdfPageArgs {
        url: url.into(),
        page,
    }
}
/// `--exact` with a wrong name runs nothing and still succeeds.
fn assert_ran_one(output: &[u8]) {
    let output = String::from_utf8_lossy(output);
    assert!(output.contains("running 1 test"), "no test ran: {output}");
}
fn block_text(block: &ContentBlock) -> String {
    serde_json::to_value(block).unwrap()["text"]
        .as_str()
        .unwrap()
        .to_owned()
}
/// What the server says about a text result, from its first block.
fn description(blocks: &[ContentBlock]) -> serde_json::Value {
    serde_json::from_str(&block_text(&blocks[0])).unwrap()
}
/// The page's text in a text result. Fails if there is none, so that a check for what a
/// page must not contain cannot pass by looking at nothing.
fn page_text(blocks: &[ContentBlock]) -> String {
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    block_text(&blocks[1])
}
fn pdf() -> Vec<u8> {
    pdf_with_stream("BT /F1 24 Tf 60 700 Td (Hello PDF) Tj ET")
}
fn pdf_with_stream(stream: &str) -> Vec<u8> {
    let objects: [String; 5] = ["<< /Type /Catalog /Pages 2 0 R >>".into(), "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(), "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".into(), "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(), format!("<< /Length {} >>\nstream\n{}\nendstream", stream.len(), stream)];
    pdf_from_objects(&objects)
}
fn pdf_from_objects(objects: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0];
    for (i, obj) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{}\nendobj\n", i + 1, obj).as_bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets.iter().skip(1) {
        out.extend(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}
#[test]
fn url_validation_and_image_signatures() {
    for url in ["https://example.com/", "http://127.0.0.1:80/x"] {
        assert!(http_url(url).is_ok());
    }
    for url in [
        "not a url",
        "file:///tmp/file",
        "https://user@example.com",
        "https://user:secret@example.com",
    ] {
        assert!(http_url(url).is_err());
    }
    for (input, mime) in [
        (b"\x89PNG\r\n\x1a\n".as_slice(), "image/png"),
        (b"\xff\xd8\xff", "image/jpeg"),
        (b"GIF87a", "image/gif"),
        (b"GIF89a", "image/gif"),
        (b"RIFF0000WEBP", "image/webp"),
    ] {
        assert_eq!(image_mime(input), Some(mime));
    }
    assert_eq!(image_mime(b"RIFF0000nope"), None);
    assert_eq!(image_mime(b""), None);
}
#[tokio::test]
async fn search_validates_query_and_limit_before_network() {
    let tools = web("http://127.0.0.1:1");
    for q in ["".to_owned(), "  ".into(), "x".repeat(2001)] {
        assert!(
            tools
                .search(search(&q, None))
                .await
                .unwrap_err()
                .contains("query")
        );
    }
    for limit in [0, 11] {
        assert!(
            tools
                .search(search("x", Some(limit)))
                .await
                .unwrap_err()
                .contains("max_results")
        );
    }
    assert!(
        tools
            .search(search("x", None))
            .await
            .unwrap_err()
            .contains("reach")
    );
}
#[tokio::test]
async fn search_filters_results_bounds_fields_and_applies_limit() {
    let payload = serde_json::json!({"results": [{"url":"file:///x"}, {"url":"https://one.example", "title":"T".repeat(600), "content":"S".repeat(1300)}, {"url":"https://two.example"}, {"url":5}]}).to_string();
    let url = fixture(200, "application/json", payload.into_bytes(), "");
    let out: serde_json::Value =
        serde_json::from_str(&web(&url).search(search(" query ", Some(1))).await.unwrap()).unwrap();
    assert_eq!(out.as_array().unwrap().len(), 1);
    assert_eq!(out[0]["title"].as_str().unwrap().len(), 500);
    assert_eq!(out[0]["snippet"].as_str().unwrap().len(), 1200);
    let url = fixture(
        200,
        "application/json",
        br#"{"results":[{"url":"https://one.example"}]}"#.to_vec(),
        "",
    );
    let out: serde_json::Value =
        serde_json::from_str(&web(&url).search(search("q", None)).await.unwrap()).unwrap();
    assert_eq!(out[0]["title"], "");
}
#[tokio::test]
async fn search_reports_service_errors_and_invalid_responses() {
    for (status, body, expected) in [
        (503, "{}", "HTTP 503"),
        (200, "bad", "invalid JSON"),
        (200, "{}", "invalid result list"),
    ] {
        let url = fixture(status, "application/json", body.as_bytes().to_vec(), "");
        assert!(
            web(&url)
                .search(search("x", None))
                .await
                .unwrap_err()
                .contains(expected)
        );
    }
    let url = fixture(200, "application/json", vec![b'x'; MAX_BYTES + 1], "");
    assert!(
        web(&url)
            .search(search("x", None))
            .await
            .unwrap_err()
            .contains("size limit")
    );
}
#[tokio::test]
async fn fetch_handles_text_html_images_and_unsupported_types() {
    let url = fixture(
        200,
        "text/html",
        b"<html><h1>Hello world</h1></html>".to_vec(),
        "",
    );
    let result = web(&url).fetch(fetch(&named(&url))).await.unwrap();
    assert!(page_text(&result).contains("Hello world"));
    let url = fixture(
        404,
        "application/json",
        br#"{"error":"missing"}"#.to_vec(),
        "",
    );
    let result = web(&url).fetch(fetch(&named(&url))).await.unwrap();
    assert_eq!(description(&result)["status"], 404);
    assert!(page_text(&result).contains("missing"));
    let url = fixture(200, "application/octet-stream", b"GIF89a".to_vec(), "");
    let result = web(&url).fetch(fetch(&named(&url))).await.unwrap();
    assert_eq!(
        serde_json::to_value(&result[1]).unwrap()["mimeType"],
        "image/gif"
    );
    let url = fixture(200, "application/octet-stream", b"unknown".to_vec(), "");
    assert!(
        web(&url)
            .fetch(fetch(&named(&url)))
            .await
            .unwrap_err()
            .contains("Unsupported")
    );
    assert!(
        web("http://127.0.0.1:1")
            .fetch(fetch("http://fixture.test:1"))
            .await
            .unwrap_err()
            .contains("fetch")
    );
}
#[tokio::test]
async fn fetch_extracts_pdf_and_reports_corrupt_pdf() {
    let url = fixture(200, "application/pdf", pdf(), "");
    let result = web(&url).fetch(fetch(&named(&url))).await.unwrap();
    assert!(page_text(&result).contains("Hello PDF"));
    let url = fixture(200, "application/pdf", b"%PDF-broken".to_vec(), "");
    assert!(
        web(&url)
            .fetch(fetch(&named(&url)))
            .await
            .unwrap_err()
            .contains("extract PDF")
    );
}
#[tokio::test]
async fn pdf_page_validates_input_and_renders() {
    let t = web("http://127.0.0.1:1");
    for n in [0, 10001] {
        assert!(
            t.pdf_page_image(page("http://fixture.test:1", n))
                .await
                .unwrap_err()
                .contains("between")
        );
    }
    assert!(
        t.pdf_page_image(page("file:///tmp/file", 1))
            .await
            .unwrap_err()
            .contains("HTTP")
    );
    assert!(
        t.pdf_page_image(page("http://fixture.test:1", 1))
            .await
            .unwrap_err()
            .contains("fetch")
    );
    let url = fixture(404, "text/plain", b"missing".to_vec(), "");
    assert!(
        web(&url)
            .pdf_page_image(page(&named(&url), 1))
            .await
            .unwrap_err()
            .contains("404")
    );
    let url = fixture(200, "text/plain", b"not a pdf".to_vec(), "");
    assert!(
        web(&url)
            .pdf_page_image(page(&named(&url), 1))
            .await
            .unwrap_err()
            .contains("not a PDF")
    );
    let url = fixture(200, "application/pdf", b"%PDF-broken".to_vec(), "");
    assert!(
        web(&url)
            .pdf_page_image(page(&named(&url), 1))
            .await
            .unwrap_err()
            .contains("open")
    );
    let url = fixture(200, "application/pdf", pdf(), "");
    assert!(
        web(&url)
            .pdf_page_image(page(&named(&url), 2))
            .await
            .unwrap_err()
            .contains("out of range")
    );
    let url = fixture(200, "application/pdf", pdf(), "");
    let result = web(&url)
        .pdf_page_image(page(&named(&url), 1))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&result[1]).unwrap()["mimeType"],
        "image/png"
    );
}
#[tokio::test]
async fn tool_wrappers_return_mcp_errors() {
    let t = web("http://127.0.0.1:1");
    assert_eq!(
        t.web_search(Parameters(search("", None)), CancellationToken::new())
            .await
            .is_error,
        Some(true)
    );
    assert_eq!(
        t.web_fetch(Parameters(fetch("file:///x")), CancellationToken::new())
            .await
            .is_error,
        Some(true)
    );
    assert_eq!(
        t.pdf_page(
            Parameters(page("https://example.com", 0)),
            CancellationToken::new()
        )
        .await
        .is_error,
        Some(true)
    );
    let url = fixture(200, "application/json", b"{\"results\":[]}".to_vec(), "");
    assert_ne!(
        web(&url)
            .web_search(Parameters(search("x", None)), CancellationToken::new())
            .await
            .is_error,
        Some(true)
    );
    let url = fixture(200, "text/plain", b"hi".to_vec(), "");
    assert_ne!(
        web(&url)
            .web_fetch(Parameters(fetch(&named(&url))), CancellationToken::new())
            .await
            .is_error,
        Some(true)
    );
    let url = fixture(200, "application/pdf", pdf(), "");
    assert_ne!(
        web(&url)
            .pdf_page(Parameters(page(&named(&url), 1)), CancellationToken::new())
            .await
            .is_error,
        Some(true)
    );
}

#[test]
fn browser_discovery_uses_cached_shell_then_path_and_handles_missing_home() {
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(find_browser_in(None, None), None);
    assert_eq!(find_browser_in(Some(dir.path()), None), None);
    let pathdir = dir.path().join("path");
    fs::create_dir_all(&pathdir).unwrap();
    assert_eq!(
        find_browser_in(Some(dir.path()), Some(pathdir.as_os_str())),
        None
    );
    let command = pathdir.join("chromium");
    fs::write(&command, "").unwrap();
    assert_eq!(
        find_browser_in(Some(dir.path()), Some(pathdir.as_os_str())).as_deref(),
        command.to_str()
    );
    let browser = dir.path().join("Library/Caches/ms-playwright/chromium_headless_shell-3/chrome-headless-shell-mac-arm64/chrome-headless-shell");
    fs::create_dir_all(browser.parent().unwrap()).unwrap();
    fs::write(&browser, "").unwrap();
    assert_eq!(
        find_browser_in(Some(dir.path()), Some(pathdir.as_os_str())).as_deref(),
        browser.to_str()
    );
}

#[test]
fn browser_discovery_knows_each_cached_shell_layout() {
    for layout in [
        "chrome-headless-shell-mac-arm64",
        "chrome-headless-shell-mac-x64",
        "chrome-headless-shell-linux64",
        "chrome-headless-shell-linux-arm64",
    ] {
        let home = tempfile::tempdir().unwrap();
        let browser = home
            .path()
            .join(".cache/ms-playwright/chromium_headless_shell-3")
            .join(layout)
            .join("chrome-headless-shell");
        std::fs::create_dir_all(browser.parent().unwrap()).unwrap();
        std::fs::write(&browser, "").unwrap();
        assert_eq!(
            find_browser_in(Some(home.path()), None).as_deref(),
            browser.to_str(),
            "{layout}"
        );
    }
}

#[tokio::test]
async fn pdf_without_text_explains_visual_page_option() {
    let url = fixture(200, "application/pdf", pdf_with_stream(""), "");
    let result = web(&url).fetch(fetch(&named(&url))).await.unwrap();
    let note = description(&result)["note"].to_string();
    assert!(note.contains("No extractable text"), "{note}");
}

#[tokio::test]
async fn streaming_response_size_limit_is_enforced_without_content_length() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        let _ = stream.read(&mut request);
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n");
        let _ = stream.write_all(&vec![b'x'; MAX_BYTES + 1]);
    });
    let url = format!("http://{addr}/");
    assert!(
        web(&url)
            .fetch(fetch(&named(&url)))
            .await
            .unwrap_err()
            .contains("size limit")
    );
}

#[tokio::test]
async fn fetch_renders_javascript_in_browser() {
    if std::env::var_os("SCUTTLE_MCP_BROWSER_UNIT_CHILD").is_some() {
        let tools = web("http://127.0.0.1:1");
        let result = tools
            .fetch(FetchArgs {
                render_js: Some(true),
                ..fetch("https://example.com")
            })
            .await
            .unwrap();
        let json = description(&result);
        assert_eq!(json["kind"], "rendered_html");
        let content = page_text(&result);
        assert!(content.contains("browser test"));
        // Resolved against the URL the browser ended up at.
        assert!(
            content
                .lines()
                .any(|line| line == "[1]: https://example.com/login"),
            "{content}"
        );
        assert_eq!(json["status"], 200);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let browser = page_browser(
        dir.path(),
        "printf '<html><body>browser test <a href=\"/login\">in</a></body></html>'",
    );
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("tests::fetch_renders_javascript_in_browser")
        .env("SCUTTLE_MCP_BROWSER_UNIT_CHILD", "1")
        .env("SCUTTLE_MCP_BROWSER", browser)
        .output()
        .unwrap();
    assert_ran_one(&child.stdout);
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
}

#[test]
fn server_main_rejects_eof_before_initialization() {
    if std::env::var_os("SCUTTLE_MCP_MAIN_UNIT_CHILD").is_some() {
        assert!(super::main().is_err());
        return;
    }
    let temporary = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    environment::isolate(&mut command, temporary.path(), &[]);
    let child = command
        .arg("--exact")
        .arg("tests::server_main_rejects_eof_before_initialization")
        .env("SCUTTLE_MCP_MAIN_UNIT_CHILD", "1")
        .env("SCUTTLE_MCP_SEARCH_URL", "http://127.0.0.1:18888/search")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_ran_one(&child.stdout);
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
}

#[test]
fn server_main_handles_initialized_connection_and_eof() {
    if std::env::var_os("SCUTTLE_MCP_INITIALIZED_UNIT_CHILD").is_some() {
        assert!(super::main().is_ok());
        return;
    }
    let temporary = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    environment::isolate(&mut command, temporary.path(), &[]);
    let mut child = command
        .arg("--exact")
        .arg("tests::server_main_handles_initialized_connection_and_eof")
        .env("SCUTTLE_MCP_INITIALIZED_UNIT_CHILD", "1")
        .env("SCUTTLE_MCP_SEARCH_URL", "http://127.0.0.1:18888/search")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{},\"clientInfo\":{\"name\":\"test\",\"version\":\"1\"}}}\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n").unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert_ran_one(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn zero_sized_pdf_page_is_handled() {
    let source = String::from_utf8(pdf()).unwrap();
    let malformed = source.replace("/MediaBox [0 0 612 792]", "/MediaBox [0 0 000 000]");
    let result = render_pdf_page(malformed.into_bytes(), 1).unwrap();
    assert!(result.starts_with(b"\x89PNG\r\n\x1a\n"));
}

#[test]
fn pdf_scale_rejects_invalid_dimensions_and_fits_the_page() {
    assert_eq!(pdf_page_scale(800.0, 400.0).unwrap(), 2.0);
    assert_eq!(pdf_page_scale(400.0, 800.0).unwrap(), 2.0);
    for (width, height) in [
        (0.0, 5.0),
        (5.0, 0.0),
        (-1.0, 5.0),
        (5.0, -1.0),
        (f32::NAN, 5.0),
        (5.0, f32::NAN),
        (f32::INFINITY, 5.0),
        (5.0, f32::INFINITY),
    ] {
        assert!(pdf_page_scale(width, height).is_err());
    }
}

#[test]
fn only_globally_routable_addresses_are_public() {
    for ip in [
        "0.0.0.0",
        "10.1.2.3",
        "100.64.0.1",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.1",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.1.1",
        "198.18.0.1",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::127.0.0.1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "64:ff9b::7f00:1",
        "100::1",
        "2001::1",
        "2001:db8::1",
        "2002:7f00:1::",
        "3fff::1",
        "fc00::1",
        "fd00::1",
        "fe80::1",
        "ff02::1",
    ] {
        assert!(!is_public(ip.parse().unwrap()), "{ip} must be blocked");
    }
    for ip in [
        "1.1.1.1",
        "8.8.8.8",
        "100.128.0.1",
        "172.32.0.1",
        "198.20.0.1",
        "223.255.255.254",
        "::ffff:8.8.8.8",
        "2606:4700:4700::1111",
        "2001:4860:4860::8888",
    ] {
        assert!(is_public(ip.parse().unwrap()), "{ip} must be allowed");
    }
}

#[tokio::test]
async fn guarded_requests_reject_private_literals_and_names() {
    let tools = guarded("http://127.0.0.1:1");
    for url in [
        "http://127.0.0.1:1/",
        "http://0x7f.1:1/",
        "http://[::1]:1/",
        "http://[::ffff:127.0.0.1]:1/",
        "http://169.254.169.254/latest/meta-data/",
        "http://localhost:1/",
    ] {
        let error = tools.fetch(fetch(url)).await.unwrap_err();
        assert!(error.contains("private"), "{url}: {error}");
        let error = tools.pdf_page_image(page(url, 1)).await.unwrap_err();
        assert!(error.contains("private"), "{url}: {error}");
    }
}

#[tokio::test]
async fn redirects_to_this_machine_are_rejected_whatever_the_switch() {
    for local_render in [false, true] {
        for host in ["127.0.0.1", "localhost"] {
            let (target, hits) = recording_site(|_| (200, String::new(), "secret".into()));
            let location = format!("Location: http://{host}:{target}/\r\n");
            let entry = Url::parse(&fixture(302, "text/plain", Vec::new(), &location)).unwrap();
            let port = entry.port().unwrap();
            // The override stands in for a public host; the redirect target stays local.
            let tools = WebTools {
                client: fetch_client_builder(open_guard())
                    .resolve("public.test", ([127, 0, 0, 1], port).into())
                    .build()
                    .unwrap(),
                local_render,
                ..guarded("http://127.0.0.1:1")
            };
            let error = tools
                .fetch(fetch(&format!("http://public.test:{port}/")))
                .await
                .unwrap_err();
            assert!(error.contains("private"), "{host}: {error}");
            assert!(hits.lock().unwrap().is_empty(), "{host}");
        }
    }
}

/// A loopback server that answers each path with what `reply` gives for it, as a
/// status, extra header lines and an HTML body. It records every path asked for,
/// and an empty one for a connection that sends no request.
fn recording_site(
    reply: impl Fn(&str) -> (u16, String, String) + Send + 'static,
) -> (u16, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = [0; 8192];
            let read = stream.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..read]);
            let path = request.split_whitespace().nth(1).unwrap_or("").to_owned();
            log.lock().unwrap().push(path.clone());
            let (status, headers, body) = reply(&path);
            let _ = write!(
                stream,
                "HTTP/1.1 {status} Test\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
                body.len()
            );
        }
    });
    (port, seen)
}

/// A page that tries to load `target` as an image, a frame and a WebSocket, then
/// shows that its script ran.
fn page_loading(target: &str) -> String {
    format!(
        "<body><p id=state>waiting</p><script>\
         new Image().src='http://{target}/image';\
         let f=document.createElement('iframe');f.src='http://{target}/frame';document.body.append(f);\
         try{{new WebSocket('ws://{target}/socket')}}catch(e){{}}\
         document.getElementById('state').textContent='script '+'ran';\
         </script></body>"
    )
}

fn site_with_page_and_redirect(target: String) -> (u16, Arc<std::sync::Mutex<Vec<String>>>) {
    recording_site(move |path| match path {
        "/page" => (200, String::new(), page_loading(&target)),
        "/redirect" => (
            302,
            format!("Location: http://{target}/redirected\r\n"),
            String::new(),
        ),
        _ => (200, String::new(), "<p>canary-secret</p>".into()),
    })
}

/// The port in every made-up public URL.
const PUBLIC_PORT: u16 = 8000;

/// Stands in for the public internet: every name has one public address, and that
/// port there is a server on this machine. Other ports are this machine's own.
struct FakeInternet {
    public_side: u16,
}

impl network::Network for FakeInternet {
    fn lookup(&self, host: &str) -> std::io::Result<Vec<IpAddr>> {
        // As with the system resolver, an address resolves to itself.
        Ok(vec![
            host.parse().unwrap_or_else(|_| "1.1.1.1".parse().unwrap()),
        ])
    }

    fn interfaces(&self) -> Option<Vec<Interface>> {
        Some(Vec::new())
    }

    fn dial(&self, address: SocketAddr) -> network::Dial {
        let port = if address.port() == PUBLIC_PORT {
            self.public_side
        } else {
            address.port()
        };
        Box::pin(tokio::net::TcpStream::connect(("127.0.0.1", port)))
    }
}

async fn render(tools: &WebTools, url: String) -> String {
    let args = FetchArgs {
        render_js: Some(true),
        ..fetch(&url)
    };
    page_text(&tools.fetch(args).await.unwrap())
}

async fn render_error(tools: &WebTools, url: String) -> String {
    let args = FetchArgs {
        render_js: Some(true),
        ..fetch(&url)
    };
    let found = tools.fetch(args).await.map(|blocks| page_text(&blocks));
    found.unwrap_err()
}

/// What a page's site tries to load from the other side: by redirect, then as an
/// image, a frame and a WebSocket.
const CROSSINGS: [&str; 4] = ["/redirected", "/image", "/frame", "/socket"];

/// Each request the browser sent, as its first line, with the first line of the reply.
type Relayed = Arc<std::sync::Mutex<Vec<(String, String)>>>;

/// A relay to put between the browser and `proxy`, which records what passes.
async fn relay_to(proxy: SocketAddr) -> (SocketAddr, Relayed) {
    use tokio::io::AsyncWriteExt as _;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Relayed::default();
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut browser, _) = listener.accept().await.unwrap();
            let log = log.clone();
            tokio::spawn(async move {
                let request = read_head(&mut browser).await?;
                let mut upstream = tokio::net::TcpStream::connect(proxy).await.ok()?;
                upstream.write_all(&request).await.ok()?;
                let reply = read_head(&mut upstream).await?;
                // Recorded before the browser can see the reply.
                log.lock()
                    .unwrap()
                    .push((first_line(&request), first_line(&reply)));
                browser.write_all(&reply).await.ok()?;
                tokio::io::copy_bidirectional(&mut browser, &mut upstream)
                    .await
                    .ok()
            });
        }
    });
    (address, seen)
}

/// Reads up to the end of a header block, and whatever arrived with it.
async fn read_head(stream: &mut tokio::net::TcpStream) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;
    let mut head = Vec::new();
    while !head.windows(4).any(|at| at == b"\r\n\r\n") {
        if stream.read_buf(&mut head).await.ok()? == 0 {
            return None;
        }
    }
    Some(head)
}

fn first_line(head: &[u8]) -> String {
    let text = String::from_utf8_lossy(head);
    text.lines().next().unwrap_or_default().to_owned()
}

/// How the browser is run against the two sides.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Run {
    /// A tool call, as the server makes it.
    Tool,
    /// The control, from a local page: a public-reach proxy as a tool call starts it
    /// lets both sides through, as `localhost` has a public address here.
    Permitted,
    /// A public-reach proxy as a tool call starts it, with a relay in front of it.
    Relayed,
}

/// What each side was asked for, and what passed through the relay.
struct Crossing {
    asked: Vec<String>,
    crossed: Vec<String>,
    relayed: Vec<(String, String)>,
    /// The port that the page and the redirect point at.
    other: u16,
}

/// Renders a page that tries to reach the other side, and a redirect to it.
///
/// A run other than a tool call shows whether the browser sends these requests at
/// all, without which their absence would show nothing.
async fn cross_sides(local_to_public: bool, run: Run) -> Crossing {
    let (other, other_seen) = recording_site(|_| (200, String::new(), String::new()));
    let target = if local_to_public {
        format!("public.test:{PUBLIC_PORT}")
    } else {
        format!("127.0.0.1:{other}")
    };
    let (site, site_seen) = site_with_page_and_redirect(target);
    let network = Arc::new(FakeInternet {
        // Whichever of the two stands for the public side.
        public_side: if local_to_public { other } else { site },
    });
    let base = if local_to_public {
        format!("http://localhost:{site}")
    } else {
        format!("http://public.test:{PUBLIC_PORT}")
    };
    let pages = [format!("{base}/page"), format!("{base}/redirect")];
    let mut relayed = Relayed::default();
    if run == Run::Tool {
        let tools = WebTools {
            local_render: true,
            guard: guard_with(network, ""),
            ..web("http://127.0.0.1:1")
        };
        let [page, redirect] = pages;
        let page = render(&tools, page).await;
        assert!(page.contains("script ran"), "{base}: {page}");
        // The requested page itself is refused now, which is an error, not its text.
        assert_eq!(render_error(&tools, redirect).await, PRIVATE_ADDRESS);
    } else {
        // No tool call permits both sides or takes a relay, so the browser is run here.
        let browser = env::var("SCUTTLE_MCP_BROWSER")
            .ok()
            .or_else(find_browser)
            .expect("these tests need headless Chromium");
        let guard = guard_with(network, "");
        let proxy = proxy::start(proxy::Reach::Public, guard).await.unwrap();
        let mut address = proxy.address;
        if run == Run::Relayed {
            (address, relayed) = relay_to(address).await;
        }
        let args = proxy::browser_args(address);
        for url in &pages {
            let mut arguments = BROWSER_FLAGS.to_vec();
            arguments.extend(args.iter().map(String::as_str));
            let server = built_server();
            worker::run_devtools(&server, &browser, &arguments, url, BROWSER_TIME, ())
                .await
                .unwrap();
        }
    }
    thread::sleep(Duration::from_millis(500));
    let asked = site_seen.lock().unwrap().clone();
    let crossed = other_seen.lock().unwrap().clone();
    let relayed = relayed.lock().unwrap().clone();
    Crossing {
        asked,
        crossed,
        relayed,
        other,
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs headless Chromium"]
async fn a_real_browser_keeps_local_and_public_pages_apart() {
    // A proxy with public reach cannot be made to let an address of this machine
    // through, so in that direction a relay shows what the browser sends.
    for (direction, local_to_public, runs) in [
        ("local to public", true, [Run::Permitted, Run::Tool]),
        ("public to local", false, [Run::Relayed, Run::Tool]),
    ] {
        for run in runs {
            let found = cross_sides(local_to_public, run).await;
            let (asked, crossed) = (&found.asked, &found.crossed);
            for path in ["/page", "/redirect"] {
                assert!(
                    asked.iter().any(|seen| seen == path),
                    "{direction}, {run:?}: no {path} in {asked:?}"
                );
            }
            if run == Run::Permitted {
                let missing: Vec<_> = CROSSINGS
                    .iter()
                    .filter(|path| !crossed.iter().any(|seen| seen == *path))
                    .collect();
                assert!(
                    missing.is_empty(),
                    "control, {direction}: the browser never sent {missing:?}: {crossed:?}"
                );
            } else {
                assert!(crossed.is_empty(), "{direction} crossed: {crossed:?}");
            }
            if run == Run::Relayed {
                assert_refused_at_this_machine(&found.relayed, found.other);
            }
        }
    }
}

/// The browser asked the proxy for every crossing at this machine's address, and each
/// such request was refused.
fn assert_refused_at_this_machine(relayed: &[(String, String)], port: u16) {
    let at = format!("127.0.0.1:{port}");
    let plain =
        ["redirected", "image", "frame"].map(|path| format!("GET http://{at}/{path} HTTP/1.1"));
    // A WebSocket goes through a proxy as a tunnel.
    let tunnel = format!("CONNECT {at} HTTP/1.1");
    for expected in plain.iter().chain([&tunnel]) {
        assert!(
            relayed.iter().any(|(request, _)| request == expected),
            "the browser never sent {expected:?}: {relayed:?}"
        );
    }
    for (request, reply) in relayed.iter().filter(|(request, _)| request.contains(&at)) {
        assert!(reply.starts_with("HTTP/1.1 403 "), "{request}: {reply}");
    }
}

#[tokio::test]
async fn guarded_tools_still_reach_configured_search_endpoint() {
    let url = fixture(200, "application/json", b"{\"results\":[]}".to_vec(), "");
    assert_eq!(guarded(&url).search(search("x", None)).await.unwrap(), "[]");
}

#[test]
fn guarded_requests_ignore_environment_proxies() {
    if env::var_os("SCUTTLE_MCP_PROXY_UNIT_CHILD").is_some() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let result = runtime
            .block_on(guarded("http://127.0.0.1:1").fetch(fetch("http://unresolvable.invalid/")));
        assert!(result.is_err(), "request went through the proxy");
        return;
    }
    let proxy = fixture(200, "text/plain", b"from proxy".to_vec(), "");
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("tests::guarded_requests_ignore_environment_proxies")
        .env("SCUTTLE_MCP_PROXY_UNIT_CHILD", "1")
        .env("http_proxy", &proxy)
        .env("HTTP_PROXY", &proxy)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .unwrap();
    assert_ran_one(&child.stdout);
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stdout)
    );
}

const LOCAL_PAGES: [&str; 3] = [
    "http://127.0.0.1:3000/",
    "http://localhost:3000/",
    "http://[::1]:3000/",
];

#[test]
fn local_pages_are_accepted_only_for_switched_on_renders() {
    for local_render in [false, true] {
        let tools = WebTools {
            local_render,
            ..guarded("http://127.0.0.1:1")
        };
        for url in LOCAL_PAGES {
            let render = tools.target_url(url, true).map(|(_, reach)| reach);
            let expected = if local_render {
                Ok(proxy::Reach::Loopback)
            } else {
                Err(network::PRIVATE_ADDRESS.to_owned())
            };
            assert_eq!(render, expected, "{url} {local_render}");
        }
        // A name is judged when it is resolved; a literal is refused here.
        for url in ["http://127.0.0.1:3000/", "http://[::1]:3000/"] {
            assert!(tools.target_url(url, false).is_err(), "{url}");
        }
        for url in [
            "http://192.168.1.1/",
            "http://169.254.169.254/",
            "http://127.0.0.2/",
        ] {
            for render_js in [false, true] {
                assert!(tools.target_url(url, render_js).is_err(), "{url}");
            }
        }
    }
}

#[tokio::test]
async fn search_drops_undecodable_redirect_links_before_applying_limit() {
    let payload = serde_json::json!({"results": [
        {"url": "http:///go/v1/token"},
        {"url": "HTTPS:///go/v1/token"},
        {"url": "http://go/v1/token"},
        {"url": "http://go/docs"},
        {"url": "https://example.com/go/v1/page"},
    ]})
    .to_string();
    let url = fixture(200, "application/json", payload.into_bytes(), "");
    let out: serde_json::Value =
        serde_json::from_str(&web(&url).search(search("q", Some(2))).await.unwrap()).unwrap();
    let urls: Vec<_> = out
        .as_array()
        .unwrap()
        .iter()
        .map(|source| source["url"].as_str().unwrap())
        .collect();
    assert_eq!(urls, ["http://go/docs", "https://example.com/go/v1/page"]);
}

fn interfaces(entries: &[(&str, &str)]) -> Vec<Interface> {
    entries
        .iter()
        .map(|(ip, mask)| (ip.parse().unwrap(), mask.parse().unwrap()))
        .collect()
}

#[test]
fn own_and_on_link_global_addresses_are_not_targets() {
    let local = interfaces(&[
        ("2606:4700:1:2::10", "ffff:ffff:ffff:ffff::"),
        ("93.184.10.5", "255.255.255.0"),
        // An implausibly wide mask must only block the address itself.
        ("151.101.1.1", "0.0.0.0"),
    ]);
    for ip in [
        "2606:4700:1:2::10",
        "2606:4700:1:2:abcd::1",
        "93.184.10.5",
        "93.184.10.200",
        "::ffff:93.184.10.200",
        "151.101.1.1",
        "127.0.0.1",
    ] {
        assert!(!is_reachable_target(ip.parse().unwrap(), &local), "{ip}");
    }
    for ip in ["2606:4700:1:3::1", "93.184.11.1", "151.101.1.2", "8.8.8.8"] {
        assert!(is_reachable_target(ip.parse().unwrap(), &local), "{ip}");
    }
}

#[test]
fn dns_answers_with_any_blocked_record_are_rejected_whole() {
    let local = interfaces(&[("93.184.10.5", "255.255.255.0")]);
    let answer = |ips: &[&str]| -> Vec<SocketAddr> {
        ips.iter()
            .map(|ip| SocketAddr::new(ip.parse().unwrap(), 80))
            .collect()
    };
    for mixed in [
        ["8.8.8.8", "192.168.1.5"],
        ["::1", "2606:4700:4700::1111"],
        ["8.8.8.8", "93.184.10.9"],
    ] {
        assert!(vet_answer(answer(&mixed), &local).is_empty(), "{mixed:?}");
    }
    let public = answer(&["8.8.8.8", "1.1.1.1"]);
    assert_eq!(vet_answer(public.clone(), &local), public);
}

#[test]
fn literals_for_this_machines_interfaces_are_blocked() {
    let found = if_addrs::get_if_addrs().unwrap();
    assert!(!found.is_empty());
    for interface in found {
        let ip = interface.ip();
        let host = match ip {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        };
        let url = Url::parse(&format!("http://{host}/")).unwrap();
        assert!(
            is_refused_literal(&url, &open_guard()),
            "an interface address was allowed"
        );
    }
}

/// A page that draws a Form XObject which draws itself.
fn recursive_pdf() -> Vec<u8> {
    let form = "/Fm0 Do";
    pdf_from_objects(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /XObject << /Fm0 4 0 R >> >> /Contents 5 0 R >>".into(),
        format!("<< /Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /XObject << /Fm0 4 0 R >> >> /Length {} >>\nstream\n{form}\nendstream", form.len()),
        format!("<< /Length {} >>\nstream\n{form}\nendstream", form.len()),
    ])
}

#[tokio::test]
async fn pdf_that_overflows_the_extractor_is_an_error_not_a_crash() {
    let url = fixture(200, "application/pdf", recursive_pdf(), "");
    let error = web(&url).fetch(fetch(&named(&url))).await.unwrap_err();
    assert!(error.contains("extract PDF"), "{error}");
}

const ROOMY: Limits = Limits {
    time: Duration::from_secs(30),
    memory: 1 << 30,
};
/// The largest window, from the start.
const WHOLE: Span = Span {
    start: 0,
    max_length: MAX_LENGTH,
};

/// An HTML page as the server sends it to a child.
fn page_input(page: &[u8]) -> Vec<u8> {
    worker::html_input("https://example.com/", page.to_vec())
}

async fn job(job: Job, input: Vec<u8>, limits: Limits) -> Result<Vec<u8>, Failure> {
    worker::run(&built_server(), job, input, limits).await
}

#[tokio::test]
async fn jobs_return_results_and_report_why_they_fail() {
    let text = job(Job::Html(WHOLE), page_input(b"<p>hello</p>"), ROOMY)
        .await
        .unwrap();
    assert!(String::from_utf8(text).unwrap().contains("hello"));
    let image = job(Job::PdfPage(1), pdf(), ROOMY).await.unwrap();
    assert!(image.starts_with(b"\x89PNG"));
    assert_eq!(
        job(Job::PdfPage(2), pdf(), ROOMY).await,
        Err(Failure::Rejected("PDF page number is out of range".into()))
    );
}

#[tokio::test]
async fn job_stops_at_its_time_limit() {
    // Parsing time grows with the square of this nesting depth.
    let limits = Limits {
        time: Duration::from_millis(300),
        ..ROOMY
    };
    let started = std::time::Instant::now();
    let result = job(
        Job::Html(WHOLE),
        page_input("<div>".repeat(100_000).as_bytes()),
        limits,
    )
    .await;
    assert_eq!(result, Err(Failure::TimedOut));
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test]
async fn job_stops_at_its_memory_limit() {
    let limits = Limits {
        memory: 8 << 20,
        ..ROOMY
    };
    let html = page_input("<p>x</p>".repeat(100_000).as_bytes());
    assert_eq!(
        job(Job::Html(WHOLE), html, limits).await,
        Err(Failure::OutOfMemory)
    );
}

#[tokio::test]
async fn crashing_job_is_reported_without_ending_the_caller() {
    assert_eq!(
        job(Job::PdfText(WHOLE), recursive_pdf(), ROOMY).await,
        Err(Failure::Crashed)
    );
}

fn fake_browser(directory: &Path, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = directory.join("browser");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_owned()
}

/// A browser that renders whatever the shell script `body` prints.
fn page_browser(directory: &Path, body: &str) -> String {
    let path = fake_browser(directory, "");
    std::fs::write(&path, include_str!("../tests/support/page_browser.pl")).unwrap();
    std::fs::write(format!("{path}.sh"), body).unwrap();
    path
}

/// Renders with `server` as the supervisor, within `seconds`.
async fn browse_with(server: &Path, browser: &str, seconds: u64) -> Result<cdp::Outcome, String> {
    let time = Duration::from_secs(seconds);
    worker::run_devtools(server, browser, &[], "https://example.org/", time, ()).await
}

async fn browse(browser: &str, seconds: u64) -> Result<cdp::Outcome, String> {
    browse_with(&built_server(), browser, seconds).await
}

#[tokio::test]
async fn browser_supervisor_reports_failures() {
    let dir = tempfile::tempdir().unwrap();
    let browser = fake_browser(dir.path(), "exit 2");
    assert_eq!(browse(&browser, 10).await, Ok(cdp::Outcome::Broken));
    assert_eq!(
        browse("/not/a/browser", 10).await.unwrap_err(),
        "Could not start the browser"
    );
}

#[tokio::test]
async fn browser_timeout_message_does_not_reveal_its_path() {
    let dir = tempfile::tempdir().unwrap();
    let browser = fake_browser(dir.path(), "exec /bin/sleep 30");
    let started = std::time::Instant::now();
    assert_eq!(
        browse(&browser, 1).await.unwrap_err(),
        "The browser took too long"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn endless_supervisor_output_is_cut_off_early() {
    let dir = tempfile::tempdir().unwrap();
    // Stands in for a supervisor that writes without end.
    let endless = PathBuf::from(fake_browser(dir.path(), "exec /usr/bin/yes"));
    let started = std::time::Instant::now();
    let error = browse_with(&endless, "unused", 20).await.unwrap_err();
    assert!(error.contains("size limit"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(15));
}

#[tokio::test]
async fn failed_allocations_are_not_counted() {
    use std::alloc::{GlobalAlloc, Layout};
    const HUGE: usize = 1 << 60;
    let allocator = worker::CappedAllocator;
    let before = worker::allocated_bytes();
    // SAFETY: the layouts are valid and non-zero, and the one block is freed with its own.
    unsafe {
        let huge = Layout::from_size_align(HUGE, 8).unwrap();
        assert!(allocator.alloc(huge).is_null());
        assert!(allocator.alloc_zeroed(huge).is_null());
        let small = Layout::from_size_align(64, 8).unwrap();
        let block = allocator.alloc(small);
        assert!(allocator.realloc(block, small, HUGE).is_null());
        allocator.dealloc(block, small);
    }
    // Other tests allocate concurrently, but nowhere near this much.
    assert!(worker::allocated_bytes().abs_diff(before) < 1 << 40);
}

#[tokio::test]
async fn abandoned_render_keeps_its_slot_until_the_browser_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let browser = fake_browser(dir.path(), "exec /bin/sleep 20");
    let slots = Arc::new(Semaphore::new(1));
    let slot = slots.clone().acquire_owned().await.unwrap();
    let server = built_server();
    let time = Duration::from_secs(20);
    let url = "https://example.org/";
    let render = worker::run_devtools(&server, &browser, &[], url, time, slot);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), render)
            .await
            .is_err()
    );
    // The render was just dropped; its supervisor has not been waited for yet.
    assert_eq!(slots.available_permits(), 0);
    let released = tokio::time::timeout(Duration::from_secs(5), slots.acquire());
    assert!(released.await.is_ok(), "the slot was never released");
}

#[tokio::test]
async fn render_finishes_when_an_escaped_process_holds_its_pipes() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("escaped");
    // The helper starts its own session, so it leaves the browser's process group.
    let browser = fake_browser(
        dir.path(),
        &format!(
            "/usr/bin/perl -MPOSIX -e 'POSIX::setsid(); open F, \">\", $ARGV[0]; print F $$; close F; sleep 20' '{0}' &\nwhile [ ! -s '{0}' ]; do /bin/sleep 0.05; done",
            record.display()
        ),
    );
    let result = browse(&browser, 6).await;
    if let Ok(pid) = std::fs::read_to_string(&record) {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid])
            .status();
    }
    // Ended by the browser's exit, not by the deadline.
    assert_eq!(result, Ok(cdp::Outcome::Broken));
}

/// Runs a child directly, holding its stdin open so only its own deadline can end it.
fn exit_code_with_open_stdin(arguments: &[String], within: Duration) -> Option<i32> {
    let mut child = std::process::Command::new(built_server())
        .arg(worker::ARG)
        .args(arguments)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + within;
    while std::time::Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        thread::sleep(Duration::from_millis(50));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    None
}

#[test]
fn parsing_child_enforces_its_own_deadline() {
    let arguments = [
        "job",
        &std::process::id().to_string(),
        "200",
        "1073741824",
        "html",
        "0",
        "20000",
    ]
    .map(str::to_owned);
    assert_eq!(
        exit_code_with_open_stdin(&arguments, Duration::from_secs(8)),
        Some(124)
    );
}

#[test]
fn browser_supervisor_enforces_its_own_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let browser = fake_browser(dir.path(), "exec /bin/sleep 20");
    let arguments = ["browser".to_owned(), "500".into(), browser];
    assert_eq!(
        exit_code_with_open_stdin(&arguments, Duration::from_secs(8)),
        Some(124)
    );
}

#[tokio::test]
async fn server_times_out_a_supervisor_that_does_not() {
    let dir = tempfile::tempdir().unwrap();
    // Stands in for a supervisor that ignores its deadline.
    let stuck = PathBuf::from(fake_browser(dir.path(), "exec /bin/sleep 12 2>/dev/null"));
    let started = std::time::Instant::now();
    let error = browse_with(&stuck, "unused", 1).await.unwrap_err();
    assert_eq!(error, "The browser took too long");
    assert!(started.elapsed() < Duration::from_secs(6));
}

#[tokio::test]
async fn every_parsing_job_waits_for_a_slot() {
    let tools = WebTools {
        children: Arc::new(Semaphore::new(0)),
        ..web("http://127.0.0.1:1")
    };
    for kind in [Job::Html(WHOLE), Job::PdfText(WHOLE), Job::PdfPage(1)] {
        let job = tools.parse(kind, pdf(), ROOMY);
        let waited = tokio::time::timeout(Duration::from_millis(500), job).await;
        assert!(waited.is_err(), "{kind:?} ran without a slot");
    }
}

#[test]
fn signalled_supervisor_cleans_up_and_exits_normally() {
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    let browser = fake_browser(
        dir.path(),
        &format!("echo > '{}'\nexec /bin/sleep 20", ready.display()),
    );
    let mut supervisor = std::process::Command::new(built_server())
        .arg(worker::ARG)
        .args(["browser", "15000", &browser])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    while !ready.exists() {
        assert!(std::time::Instant::now() < deadline, "no browser");
        thread::sleep(Duration::from_millis(20));
    }
    let sent = std::process::Command::new("kill")
        .args(["-TERM", &supervisor.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    // An exit code, rather than death by signal, shows its own cleanup ran.
    assert_eq!(supervisor.wait().unwrap().code(), Some(1));
}

struct FakeNetwork {
    answer: &'static str,
    interfaces: Option<(&'static str, &'static str)>,
}

impl network::Network for FakeNetwork {
    fn lookup(&self, _: &str) -> std::io::Result<Vec<IpAddr>> {
        Ok(vec![self.answer.parse().unwrap()])
    }

    fn interfaces(&self) -> Option<Vec<Interface>> {
        self.interfaces
            .map(|(ip, mask)| vec![(ip.parse().unwrap(), mask.parse().unwrap())])
    }
}

fn guarded_on(network: FakeNetwork) -> WebTools {
    let network: Arc<dyn network::Network> = Arc::new(network);
    let guard = guard_with(network, "");
    WebTools {
        client: fetch_client_builder(guard.clone())
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap(),
        guard,
        ..guarded("http://127.0.0.1:1")
    }
}

#[tokio::test]
async fn names_and_literals_on_this_global_network_are_blocked() {
    let tools = guarded_on(FakeNetwork {
        answer: "93.184.10.9",
        interfaces: Some(("93.184.10.5", "255.255.255.0")),
    });
    for url in ["http://printer.test/", "http://93.184.10.9/"] {
        let error = tools.fetch(fetch(url)).await.unwrap_err();
        assert!(error.contains("private"), "{url}: {error}");
    }
}

#[tokio::test]
async fn everything_is_blocked_when_interfaces_cannot_be_read() {
    let tools = guarded_on(FakeNetwork {
        answer: "8.8.8.8",
        interfaces: None,
    });
    for url in ["http://name.test/", "http://8.8.8.8/"] {
        let error = tools.fetch(fetch(url)).await.unwrap_err();
        assert!(error.contains("private"), "{url}: {error}");
    }
}

#[tokio::test]
async fn guarded_redirects_stop_after_five() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let hop = count.fetch_add(1, Ordering::SeqCst);
            // Ends eventually, so a missing limit fails the assertion instead of looping.
            let reply = if hop < 20 {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://public.test:{port}/{hop}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            } else {
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            };
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    let tools = WebTools {
        client: fetch_client_builder(open_guard())
            .resolve("public.test", ([127, 0, 0, 1], port).into())
            .build()
            .unwrap(),
        ..guarded("http://127.0.0.1:1")
    };
    let url = format!("http://public.test:{port}/");
    assert!(tools.fetch(fetch(&url)).await.is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 6);
}

#[test]
fn nat64_addresses_follow_the_ipv4_address_inside_them() {
    // 64:ff9b::808:808 is 8.8.8.8; the rest embed private or loopback addresses.
    assert!(is_public("64:ff9b::808:808".parse().unwrap()));
    for ip in [
        "64:ff9b::7f00:1",
        "64:ff9b::a00:1",
        "64:ff9b::a9fe:a9fe",
        "64:ff9b:1::808:808",
    ] {
        assert!(!is_public(ip.parse().unwrap()), "{ip}");
    }
    let local = interfaces(&[("93.184.10.5", "255.255.255.0")]);
    // 5db8:0a09 is 93.184.10.9, a neighbour on the interface's network.
    assert!(!is_reachable_target(
        "64:ff9b::5db8:a09".parse().unwrap(),
        &local
    ));
}

#[tokio::test]
async fn search_links_are_checked_normalized_and_bounded() {
    let long = format!("https://example.com/{}", "a".repeat(5000));
    let payload = serde_json::json!({"results": [
        {"url": "http:///search?x"},
        {"url": "http://go./v1/token"},
        {"url": "http://go//v1/token"},
        {"url": "http://GO/v1/token"},
        {"url": long},
        {"url": "HTTPS://Example.com/a\n b"},
    ]})
    .to_string();
    let url = fixture(200, "application/json", payload.into_bytes(), "");
    let out: serde_json::Value =
        serde_json::from_str(&web(&url).search(search("q", None)).await.unwrap()).unwrap();
    assert_eq!(
        out,
        serde_json::json!([{"url":"https://example.com/a%20b","title":"","snippet":""}])
    );
}

#[tokio::test]
async fn parsing_child_reads_no_more_than_the_download_cap() {
    let mut html = b"<p>start</p><!--".to_vec();
    html.resize(MAX_BYTES, b'x');
    html.extend_from_slice(b"--><p>past the cap</p>");
    let input = worker::html_input("https://example.com/", html);
    let text = job(Job::Html(WHOLE), input, ROOMY).await.unwrap();
    let text = String::from_utf8(text).unwrap();
    assert!(
        text.contains("start") && !text.contains("past the cap"),
        "{text}"
    );
}

#[tokio::test]
async fn declared_oversized_response_is_refused_before_its_body() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = stream.read(&mut [0; 4096]);
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n",
            MAX_BYTES + 1
        );
        let _ = stream.write_all(header.as_bytes());
        // No body follows, so only the declared length can reject it in time.
        thread::sleep(Duration::from_secs(10));
    });
    let tools = web(&url);
    let response = tools.fetch(fetch(&named(&url)));
    let result = tokio::time::timeout(Duration::from_secs(3), response).await;
    assert!(result.unwrap().unwrap_err().contains("size limit"));
}

#[test]
fn links_that_grow_past_the_limit_when_normalized_are_dropped() {
    // Each space becomes three bytes.
    let link = format!("https://example.com/{}x", " ".repeat(2000));
    assert!(link.len() <= MAX_LINK_BYTES);
    assert_eq!(result_url(&link), None);
}

/// Public IPv4 and IPv6 ranges, as a user would list them.
const LISTED: &str = "8.8.8.0/24,2606:4700:4700::/48";

#[test]
fn listed_literals_are_refused_in_every_spelling() {
    let network = || {
        Arc::new(FakeNetwork {
            answer: "1.1.1.1",
            interfaces: Some(("10.0.0.2", "255.255.255.0")),
        })
    };
    for url in [
        "http://8.8.8.8/",
        "https://134744072/",
        "http://0x8.8.8.8./",
        "http://[::ffff:8.8.8.8]/",
        "http://[64:ff9b::808:808]/",
        "http://[2606:4700:4700::1111]/",
    ] {
        let url = Url::parse(url).unwrap();
        // The built-in rules alone allow each one.
        assert!(
            !is_refused_literal(&url, &guard_with(network(), "")),
            "{url}"
        );
        assert!(
            is_refused_literal(&url, &guard_with(network(), LISTED)),
            "{url}"
        );
    }
    // An entry written in the mapped form covers the plain address too.
    let guard = guard_with(network(), "::ffff:8.8.8.8");
    assert!(guard.blocked("8.8.8.8".parse().unwrap()));
    assert!(!guard.blocked("8.8.4.4".parse().unwrap()));
    // An IPv6 range covers the spellings inside it, whatever they translate to.
    for (block, ip) in [
        ("64:ff9b::/96", "64:ff9b::101:101"),
        ("::/0", "::ffff:8.8.8.8"),
    ] {
        assert!(
            guard_with(network(), block).blocked(ip.parse().unwrap()),
            "{ip}"
        );
    }
    // Only the well-known NAT64 prefix is read as carrying an IPv4 address.
    let guard = guard_with(network(), "8.8.8.8");
    assert!(!guard.blocked("2606:4700::808:808".parse().unwrap()));
}

/// A network whose names have several records.
struct Records(&'static [&'static str]);

impl network::Network for Records {
    fn lookup(&self, _: &str) -> std::io::Result<Vec<IpAddr>> {
        Ok(self.0.iter().map(|ip| ip.parse().unwrap()).collect())
    }

    fn interfaces(&self) -> Option<Vec<Interface>> {
        Some(Vec::new())
    }
}

#[tokio::test]
async fn one_listed_record_refuses_the_whole_answer() {
    let answers: [&[&str]; 3] = [
        &["1.1.1.1", "8.8.8.8"],
        &["1.1.1.1", "::ffff:8.8.8.8"],
        &["64:ff9b::808:808", "1.1.1.1"],
    ];
    for answer in answers {
        let resolve = |block| {
            let guard = guard_with(Arc::new(Records(answer)), block);
            let slots = network::Pools::new().direct();
            async move { network::resolve_public(guard, "name.test".into(), 80, &slots).await }
        };
        assert_eq!(resolve("").await.unwrap().len(), 2, "{answer:?}");
        let refused = resolve(LISTED).await;
        assert!(
            matches!(refused, Err(network::Refusal::Private)),
            "{answer:?}: {refused:?}"
        );
    }
}

/// Requires the block message, so that a connection which merely fails cannot pass.
#[tokio::test]
async fn direct_tools_refuse_names_with_listed_addresses() {
    // Built as the server builds them, with only the network replaced.
    let config =
        config::Config::load(|name| (name == "SCUTTLE_MCP_BLOCK").then(|| LISTED.into())).unwrap();
    let network = Arc::new(Records(&["1.1.1.1", "8.8.8.8"]));
    let tools = WebTools::new(config, network, built_server()).unwrap();
    // Port 9, so that if this ever connects, it holds no exchange with a real host.
    let url = "http://name.test:9/";
    let error = tools.fetch(fetch(url)).await.unwrap_err();
    assert_eq!(error, network::PRIVATE_ADDRESS);
    let error = tools.pdf_page_image(page(url, 1)).await.unwrap_err();
    assert_eq!(error, network::PRIVATE_ADDRESS);
}

#[tokio::test]
async fn direct_redirects_to_listed_addresses_are_refused() {
    // Literals are judged by the redirect policy, and the name by the resolver.
    for target in [
        "8.8.8.8",
        "[::ffff:8.8.8.8]",
        "[64:ff9b::808:808]",
        "listed.test",
    ] {
        // Port 9, as above.
        let location = format!("Location: http://{target}:9/\r\n");
        let entry = Url::parse(&fixture(302, "text/plain", Vec::new(), &location)).unwrap();
        let port = entry.port().unwrap();
        let guard = guard_with(Arc::new(Records(&["8.8.8.8"])), LISTED);
        let tools = WebTools {
            // The override stands in for a public host that is not listed.
            client: fetch_client_builder(guard.clone())
                .resolve("public.test", ([127, 0, 0, 1], port).into())
                .timeout(Duration::from_secs(3))
                .build()
                .unwrap(),
            guard,
            ..guarded("http://127.0.0.1:1")
        };
        let url = format!("http://public.test:{port}/");
        let error = tools.fetch(fetch(&url)).await.unwrap_err();
        assert_eq!(error, network::PRIVATE_ADDRESS, "{target}");
    }
}

#[test]
fn a_listed_loopback_address_refuses_a_local_render_before_it_starts() {
    // Whether each list lets each of `LOCAL_PAGES` be rendered.
    for (block, expected) in [
        ("", [true, true, true]),
        ("127.0.0.0/8", [false, false, true]),
        ("::1", [true, false, false]),
    ] {
        let tools = WebTools {
            local_render: true,
            guard: guard_with(network::system(), block),
            ..web("http://127.0.0.1:1")
        };
        for (url, allowed) in LOCAL_PAGES.into_iter().zip(expected) {
            let render = tools.target_url(url, true).map(|(_, reach)| reach);
            let expected = if allowed {
                Ok(proxy::Reach::Loopback)
            } else {
                Err(network::PRIVATE_ADDRESS.to_owned())
            };
            assert_eq!(render, expected, "{block:?} {url}");
        }
    }
}

/// A public page at one address, which loads from another that a user may list.
struct TwoHosts {
    page: u16,
    other: u16,
}

impl network::Network for TwoHosts {
    fn lookup(&self, host: &str) -> std::io::Result<Vec<IpAddr>> {
        let named = if host == "public.test" {
            "1.1.1.1"
        } else {
            "8.8.8.8"
        };
        Ok(vec![
            host.parse().unwrap_or_else(|_| named.parse().unwrap()),
        ])
    }

    fn interfaces(&self) -> Option<Vec<Interface>> {
        Some(Vec::new())
    }

    fn dial(&self, address: SocketAddr) -> network::Dial {
        let port = if address.ip() == IpAddr::from([1, 1, 1, 1]) {
            self.page
        } else {
            self.other
        };
        Box::pin(tokio::net::TcpStream::connect(("127.0.0.1", port)))
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs headless Chromium"]
async fn a_real_browser_loads_nothing_from_a_listed_address() {
    const PAGE: &str = "<body><p id=state>waiting</p><script>\
        new Image().src='http://8.8.8.8:8000/image';\
        new Image().src='http://[::ffff:8.8.8.8]:8000/mapped';\
        let f=document.createElement('iframe');f.src='http://listed.test:8000/frame';document.body.append(f);\
        try{new WebSocket('ws://[64:ff9b::808:808]:8000/socket')}catch(e){}\
        document.getElementById('state').textContent='script '+'ran';\
        </script></body>";
    const PATHS: [&str; 5] = ["/redirected", "/image", "/mapped", "/frame", "/socket"];
    // The control, with nothing listed, shows that the browser sends all of these.
    for (block, listed) in [("", false), (LISTED, true)] {
        let (page, page_seen) = recording_site(|path| match path {
            "/redirect" => (
                302,
                "Location: http://8.8.8.8:8000/redirected\r\n".into(),
                String::new(),
            ),
            _ => (200, String::new(), PAGE.into()),
        });
        let (other, other_seen) = recording_site(|_| (200, String::new(), "arrived".into()));
        let tools = WebTools {
            guard: guard_with(Arc::new(TwoHosts { page, other }), block),
            ..web("http://127.0.0.1:1")
        };
        let base = "http://public.test:8000";
        let text = render(&tools, format!("{base}/page")).await;
        assert!(text.contains("script ran"), "{text}");
        let redirect = format!("{base}/redirect");
        if listed {
            assert_eq!(render_error(&tools, redirect).await, PRIVATE_ADDRESS);
        } else {
            let redirected = render(&tools, redirect).await;
            assert!(redirected.contains("arrived"), "{redirected}");
        }
        thread::sleep(Duration::from_millis(500));
        let asked = page_seen.lock().unwrap().clone();
        assert!(asked.iter().any(|path| path == "/redirect"), "{asked:?}");
        let loaded = other_seen.lock().unwrap().clone();
        if listed {
            assert!(loaded.is_empty(), "{loaded:?}");
        } else {
            for path in PATHS {
                assert!(
                    loaded.iter().any(|seen| seen == path),
                    "control: the browser never sent {path}: {loaded:?}"
                );
            }
        }
    }
}
