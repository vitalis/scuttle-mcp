//! `render_js` over the DevTools pipe: what each outcome becomes for the caller.
//! First with stand-in browsers, then with the headless shell.

use super::*;
use std::ffi::OsStr;

use super::render::{assert_passed, child_directory, rerun};

const PAGE: &str = "http://localhost:3000/start";

async fn render_call(tools: &WebTools, url: &str) -> Result<Vec<ContentBlock>, String> {
    let call = tools.fetch(FetchArgs {
        render_js: Some(true),
        ..fetch(url)
    });
    tokio::time::timeout(BROWSER_TIME + Duration::from_secs(10), call)
        .await
        .expect("the render did not end")
}

fn local_tools() -> WebTools {
    WebTools {
        local_render: true,
        ..web("http://127.0.0.1:1")
    }
}

#[tokio::test]
async fn a_rendered_result_carries_the_final_url_status_and_block_count() {
    let Some(dir) = child_directory() else {
        let dir = tempfile::tempdir().unwrap();
        let name = "switch::a_rendered_result_carries_the_final_url_status_and_block_count";
        let browser = page_browser(
            dir.path(),
            "printf '%s\\n' \"$@\" > \"$0.arguments\"\ncat \"$0.page\"",
        );
        std::fs::write(format!("{browser}.page"), "<a href=\"next\">n</a>").unwrap();
        let browser = [("SCUTTLE_MCP_BROWSER", OsStr::new(&browser))];
        return assert_passed(&rerun(name, dir.path(), &browser));
    };
    let tools = local_tools();
    let final_url = "http://localhost:3000/b/";
    std::fs::write(dir.join("browser.final"), final_url).unwrap();
    let blocks = render_call(&tools, PAGE).await.unwrap();
    let found = description(&blocks);
    assert_eq!(found["kind"], "rendered_html", "{found}");
    assert_eq!(found["url"], final_url, "{found}");
    assert_eq!(found["status"], 200, "{found}");
    assert_eq!(found["settled"], true, "{found}");
    assert_eq!(found["blocked_requests"], 0, "{found}");
    assert!(found.get("note").is_none(), "{found}");
    let text = page_text(&blocks);
    assert!(text.contains("[1]: http://localhost:3000/b/next"), "{text}");
    assert_isolating_arguments(&std::fs::read_to_string(dir.join("browser.arguments")).unwrap());

    std::fs::write(dir.join("browser.unsettled"), "").unwrap();
    let blocks = render_call(&tools, PAGE).await.unwrap();
    let found = description(&blocks);
    assert_eq!(found["settled"], false, "{found}");
    assert_eq!(found["note"], UNSETTLED, "{found}");
    assert!(page_text(&blocks).contains("localhost:3000/b/next"));
    assert!(found.get("url_shortened").is_none(), "{found}");
    std::fs::remove_file(dir.join("browser.unsettled")).unwrap();

    // A URL of the longest length that is reported whole, and one byte more.
    let origin = "http://localhost:3000/";
    let longest = format!("{origin}{}", "p".repeat(MAX_LINK_BYTES - origin.len()));
    for (reached, reported) in [
        (longest.clone(), longest.clone()),
        (format!("{longest}p"), origin.to_owned()),
        (
            format!("https://user.test:8443/a?{}", "q".repeat(100_000)),
            "https://user.test:8443/".to_owned(),
        ),
        (
            format!("data:text/html,{}", "d".repeat(MAX_LINK_BYTES)),
            "data:".to_owned(),
        ),
    ] {
        std::fs::write(dir.join("browser.final"), &reached).unwrap();
        let blocks = render_call(&tools, PAGE).await.unwrap();
        let found = description(&blocks);
        assert_eq!(found["url"], reported, "{}", reached.len());
        let shortened = (reached != reported).then_some(true);
        assert_eq!(found["url_shortened"].as_bool(), shortened, "{reported}");
    }
}

const UNSETTLED: &str =
    "A limit ended the render before the page settled; this copy may be incomplete or out of date";

fn assert_isolating_arguments(arguments: &str) {
    let arguments: Vec<_> = arguments.lines().collect();
    for expected in [
        "--headless=new",
        "--disable-gpu",
        "--disable-background-networking",
        "--no-first-run",
        "--no-default-browser-check",
        "--block-new-web-contents",
        "--disable-back-forward-cache",
        "--proxy-bypass-list=<-loopback>",
        "--disable-quic",
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
        "--webrtc-ip-handling-policy=disable_non_proxied_udp",
        "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
        "--remote-debugging-pipe",
    ] {
        assert!(arguments.contains(&expected), "{expected}: {arguments:?}");
    }
    assert!(
        arguments[0].starts_with("--user-data-dir="),
        "{arguments:?}"
    );
    assert_eq!(arguments.last(), Some(&"about:blank"));
    for refused in [
        "--no-sandbox",
        "--remote-debugging-port",
        "--remote-debugging-address",
        "HttpsUpgrades",
        "--dump-dom",
        "--virtual-time-budget",
        "localhost:3000",
    ] {
        assert!(
            !arguments.iter().any(|argument| argument.contains(refused)),
            "{refused}: {arguments:?}"
        );
    }
}

