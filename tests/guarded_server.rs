//! Drives the real server over stdio, with only the settings a user has, so these
//! tests fail if the blocking or the browser proxy is disconnected anywhere between
//! `main` and a tool.
use std::{
    ffi::{OsStr, OsString},
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

/// Stands in for Chromium: fetches `$CANARY` through the proxy it was given, or
/// directly if it was given none, and prints what it received.
const BROWSER: &str = r#"
: > "${0%/*}/ran"
proxy=
for arg in "$@"; do
  case "$arg" in --proxy-server=*) proxy="${arg#--proxy-server=}" ;; esac
done
printf '<html><body>'
if [ -n "$proxy" ]; then
  curl -s --max-time 5 --noproxy '' --proxy "$proxy" "$CANARY"
else
  printf 'no-proxy '
  curl -s --max-time 5 --noproxy '*' "$CANARY"
fi
printf '</body></html>'
"#;

#[path = "support/environment.rs"]
mod environment;
use environment::isolate;
#[path = "support/shutdown.rs"]
mod shutdown;

const LOCAL_RENDER: (&str, &str) = ("SCUTTLE_MCP_LOCAL_RENDER", "1");
const BLOCK: &str = "SCUTTLE_MCP_BLOCK";
/// Both states of the local rendering switch.
const SWITCH_STATES: [&[(&str, &str)]; 2] = [&[], &[LOCAL_RENDER]];

struct Server {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    id: u64,
    hits: Arc<AtomicUsize>,
    canary: u16,
    dir: tempfile::TempDir,
}

impl Server {
    fn start() -> Self {
        Self::start_with(&[])
    }

    fn start_with(environment: &[(&str, &str)]) -> Self {
        Self::spawn(environment, true)
    }

    /// Uses the installed headless Chromium instead of the fake browser.
    fn with_real_browser(environment: &[(&str, &str)]) -> Self {
        Self::spawn(environment, false)
    }

    fn spawn(environment: &[(&str, &str)], fake_browser: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let canary = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let count = hits.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                count.fetch_add(1, Ordering::SeqCst);
                let _ = stream.read(&mut [0; 4096]);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 13\r\nConnection: close\r\n\r\ncanary-secret");
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let browser = dir.path().join("browser");
        std::fs::write(&browser, include_str!("support/page_browser.pl")).unwrap();
        std::fs::write(dir.path().join("browser.sh"), BROWSER).unwrap();
        std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_scuttle-mcp"));
        // A real browser may be chosen by the caller, as CI does.
        let keep: &[&str] = if fake_browser {
            &[]
        } else {
            &["SCUTTLE_MCP_BROWSER"]
        };
        isolate(&mut command, dir.path(), keep);
        command
            .env("CANARY", format!("http://127.0.0.1:{canary}/"))
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if fake_browser {
            command.env("SCUTTLE_MCP_BROWSER", &browser);
        }
        let mut child = command.envs(environment.iter().copied()).spawn().unwrap();
        let mut server = Server {
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
            id: 0,
            hits,
            canary,
            dir,
        };
        server.request(
            "initialize",
            json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
        );
        server.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        server
    }