#[test]
fn every_outcome_but_a_page_is_a_clear_error() {
    use crate::cdp::{Outcome, Stuck};
    use proxy::Refused;
    let none = proxy::Refusals::default();
    let still = "The page did not stay still long enough to render";
    let cases = [
        (
            Outcome::Refused(Refused::PrivateAddress),
            PRIVATE_ADDRESS.to_owned(),
        ),
        (
            Outcome::Refused(Refused::BadRequest),
            "Could not fetch the page".into(),
        ),
        (
            Outcome::Refused(Refused::CannotFetch),
            "Could not fetch the page".into(),
        ),
        (
            Outcome::Refused(Refused::CannotConnect),
            "Could not fetch the page".into(),
        ),
        (
            Outcome::Refused(Refused::BadResponse),
            "Could not fetch the page".into(),
        ),
        (
            Outcome::Refused(Refused::RequestLimit),
            "The page made too many requests to render".into(),
        ),
        (
            Outcome::Tunnel("unknown.test:443".into()),
            "Could not fetch the page".into(),
        ),
        (
            Outcome::Net(Some("net::ERR_TOO_MANY_REDIRECTS".into())),
            "Could not load the page (net::ERR_TOO_MANY_REDIRECTS)".into(),
        ),
        (Outcome::Net(None), "Could not load the page".into()),
        (
            Outcome::Download,
            "The URL is a download, not a page".into(),
        ),
        (
            Outcome::TooLarge,
            "The rendered page exceeds the size limit".into(),
        ),
        (Outcome::TimedOut, "The browser took too long".into()),
        (
            Outcome::Stuck(Stuck::Navigating),
            format!("{still} (it kept reloading)"),
        ),
        (
            Outcome::Stuck(Stuck::Dialogs),
            format!("{still} (it kept opening dialogs)"),
        ),
        (
            Outcome::Stuck(Stuck::Unresponsive),
            format!("{still} (it stopped responding)"),
        ),
        (Outcome::Broken, "The browser failed".into()),
    ];
    for (outcome, expected) in cases {
        let found = rendered(outcome.clone(), &none).map(|_| ());
        assert_eq!(found, Err(expected), "{outcome:?}");
    }
}

/// Real shell, on the simulated public network: `public.test` is public, `private.test`
/// resolves to a private address, and nothing else leaves this machine.
mod shell {
    use super::*;

    const BASE: &str = "http://public.test:8000";

    fn public_site(
        reply: impl Fn(&str) -> (u16, String, String) + Send + 'static,
    ) -> (WebTools, Arc<std::sync::Mutex<Vec<String>>>) {
        let browser = env::var("SCUTTLE_MCP_BROWSER")
            .ok()
            .or_else(find_browser)
            .expect("these tests need headless Chromium");
        assert!(browser.ends_with("headless-shell") || browser.ends_with("headless_shell"));
        let (page, seen) = recording_site(reply);
        let tools = WebTools {
            guard: guard_with(Arc::new(OneHost { page }), ""),
            ..web("http://127.0.0.1:1")
        };
        (tools, seen)
    }

    struct OneHost {
        page: u16,
    }

    impl network::Network for OneHost {
        fn lookup(&self, host: &str) -> std::io::Result<Vec<IpAddr>> {
            let address = match host {
                "public.test" => "93.184.215.14",
                "private.test" => "10.255.255.1",
                _ => return Err(std::io::ErrorKind::NotFound.into()),
            };
            Ok(vec![address.parse().unwrap()])
        }

        fn interfaces(&self) -> Option<Vec<Interface>> {
            Some(Vec::new())
        }

        fn dial(&self, address: SocketAddr) -> network::Dial {
            let page = self.page;
            Box::pin(async move {
                if address.port() != 8000 {
                    return Err(std::io::ErrorKind::ConnectionRefused.into());
                }
                tokio::net::TcpStream::connect(("127.0.0.1", page)).await
            })
        }
    }

    fn html(body: impl Into<String>) -> (u16, String, String) {
        (200, String::new(), body.into())
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs headless Chromium"]
    async fn a_refused_requested_page_is_an_error() {
        let (tools, _) = public_site(|path| {
            let to = match path {
                "/to-http" => "http://private.test/",
                _ => "https://private.test/",
            };
            (302, format!("Location: {to}\r\n"), String::new())
        });
        for url in [
            "http://private.test/".to_owned(),
            "https://private.test/".to_owned(),
            format!("{BASE}/to-http"),
            format!("{BASE}/to-https"),
        ] {
            let found = render_call(&tools, &url).await.map(|_| ());
            assert_eq!(found, Err(PRIVATE_ADDRESS.into()), "{url}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs headless Chromium"]
    async fn a_late_navigation_is_followed_and_a_refused_one_is_an_error() {
        // Fifteen seconds of page time: past the first snapshot, inside the window.
        let (tools, _) = public_site(|path| {
            let script = |to: &str| {
                html(format!(
                    "<p>first</p><script>setTimeout(()=>location.href='{to}',15000)</script>"
                ))
            };
            let meta = |to: &str| {
                html(format!(
                    "<meta http-equiv=refresh content='15;url={to}'><p>first</p>"
                ))
            };
            match path {
                "/meta" => meta("/second"),
                "/script" => script("/second"),
                "/meta-refused" => meta("https://private.test/"),
                "/script-refused" => script("https://private.test/"),
                _ => html("<p>second document</p>"),
            }
        });
        for from in ["meta", "script"] {
            let blocks = render_call(&tools, &format!("{BASE}/{from}"))
                .await
                .unwrap();
            let found = description(&blocks);
            assert_eq!(found["url"], format!("{BASE}/second"), "{from}: {found}");
            assert!(page_text(&blocks).contains("second document"), "{from}");
            let refused = format!("{BASE}/{from}-refused");
            let found = render_call(&tools, &refused).await.map(|_| ());
            assert_eq!(found, Err(PRIVATE_ADDRESS.into()), "{from}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs headless Chromium"]
    async fn a_good_page_with_blocked_subresources_succeeds() {
        let (tools, _) = public_site(|_| {
            html(
                "<p>good page</p><img src='http://private.test/i'>\
                 <iframe src='http://private.test/f'></iframe>\
                 <iframe src='https://private.test/f'></iframe>\
                 <script>fetch('http://private.test/x').catch(()=>{})</script>",
            )
        });
        let blocks = render_call(&tools, &format!("{BASE}/page")).await.unwrap();
        let found = description(&blocks);
        assert_eq!(found["status"], 200, "{found}");
        assert!(found["blocked_requests"].as_u64() >= Some(3), "{found}");
        assert!(!found.to_string().contains("private.test"), "{found}");
        assert!(page_text(&blocks).contains("good page"));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs headless Chromium"]
    async fn relative_links_resolve_against_the_url_after_a_redirect() {
        let (tools, _) = public_site(|path| match path {
            "/a" => (302, "Location: /b/\r\n".into(), String::new()),
            "/missing" => (404, String::new(), "<p>not here</p>".into()),
            _ => html("<a href=next>link</a>"),
        });
        let blocks = render_call(&tools, &format!("{BASE}/a")).await.unwrap();
        assert_eq!(description(&blocks)["url"], format!("{BASE}/b/"));
        let text = page_text(&blocks);
        assert!(text.contains(&format!("[1]: {BASE}/b/next")), "{text}");
        let blocks = render_call(&tools, &format!("{BASE}/missing"))
            .await
            .unwrap();
        assert_eq!(description(&blocks)["status"], 404);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs headless Chromium"]
    async fn a_page_that_keeps_reloading_is_not_a_settled_success() {
        let (tools, seen) =
            public_site(|_| html("<meta http-equiv=refresh content=1><p>again</p>"));
        match render_call(&tools, &format!("{BASE}/again")).await {
            Ok(blocks) => {
                let found = description(&blocks);
                assert_eq!(found["settled"], false, "{found}");
                assert_eq!(found["note"], UNSETTLED, "{found}");
            }
            Err(error) => assert_eq!(
                error,
                "The page did not stay still long enough to render (it kept reloading)"
            ),
        }
        // Ten documents at most, each with perhaps a request for an icon.
        let asked = seen.lock().unwrap().len();
        assert!(asked <= 30, "{asked}");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs headless Chromium"]
    async fn a_page_busy_for_seconds_after_its_load_still_renders() {
        // The main thread is held for three seconds of real time. A synchronous request
        // does it for a known time: a counted loop would depend on the machine, and a
        // clock does not move while a task runs under virtual time.
        let (tools, _) = public_site(|path| match path {
            "/slow" => {
                thread::sleep(Duration::from_secs(3));
                html("done")
            }
            _ => html(
                "<p id=t>before</p><script>addEventListener('load',()=>setTimeout(()=>{\
                 let r=new XMLHttpRequest();r.open('GET','/slow',false);r.send();\
                 t.textContent='after busy'},0))</script>",
            ),
        });
        let started = std::time::Instant::now();
        let found = render_call(&tools, &format!("{BASE}/busy")).await;
        let took = started.elapsed();
        let blocks = found.unwrap_or_else(|error| panic!("after {took:?}: {error}"));
        let found = description(&blocks);
        let text = page_text(&blocks);
        assert!(
            text.contains("after busy"),
            "after {took:?}: {found} {text}"
        );
        assert_eq!(found["settled"], true, "after {took:?}: {found}");
        assert!(took >= Duration::from_millis(2500), "not busy: {took:?}");
    }

    /// Tells the marker's snapshot from the plain one taken when page time ends: only
    /// the first, ten seconds after the load, has the earlier change without the later.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs headless Chromium"]
    async fn a_page_is_copied_ten_seconds_of_page_time_after_its_load() {
        let (tools, _) = public_site(|path| match path {
            "/moved" => (302, "Location: /page\r\n".into(), String::new()),
            _ => html(
                "<p>start</p><script>for(const s of [5,15])\
                 setTimeout(()=>document.body.append('after'+s+'seconds '),s*1000)</script>",
            ),
        });
        for path in ["page", "moved"] {
            let blocks = render_call(&tools, &format!("{BASE}/{path}"))
                .await
                .unwrap();
            let text = page_text(&blocks);
            assert!(text.contains("after5seconds"), "{path}: {text}");
            assert!(!text.contains("after15seconds"), "{path}: {text}");
            assert_eq!(description(&blocks)["settled"], true, "{path}");
        }
    }

    /// A change at five seconds of page time after the load, and one at fifteen.
    const LATER: &str = "for(const s of [5,15])\
        setTimeout(()=>document.body.append('after'+s+'seconds '),s*1000)";

    /// The shell runs the marker only once a page runs script. Here the first script
    /// is the handler of `load` itself, in an attribute, or there is none.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs headless Chromium"]
    async fn a_page_that_runs_no_script_before_its_load_is_copied_the_same_way() {
        let (tools, _) = public_site(|path| {
            let onload = format!("<body onload=\"{LATER}\"><p>start</p>");
            // What a page's own world does to itself must not move the copy: the
            // marker's world is another one.
            let hostile = format!(
                "<body onload=\"document.body.append('seen:'+typeof globalThis.__scuttleSnapshot+' ');\
                 Object.defineProperty(document,'readyState',{{get:()=>'loading'}});\
                 AbortSignal.timeout=()=>new AbortController().signal;\
                 for(let i=1;i<100;i++)clearTimeout(i);{LATER}\"><p>start</p>"
            );
            match path {
                "/onload" => html(onload),
                "/hostile" => html(hostile),
                // A second document, which loads while page time is running.
                "/followed" => html(
                    "<body onload=\"setTimeout(()=>location.href='/onload',2000)\"><p>first</p>",
                ),
                "/none" => html("<p>start</p><script type='text/plain'>data</script>"),
                "/moved" => (302, "Location: /none\r\n".into(), String::new()),
                _ => html("<p>start</p><script></script>"),
            }
        });
        let copied = async |path: &str| {
            let blocks = render_call(&tools, &format!("{BASE}/{path}"))
                .await
                .unwrap();
            assert_eq!(description(&blocks)["settled"], true, "{path}");
            page_text(&blocks)
        };
        for path in ["onload", "hostile", "followed"] {
            let text = copied(path).await;
            assert!(text.contains("after5seconds"), "{path}: {text}");
            assert!(!text.contains("after15seconds"), "{path}: {text}");
        }
        assert!(copied("hostile").await.contains("seen:undefined"));
        for path in ["none", "empty-script", "moved"] {
            assert!(copied(path).await.contains("start"), "{path}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs headless Chromium"]
    async fn a_hash_router_settles_after_a_fragment_navigation() {
        let (tools, _) = public_site(|path| {
            let go = match path {
                "/click" => {
                    "let a=document.createElement('a');a.href='#/x';document.body.append(a);a.click()"
                }
                _ => "location.replace('#/x')",
            };
            html(format!(
                "<p id=t>first</p><script>addEventListener('hashchange',()=>t.textContent='routed');\
                 addEventListener('load',()=>setTimeout(()=>{{{go}}},100))</script>"
            ))
        });
        for path in ["click", "replace"] {
            let url = format!("{BASE}/{path}");
            let blocks = render_call(&tools, &url).await.unwrap();
            let found = description(&blocks);
            assert!(page_text(&blocks).contains("routed"), "{path}: {found}");
            assert_eq!(found["url"], format!("{url}#/x"), "{path}: {found}");
            assert_eq!(found["settled"], true, "{path}: {found}");
        }
    }
}