    fn send(&mut self, message: Value) {
        writeln!(self.input.as_mut().unwrap(), "{message}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}));
        loop {
            let mut line = String::new();
            assert!(
                self.output.read_line(&mut line).unwrap() > 0,
                "server exited"
            );
            let reply: Value = serde_json::from_str(&line).unwrap();
            if reply["id"] == self.id {
                return reply["result"].clone();
            }
        }
    }

    fn call(&mut self, tool: &str, arguments: Value) -> String {
        let result = self.request("tools/call", json!({"name":tool,"arguments":arguments}));
        let blocks = result["content"].as_array().unwrap();
        blocks
            .iter()
            .map(|block| block["text"].as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Requires the call itself to be refused for its address. A refusal by the browser
    /// proxy would instead come back as the content of a successful render.
    fn assert_refused(&mut self, tool: &str, arguments: Value) {
        let call = json!({"name":tool,"arguments":arguments});
        let result = self.request("tools/call", call.clone());
        let text = result["content"][0]["text"].as_str().unwrap();
        assert_eq!(result["isError"], true, "{call}: {text}");
        assert!(
            text.starts_with("Blocked a local, private or block-listed address."),
            "{call}: {text}"
        );
    }

    fn browser_ran(&self) -> bool {
        self.dir.path().join("ran").exists()
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.input.take();
        shutdown::finish(&mut self.child);
    }
}

#[test]
fn direct_tools_block_this_machine_whatever_the_switch() {
    for settings in SWITCH_STATES {
        let mut server = Server::start_with(settings);
        // The canary listens on IPv4 only, so for `[::1]` only the message counts.
        for host in ["127.0.0.1", "localhost", "[::1]", "127.1", "LOCALHOST"] {
            let url = format!("http://{host}:{}/", server.canary);
            server.assert_refused("web_fetch", json!({"url": url}));
            server.assert_refused("web_fetch", json!({"url": url, "render_js": false}));
            server.assert_refused("pdf_page", json!({"url": url, "page": 1}));
        }
        assert_eq!(server.hits(), 0, "{settings:?}");
        assert!(!server.browser_ran(), "{settings:?}");
    }
}

#[test]
fn local_render_is_refused_before_the_browser_starts_unless_switched_on() {
    let mut server = Server::start();
    for host in [
        "localhost",
        "LOCALHOST",
        "127.0.0.1",
        "127.1",
        "0x7f.1",
        "[::1]",
        "[0:0:0:0:0:0:0:1]",
    ] {
        for scheme in ["http", "https"] {
            let url = format!("{scheme}://{host}:{}/", server.canary);
            server.assert_refused("web_fetch", json!({"url":url,"render_js":true}));
        }
    }
    assert!(!server.browser_ran());
    assert_eq!(server.hits(), 0);
}

#[test]
fn other_local_and_private_addresses_are_refused_whatever_the_switch() {
    for settings in SWITCH_STATES {
        let mut server = Server::start_with(settings);
        for host in [
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "127.0.0.2",
            "0.0.0.0",
            "[::ffff:127.0.0.1]",
            "[fe80::1]",
            "[fd00::1]",
        ] {
            let url = format!("http://{host}/");
            for render_js in [false, true] {
                server.assert_refused("web_fetch", json!({"url":url,"render_js":render_js}));
            }
            server.assert_refused("pdf_page", json!({"url":url,"page":1}));
        }
        assert!(!server.browser_ran(), "{settings:?}");
    }
}

#[test]
fn public_render_cannot_reach_this_machine_whatever_the_switch() {
    // The last two are other names for this machine, which the switch does not cover.
    // The fake browser asks only for the canary, so the pages themselves never load.
    for settings in SWITCH_STATES {
        let mut server = Server::start_with(settings);
        for url in [
            "https://example.com/",
            "http://localhost./",
            "http://app.localhost/",
        ] {
            let text = server.call("web_fetch", json!({"url":url,"render_js":true}));
            assert!(text.contains("Blocked a local"), "{url}: {text}");
            assert!(!text.contains("canary-secret"), "{url}: {text}");
        }
        assert!(server.browser_ran(), "{settings:?}");
        assert_eq!(server.hits(), 0, "{settings:?}");
    }
}

#[test]
fn switched_on_local_render_reaches_this_machine_through_the_proxy() {
    let mut server = Server::start_with(&[LOCAL_RENDER]);
    for host in [
        "localhost",
        "LOCALHOST",
        "127.0.0.1",
        "127.1",
        "[::1]",
        "[0:0:0:0:0:0:0:1]",
    ] {
        let url = format!("http://{host}:{}/", server.canary);
        let text = server.call("web_fetch", json!({"url":url,"render_js":true}));
        assert!(text.contains("canary-secret"), "{host}: {text}");
        assert!(!text.contains("no-proxy"), "{host}: {text}");
    }
}

/// Starts the server with `settings` and expects it to stop at once. Its input stays
/// open, so it cannot stop merely because the client went away.
fn startup_error(settings: &[(&str, &OsStr)]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_scuttle-mcp"));
    isolate(&mut command, dir.path(), &[]);
    let mut child = command
        .envs(settings.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("the server kept running with {settings:?}");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{settings:?}");
    assert!(output.stdout.is_empty(), "stdout is for protocol messages");
    String::from_utf8(output.stderr).unwrap()
}

/// Bytes that are not Unicode.
fn not_unicode() -> OsString {
    OsStr::from_bytes(b"1\xff").to_owned()
}

#[test]
fn invalid_setting_values_stop_startup_and_name_the_setting() {
    for value in ["", "0", "true", "yes", "on", " 1", "1 ", "11"] {
        let error = startup_error(&[("SCUTTLE_MCP_LOCAL_RENDER", OsStr::new(value))]);
        assert!(
            error.starts_with("SCUTTLE_MCP_LOCAL_RENDER "),
            "{value:?}: {error}"
        );
    }
    for (name, value) in [
        ("SCUTTLE_MCP_LOCAL_RENDER", not_unicode()),
        ("SCUTTLE_MCP_SEARCH_URL", not_unicode()),
        ("SCUTTLE_MCP_SEARCH_URL", "file:///search".into()),
    ] {
        let error = startup_error(&[(name, &value)]);
        assert!(error.starts_with(name), "{name} {value:?}: {error}");
    }
}

#[test]
fn a_bad_block_list_stops_startup_and_names_the_setting() {
    for value in [
        "example.com".into(),
        "10.1.2.3/8".into(),
        "8.8.8.8,".into(),
        "fe80::1%en0".into(),
        not_unicode(),
    ] {
        let error = startup_error(&[(BLOCK, &value)]);
        assert!(error.starts_with(BLOCK), "{value:?}: {error}");
    }
}

#[test]
fn block_listed_public_addresses_are_refused_in_any_spelling() {
    let urls = [
        // Port 9, so that if a fetch ever connects, it holds no exchange with a real host.
        "http://8.8.8.8:9/",
        "https://134744072:9/",
        "http://[::ffff:8.8.8.8]:9/",
        "http://[64:ff9b::808:808]:9/",
        "http://[2606:4700:4700::1111]:9/",
    ];
    // The control: unlisted, each render starts. The fake browser asks only for the
    // canary, so nothing leaves this machine.
    for url in urls {
        let mut server = Server::start();
        server.call("web_fetch", json!({"url":url,"render_js":true}));
        assert!(server.browser_ran(), "{url}");
    }
    let mut server = Server::start_with(&[(BLOCK, "8.8.8.0/24, 2606:4700:4700::/48")]);
    for url in urls {
        for render_js in [false, true] {
            server.assert_refused("web_fetch", json!({"url":url,"render_js":render_js}));
        }
        server.assert_refused("pdf_page", json!({"url":url,"page":1}));
    }
    assert!(!server.browser_ran());
}

#[test]
fn the_block_list_beats_the_local_render_switch() {
    let render = |server: &Server, host: &str| json!({"url":format!("http://{host}:{}/", server.canary),"render_js":true});
    // `[::1]` is not in the range, so its render starts. The fake browser then asks for
    // the canary on 127.0.0.1, which only the proxy is left to refuse.
    let mut allowed = Server::start_with(&[LOCAL_RENDER]);
    let arguments = render(&allowed, "[::1]");
    let text = allowed.call("web_fetch", arguments);
    assert!(text.contains("canary-secret"), "{text}");
    assert_eq!(allowed.hits(), 1);

    let mut server = Server::start_with(&[LOCAL_RENDER, (BLOCK, "127.0.0.0/8")]);
    for host in ["127.0.0.1", "localhost", "127.1"] {
        let arguments = render(&server, host);
        server.assert_refused("web_fetch", arguments);
    }
    assert!(!server.browser_ran());
    let arguments = render(&server, "[::1]");
    let text = server.call("web_fetch", arguments);
    assert!(server.browser_ran());
    assert!(text.contains("Blocked a local"), "{text}");
    assert_eq!(server.hits(), 0);
}

#[test]
fn the_search_endpoint_is_exempt_from_the_block_list() {
    let endpoint = format!("{}/search", site());
    let mut server = Server::start_with(&[
        ("SCUTTLE_MCP_SEARCH_URL", &endpoint),
        (BLOCK, "0.0.0.0/0,::/0"),
    ]);
    let text = server.call("web_search", json!({"query":"test"}));
    assert!(text.contains("Example result"), "{text}");
}

#[test]
fn search_ignores_proxy_environment_variables() {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let used = Arc::new(AtomicUsize::new(0));
    let count = used.clone();
    thread::spawn(move || {
        for stream in proxy.incoming() {
            count.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    let search = TcpListener::bind("127.0.0.1:0").unwrap();
    let search_url = format!("http://{}/search", search.local_addr().unwrap());
    thread::spawn(move || {
        for stream in search.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 14\r\nConnection: close\r\n\r\n{\"results\":[]}");
        }
    });
    for name in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        let mut server =
            Server::start_with(&[("SCUTTLE_MCP_SEARCH_URL", &search_url), (name, &proxy_url)]);
        let text = server.call("web_search", json!({"query":"canary"}));
        assert_eq!(text, "[]", "{name}");
    }
    assert_eq!(used.load(Ordering::SeqCst), 0);
}

/// Answers every request with a redirect to `location`, or with empty search results if
/// there is none, and counts what arrives.
fn counting(location: Option<String>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/search", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            count.fetch_add(1, Ordering::SeqCst);
            let _ = stream.read(&mut [0; 4096]);
            let (status, headers, body) = match &location {
                Some(location) => ("302 Found", format!("Location: {location}\r\n"), ""),
                None => ("200 OK", String::new(), r#"{"results":[]}"#),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, hits)
}

#[test]
fn search_does_not_follow_a_redirect_to_another_origin() {
    let (elsewhere, arrived) = counting(None);
    let (redirecting, asked) = counting(Some(elsewhere.clone()));
    let mut server = Server::start_with(&[("SCUTTLE_MCP_SEARCH_URL", &redirecting)]);
    let text = server.call("web_search", json!({"query":"canary"}));
    assert_eq!(arrived.load(Ordering::SeqCst), 0, "{text}");
    assert_eq!(text, "The search service redirected to another origin");
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    // The control: configured as the endpoint, the target is reached and counted.
    let mut server = Server::start_with(&[("SCUTTLE_MCP_SEARCH_URL", &elsewhere)]);
    assert_eq!(server.call("web_search", json!({"query":"canary"})), "[]");
    assert_eq!(arrived.load(Ordering::SeqCst), 1);
}

/// A loopback server standing in for SearXNG (`/search`) and for a web page.
fn site() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = [0; 4096];
            let read = stream.read(&mut request).unwrap_or(0);
            let (mime, body) = if request[..read].starts_with(b"GET /search?") {
                (
                    "application/json",
                    r#"{"results":[{"url":"https://example.org/article","title":"Example result","content":"Search snippet"}]}"#,
                )
            } else {
                (
                    "text/html",
                    r#"<html><body><h1>Static content</h1><div id="d"></div><script>document.getElementById("d").textContent="JavaScript " + "rendered content";</script></body></html>"#,
                )
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    base
}

#[test]
fn the_server_lists_its_tools_and_searches_a_local_endpoint() {
    let endpoint = format!("{}/search", site());
    let mut server = Server::start_with(&[("SCUTTLE_MCP_SEARCH_URL", &endpoint)]);
    let tools = server.request("tools/list", json!({}));
    let mut names: Vec<_> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["pdf_page", "web_fetch", "web_search"]);
    let text = server.call("web_search", json!({"query":"test"}));
    assert!(text.contains("Example result"), "{text}");
}

#[test]
fn web_fetch_advertises_its_window_parameters_and_their_bounds() {
    let mut server = Server::start();
    let tools = server.request("tools/list", json!({}));
    let fetch = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "web_fetch")
        .unwrap();
    let properties = &fetch["inputSchema"]["properties"];
    let start = &properties["start_index"];
    assert_eq!(start["minimum"], 0, "{start}");
    assert_eq!(start["default"], 0, "{start}");
    let length = &properties["max_length"];
    assert_eq!(length["minimum"], 1, "{length}");
    assert_eq!(length["maximum"], 100_000, "{length}");
    assert_eq!(length["default"], 20_000, "{length}");
    assert_eq!(fetch["inputSchema"]["required"], json!(["url"]));
    // A client has to be told how to go on, and what that costs.
    let description = fetch["description"].as_str().unwrap();
    for part in ["next_index", "start_index", "fetches the page again"] {
        assert!(description.contains(part), "{part}: {description}");
    }
}

#[test]
fn a_rendered_page_is_returned_in_windows() {
    let mut server = Server::start_with(&[LOCAL_RENDER]);
    let url = format!("http://localhost:{}/", server.canary);
    let mut windows = String::new();
    let mut start = json!(0);
    for _ in 0..20 {
        let arguments = json!({"url":url,"render_js":true,"start_index":start,"max_length":5});
        let result = server.request(
            "tools/call",
            json!({"name":"web_fetch","arguments":arguments}),
        );
        let content = result["content"].as_array().unwrap();
        assert_eq!(content.len(), 2, "{result}");
        let metadata: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(metadata["kind"], "rendered_html", "{metadata}");
        assert_eq!(metadata["url"], url, "{metadata}");
        assert_eq!(metadata["status"], 200, "{metadata}");
        assert_eq!(metadata["settled"], true, "{metadata}");
        assert_eq!(metadata["start_index"], start, "{metadata}");
        windows.push_str(content[1]["text"].as_str().unwrap());
        start = metadata["next_index"].clone();
        if start.is_null() {
            assert_eq!(windows, "canary-secret\n");
            return;
        }
    }
    panic!("no end: {windows}");
}

#[test]
fn bad_window_parameters_are_tool_errors() {
    // A private address: should a bad value ever get through, nothing leaves this machine.
    let mut server = Server::start();
    for (arguments, expected) in [
        (
            json!({"url":"http://10.0.0.1/","max_length":0}),
            "max_length must be between 1 and 100000",
        ),
        (
            json!({"url":"http://10.0.0.1/","max_length":100_001}),
            "max_length must be between 1 and 100000",
        ),
        (
            json!({"url":"http://10.0.0.1/","start_index":-1}),
            "failed to deserialize parameters",
        ),
    ] {
        let result = server.request(
            "tools/call",
            json!({"name":"web_fetch","arguments":arguments}),
        );
        assert_eq!(result["isError"], true, "{arguments}: {result}");
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with(expected), "{arguments}: {text}");
    }
    assert!(!server.browser_ran());
}

#[test]
fn urls_that_are_not_http_are_refused() {
    let mut server = Server::start();
    for tool in ["web_fetch", "pdf_page"] {
        // `ftp` has a host, so only the scheme check can refuse it.
        for url in ["file:///etc/passwd", "ftp://example.com/file"] {
            let text = server.call(tool, json!({"url":url,"page":1}));
            assert!(
                text.contains("URL must be HTTP or HTTPS"),
                "{tool} {url}: {text}"
            );
        }
    }
}

#[test]
#[ignore = "needs headless Chromium"]
fn a_real_browser_runs_javascript_on_a_local_page() {
    let url = format!("{}/page", site());
    let mut server = Server::with_real_browser(&[LOCAL_RENDER]);
    let text = server.call("web_fetch", json!({"url":url,"render_js":true}));
    assert!(text.contains("JavaScript rendered content"), "{text}");
    assert!(text.contains("rendered_html"), "{text}");
}
