use super::*;
use std::{io::BufReader, sync::mpsc, thread, time::Duration};

use serde_json::{Value, json};

const URL: &str = "http://public.test/";
const TUNNEL: &str = "net::ERR_TUNNEL_CONNECTION_FAILED";
/// Long enough for a thread that is going to finish to have done so.
const PATIENCE: Duration = Duration::from_secs(5);
/// Long enough to show that a thread is waiting.
const BRIEFLY: Duration = Duration::from_millis(200);

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

// ---------------------------------------------------------------------- framing

fn messages(input: &[u8], cap: usize, chunk: usize) -> Vec<Result<Option<Vec<u8>>, ReadError>> {
    let mut reader = BufReader::with_capacity(chunk, input);
    let mut found = Vec::new();
    loop {
        let next = read_message(&mut reader, cap);
        let last = !matches!(next, Ok(Some(_)));
        found.push(next);
        if last {
            return found;
        }
    }
}

#[test]
fn messages_end_at_a_nul_however_the_reads_split_them() {
    for chunk in [1, 2, 3, 7, 64] {
        assert_eq!(
            messages(b"{\"a\":1}\0\0second\0", 64, chunk),
            [
                Ok(Some(b"{\"a\":1}".to_vec())),
                Ok(Some(Vec::new())),
                Ok(Some(b"second".to_vec())),
                Ok(None),
            ],
            "{chunk}"
        );
    }
}

#[test]
fn input_that_ends_inside_a_message_is_an_error() {
    assert_eq!(
        messages(b"whole\0half", 64, 3),
        [Ok(Some(b"whole".to_vec())), Err(ReadError::Unterminated)]
    );
}

/// Gives `x` for ever, and counts how much was asked for.
struct Endless(usize);

impl std::io::Read for Endless {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        buffer.fill(b'x');
        self.0 += buffer.len();
        assert!(self.0 < 4096, "kept reading past the cap");
        Ok(buffer.len())
    }
}

#[test]
fn a_message_over_the_cap_fails_as_soon_as_it_passes_it() {
    for (length, fits) in [(10, true), (11, false)] {
        let input = [vec![b'x'; length], vec![0]].concat();
        let found = messages(&input, 10, 4).remove(0);
        assert_eq!(found.is_ok(), fits, "{length}: {found:?}");
    }
    let mut reader = BufReader::with_capacity(16, Endless(0));
    assert_eq!(read_message(&mut reader, 100), Err(ReadError::TooLong));
    assert!(reader.get_ref().0 <= 128, "{}", reader.get_ref().0);
}

#[test]
fn a_message_may_hold_a_full_page_that_is_not_ascii() {
    assert_eq!(MAX_MESSAGE_BYTES, 3 * MAX_BYTES + 64 * 1024);
    // Chromium writes each UTF-16 unit outside ASCII as `\uXXXX`. That is most per
    // byte of page for a character of two bytes, or of four, which is two units.
    for character in ['\u{436}', '\u{1f600}'] {
        let wire = 6 * character.len_utf16();
        let page = MAX_BYTES / character.len_utf8() * wire;
        assert!(page + 64 * 1024 <= MAX_MESSAGE_BYTES, "{character}");
    }
    // The queue does not grow with the cap: a longer message enters it only alone.
    assert_eq!(QUEUE_BYTES, 2 * MAX_BYTES + 64 * 1024);
}

#[test]
fn a_string_over_the_page_limit_is_not_copied() {
    // Each lone surrogate would become three replacement characters.
    let read = |length: usize| {
        let mut json = vec![b'a'; length + 2];
        (json[0], json[length + 1]) = (b'"', b'"');
        serde_json::from_slice::<Lossy>(&json).unwrap().0
    };
    assert_eq!(read(MAX_BYTES).map(|text| text.len()), Some(MAX_BYTES));
    assert!(read(MAX_BYTES + 1).is_none());
    // Without its second half, a pair is three bytes before it is replaced.
    let surrogates = format!("\"{}\"", "\\ud800".repeat(MAX_BYTES / 3 + 1));
    let read = serde_json::from_slice::<Lossy>(surrogates.as_bytes()).unwrap();
    assert!(read.0.is_none());
}

// ------------------------------------------------------------------------ queue

/// Sends `lengths` from a thread, reporting each one once it has been queued.
fn sending(sender: Sender, lengths: &'static [usize]) -> mpsc::Receiver<bool> {
    let (report, reports) = mpsc::channel();
    thread::spawn(move || {
        for length in lengths {
            let sent = sender.send(vec![0; *length]);
            if report.send(sent).is_err() || !sent {
                return;
            }
        }
    });
    reports
}

#[test]
fn the_reader_waits_while_the_queued_bytes_fill_the_budget() {
    let (sender, receiver) = queue(10);
    let sent = sending(sender, &[4, 6, 1]);
    assert_eq!(sent.recv_timeout(PATIENCE), Ok(true));
    assert_eq!(sent.recv_timeout(PATIENCE), Ok(true));
    assert!(sent.recv_timeout(BRIEFLY).is_err(), "passed the budget");
    let first = receiver.recv_timeout(PATIENCE).ok().unwrap();
    assert_eq!(first.len(), 4);
    // Taken but not dropped: its bytes are still held.
    assert!(sent.recv_timeout(BRIEFLY).is_err(), "released early");
    drop(first);
    assert_eq!(sent.recv_timeout(PATIENCE), Ok(true));
}

#[test]
fn a_message_larger_than_the_budget_enters_only_an_empty_queue() {
    let (sender, receiver) = queue(10);
    let sent = sending(sender, &[1, 20]);
    assert_eq!(sent.recv_timeout(PATIENCE), Ok(true));
    assert!(sent.recv_timeout(BRIEFLY).is_err(), "entered a held queue");
    drop(receiver.recv_timeout(PATIENCE).ok().unwrap());
    assert_eq!(sent.recv_timeout(PATIENCE), Ok(true));
    assert_eq!(receiver.recv_timeout(PATIENCE).ok().unwrap().len(), 20);
}

#[test]
fn either_end_leaving_ends_the_queue() {
    let (sender, receiver) = queue(10);
    assert_eq!(receiver.recv_timeout(ms(1)).err(), Some(Empty::TimedOut));
    assert!(sender.send(vec![1]));
    drop(sender);
    assert_eq!(&*receiver.recv_timeout(PATIENCE).ok().unwrap(), [1]);
    assert_eq!(receiver.recv_timeout(PATIENCE).err(), Some(Empty::Closed));

    // A reader that is waiting for room stops when the controller leaves.
    let (sender, receiver) = queue(10);
    let sent = sending(sender, &[10, 10]);
    assert_eq!(sent.recv_timeout(PATIENCE), Ok(true));
    assert!(sent.recv_timeout(BRIEFLY).is_err());
    drop(receiver);
    assert_eq!(sent.recv_timeout(PATIENCE), Ok(false));
}

// --------------------------------------------------------------------- commands

fn every_command() -> Vec<Command<'static>> {
    use Command::*;
    vec![
        GetTargets,
        AttachToTarget { target: "T" },
        DiscoverTargets,
        CloseTarget { target: "T" },
        DenyDownloads,
        EnablePage,
        GetFrameTree,
        EnableLifecycleEvents,
        EnableNetwork,
        BypassServiceWorker,
        AddMarker,
        Navigate { url: URL },
        HandleDialog { accept: false },
        CreateIsolatedWorld {
            frame: "F",
            marker: true,
        },
        Evaluate {
            context: 1,
            expression: Expression::Marker,
        },
        GrantVirtualTime,
        PauseVirtualTime,
    ]
}

#[test]
fn the_client_can_send_only_these_commands() {
    let mut methods: Vec<_> = every_command().iter().map(Command::method).collect();
    methods.sort_unstable();
    assert_eq!(
        methods,
        [
            "Browser.setDownloadBehavior",
            "Emulation.setVirtualTimePolicy",
            "Emulation.setVirtualTimePolicy",
            "Network.enable",
            "Network.setBypassServiceWorker",
            "Page.addScriptToEvaluateOnNewDocument",
            "Page.createIsolatedWorld",
            "Page.enable",
            "Page.getFrameTree",
            "Page.handleJavaScriptDialog",
            "Page.navigate",
            "Page.setLifecycleEventsEnabled",
            "Runtime.evaluate",
            "Target.attachToTarget",
            "Target.closeTarget",
            "Target.getTargets",
            "Target.setDiscoverTargets",
        ]
    );
    // A new variant does not compile until it is listed above and here.
    for command in every_command() {
        use Command::*;
        match command {
            GetTargets
            | AttachToTarget { .. }
            | DiscoverTargets
            | CloseTarget { .. }
            | DenyDownloads
            | EnablePage
            | GetFrameTree
            | EnableLifecycleEvents
            | EnableNetwork
            | BypassServiceWorker
            | AddMarker
            | Navigate { .. }
            | HandleDialog { .. }
            | CreateIsolatedWorld { .. }
            | Evaluate { .. }
            | GrantVirtualTime
            | PauseVirtualTime => {}
        }
    }
}

#[test]
fn commands_carry_their_fixed_parameters() {
    let params = |command: Command| command.params();
    assert_eq!(params(Command::DenyDownloads), json!({"behavior": "deny"}));
    assert_eq!(
        params(Command::BypassServiceWorker),
        json!({"bypass": true})
    );
    assert_eq!(
        params(Command::GrantVirtualTime),
        json!({"policy": "pauseIfNetworkFetchesPending", "budget": 30000,
               "maxVirtualTimeTaskStarvationCount": 9999})
    );
    assert_eq!(
        params(Command::PauseVirtualTime),
        json!({"policy": "pause"})
    );
    assert_eq!(
        params(Command::AddMarker),
        json!({"source": MARKER_SOURCE, "worldName": "scuttle-marker"})
    );
    assert_eq!(
        params(Command::CreateIsolatedWorld {
            frame: "F",
            marker: true
        }),
        json!({"frameId": "F", "worldName": "scuttle-marker"})
    );
    // The plain snapshot has a world of its own.
    assert_eq!(
        params(Command::CreateIsolatedWorld {
            frame: "F",
            marker: false
        }),
        json!({"frameId": "F"})
    );
    let marker = params(Command::Evaluate {
        context: 7,
        expression: Expression::Marker,
    });
    assert_eq!(
        marker,
        json!({"contextId": 7, "awaitPromise": true, "returnByValue": true,
               "expression": COLLECT_MARKER})
    );
    let plain = params(Command::Evaluate {
        context: 7,
        expression: Expression::Snapshot,
    });
    assert_eq!(plain.get("awaitPromise"), None);
    let expression = plain["expression"].as_str().unwrap();
    assert!(expression.contains("outerHTML"), "{expression}");
    assert!(expression.contains(&format!("s.length>{MAX_BYTES}?{{length:s.length}}")));
}

/// The script that was probed on headless shell 1255, whole. A change needs new
/// probes.
#[test]
fn the_marker_scripts_are_exactly_these() {
    // Fixed text, with no data from a page or a caller. Both take the copy the same
    // way, after the same ten seconds.
    let installed = r#"(()=>{if(window!==window.top)return;let resolve,armed=false;globalThis.__scuttleSnapshot=new Promise(r=>resolve=r);const arm=()=>{if(armed)return;armed=true;AbortSignal.timeout(10000).addEventListener('abort',()=>{const s=(document.doctype?new XMLSerializer().serializeToString(document.doctype)+'\n':'')+(document.documentElement?document.documentElement.outerHTML:'');resolve(s.length>20000000?{length:s.length}:{html:s})})};if(document.readyState==='complete')arm();addEventListener('load',e=>{if(!e.isTrusted||e.target!==document)return;arm()},{capture:true})})()"#;
    assert_eq!(MARKER_SOURCE, installed);
    // For a document in which the shell did not run the installed one.
    let collected = r#"globalThis.__scuttleSnapshot||(globalThis.__scuttleSnapshot=new Promise(resolve=>AbortSignal.timeout(10000).addEventListener('abort',()=>{const s=(document.doctype?new XMLSerializer().serializeToString(document.doctype)+'\n':'')+(document.documentElement?document.documentElement.outerHTML:'');resolve(s.length>20000000?{length:s.length}:{html:s})})))"#;
    assert_eq!(COLLECT_MARKER, collected);
    // Their length limit is the server's.
    for script in [installed, collected] {
        assert!(script.contains(&format!("s.length>{MAX_BYTES}?")));
    }
}

// ------------------------------------------------------------------ the machine

/// A command the machine sent.
#[derive(Clone, Debug)]
struct Sent {
    id: u64,
    method: String,
    params: Value,
    session: Option<String>,
}

/// The browser's side of the pipe, and the clock.
struct Browser {
    render: Render,
    now: Duration,
    sent: Vec<Sent>,
}

impl Browser {
    fn new(url: &str) -> Self {
        let mut browser = Browser {
            render: Render::new(url.to_owned()),
            now: Duration::ZERO,
            sent: Vec::new(),
        };
        browser.collect();
        browser
    }

    /// Answers the setup commands, up to and including the navigation's being sent.
    fn navigating(url: &str) -> Self {
        let mut browser = Browser::new(url);
        browser.tick(Duration::ZERO);
        for _ in 0..20 {
            if browser.count("Page.navigate") > 0 {
                return browser;
            }
            let command = browser.sent.last().expect("a command").clone();
            let result = match command.method.as_str() {
                "Target.getTargets" => {
                    json!({"targetInfos": [{"targetId": "MAIN", "type": "page"}]})
                }
                "Target.attachToTarget" => json!({"sessionId": "SESSION"}),
                "Page.getFrameTree" => json!({"frameTree": {"frame": {"id": "MAIN"}}}),
                _ => json!({}),
            };
            browser.reply(command.id, result);
        }
        panic!("never navigated: {:?}", browser.sent);
    }

    fn collect(&mut self) {
        for mut bytes in self.render.take_output() {
            assert_eq!(bytes.pop(), Some(0), "a command ends with a NUL");
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            self.sent.push(Sent {
                id: value["id"].as_u64().unwrap(),
                method: value["method"].as_str().unwrap().to_owned(),
                params: value["params"].clone(),
                session: value["sessionId"].as_str().map(str::to_owned),
            });
        }
    }

    fn raw(&mut self, message: &[u8]) {
        self.render.receive(self.now, message);
        self.collect();
    }

    fn message(&mut self, value: Value) {
        self.raw(value.to_string().as_bytes());
    }

    fn reply(&mut self, id: u64, result: Value) {
        self.message(json!({"id": id, "result": result}));
    }

    fn fail(&mut self, id: u64) {
        self.message(json!({"id": id, "error": {"code": -32000, "message": "gone"}}));
    }

    fn event(&mut self, method: &str, params: Value) {
        self.message(json!({"method": method, "params": params, "sessionId": "SESSION"}));
    }

    /// Moves the clock to `at` and lets the machine act on it.
    fn tick(&mut self, at: Duration) {
        assert!(at >= self.now);
        self.now = at;
        self.render.tick(at);
        self.collect();
    }

    fn count(&self, method: &str) -> usize {
        self.sent
            .iter()
            .filter(|sent| sent.method == method)
            .count()
    }

    fn nth(&self, method: &str, nth: usize) -> Option<Sent> {
        let mut found = self.sent.iter().filter(|sent| sent.method == method);
        found.nth(nth).cloned()
    }

    fn last(&self, method: &str) -> Sent {
        let mut found = self.sent.iter().rev();
        found
            .find(|sent| sent.method == method)
            .unwrap_or_else(|| panic!("no {method} in {:?}", self.sent))
            .clone()
    }

    fn navigate_reply(&mut self, result: Value) {
        let id = self.last("Page.navigate").id;
        self.reply(id, result);
    }

    // -- events

    fn requested(&mut self, url: &str, disposition: &str) {
        self.event(
            "Page.frameRequestedNavigation",
            json!({"frameId": "MAIN", "url": url, "disposition": disposition,
                   "reason": "scriptInitiated"}),
        );
    }

    fn started(&mut self, loader: &str, url: &str, kind: &str) {
        self.event(
            "Page.frameStartedNavigating",
            json!({"frameId": "MAIN", "loaderId": loader, "url": url, "navigationType": kind}),
        );
    }

    fn request(&mut self, loader: &str, url: &str) {
        self.event(
            "Network.requestWillBeSent",
            json!({"requestId": loader, "loaderId": loader, "type": "Document",
                   "frameId": "MAIN", "request": {"url": url}}),
        );
    }

    /// The next hop of `loader`'s request, after a redirect reply with `mark`.
    fn redirect(&mut self, loader: &str, url: &str, status: u16, mark: Option<&str>) {
        self.event(
            "Network.requestWillBeSent",
            json!({"requestId": loader, "loaderId": loader, "type": "Document",
                   "frameId": "MAIN", "request": {"url": url},
                   "redirectResponse": {"url": "http://from.test/", "status": status,
                                        "headers": headers(mark)}}),
        );
    }

    fn response(&mut self, loader: &str, url: &str, status: u16, mark: Option<&str>) {
        self.answered(loader, url, status, headers(mark), false);
    }

    fn answered(&mut self, loader: &str, url: &str, status: u16, headers: Value, worker: bool) {
        self.event(
            "Network.responseReceived",
            json!({"requestId": loader, "loaderId": loader, "type": "Document",
                   "frameId": "MAIN", "response": {"url": url, "status": status,
                   "headers": headers, "fromServiceWorker": worker}}),
        );
    }

    fn loading_failed(&mut self, loader: &str, error: &str, canceled: bool) {
        self.event(
            "Network.loadingFailed",
            json!({"requestId": loader, "errorText": error, "canceled": canceled,
                   "type": "Document"}),
        );
    }

    fn commit(&mut self, loader: &str, url: &str) {
        self.event(
            "Page.frameNavigated",
            json!({"frame": {"id": "MAIN", "loaderId": loader, "url": url}}),
        );
    }

    fn error_page(&mut self, loader: &str, unreachable: &str) {
        self.event(
            "Page.frameNavigated",
            json!({"frame": {"id": "MAIN", "loaderId": loader,
                   "url": "chrome-error://chromewebdata/", "unreachableUrl": unreachable}}),
        );
    }

    fn lifecycle(&mut self, loader: &str, name: &str) {
        self.event(
            "Page.lifecycleEvent",
            json!({"frameId": "MAIN", "loaderId": loader, "name": name}),
        );
    }

    fn load(&mut self, loader: &str) {
        self.lifecycle(loader, "load");
    }

    /// A whole 200 response, from the request to the commit.
    fn arrive(&mut self, loader: &str, url: &str) {
        self.request(loader, url);
        self.response(loader, url, 200, None);
        self.commit(loader, url);
    }

    /// The first document, loaded.
    fn first(url: &str) -> Self {
        let mut browser = Browser::navigating(url);
        browser.arrive("L1", url);
        browser.navigate_reply(json!({"frameId": "MAIN", "loaderId": "L1"}));
        browser.load("L1");
        let grant = browser.last("Emulation.setVirtualTimePolicy").id;
        browser.reply(grant, json!({}));
        browser
    }

    /// Answers the latest marker world, and returns the ID of the evaluation in it.
    fn marker(&mut self) -> u64 {
        let world = self.last("Page.createIsolatedWorld");
        assert_eq!(world.params["worldName"], "scuttle-marker", "{world:?}");
        self.reply(world.id, json!({"executionContextId": 2}));
        let evaluate = self.last("Runtime.evaluate");
        assert_eq!(evaluate.params["awaitPromise"], true, "{evaluate:?}");
        evaluate.id
    }

    fn value(&mut self, id: u64, value: Value) {
        self.reply(id, json!({"result": {"type": "object", "value": value}}));
    }

    /// The marker of the latest loaded document resolves to `html`.
    fn marked(&mut self, html: &str) {
        let evaluate = self.marker();
        self.value(evaluate, json!({"html": html}));
    }

    /// Answers the plain snapshot that must have been asked for.
    fn plain(&mut self, value: Value) {
        let world = self.last("Page.createIsolatedWorld");
        assert_eq!(world.params.get("worldName"), None, "{world:?}");
        self.reply(world.id, json!({"executionContextId": 9}));
        let evaluate = self.last("Runtime.evaluate");
        assert_eq!(evaluate.params.get("awaitPromise"), None, "{evaluate:?}");
        self.value(evaluate.id, value);
    }

    fn expire(&mut self) {
        self.event("Emulation.virtualTimeBudgetExpired", json!({}));
    }

    fn dialog(&mut self, kind: &str) {
        self.event("Page.javascriptDialogOpening", json!({"type": kind}));
    }

    fn outcome(&self) -> &Outcome {
        let outcome = self.render.outcome();
        outcome.unwrap_or_else(|| panic!("no outcome: {:?}", self.sent))
    }

    fn undecided(&self) {
        assert_eq!(self.render.outcome(), None);
    }
}

fn headers(mark: Option<&str>) -> Value {
    mark.map_or_else(|| json!({}), |mark| json!({"scuttle-refused": mark}))
}

fn page(url: &str, html: &str, settled: bool) -> Outcome {
    Outcome::Page {
        status: Some(200),
        url: url.into(),
        html: html.into(),
        settled,
    }
}

#[test]
fn setup_happens_in_order_before_the_one_navigation() {
    let browser = Browser::navigating(URL);
    let methods: Vec<_> = browser.sent.iter().map(|s| s.method.as_str()).collect();
    assert_eq!(
        methods,
        [
            "Target.getTargets",
            "Target.attachToTarget",
            "Target.setDiscoverTargets",
            "Browser.setDownloadBehavior",
            "Page.enable",
            "Page.getFrameTree",
            "Page.setLifecycleEventsEnabled",
            "Network.enable",
            "Network.setBypassServiceWorker",
            "Page.addScriptToEvaluateOnNewDocument",
            "Page.navigate",
        ]
    );
    for sent in &browser.sent {
        let browser_level =
            sent.method.starts_with("Target.") || sent.method.starts_with("Browser.");
        let session = (!browser_level).then_some("SESSION");
        assert_eq!(sent.session.as_deref(), session, "{sent:?}");
    }
    assert_eq!(browser.last("Page.navigate").params, json!({"url": URL}));
    assert_eq!(
        browser.last("Network.enable").params["maxTotalBufferSize"],
        65536
    );
}

#[test]
fn a_browser_with_no_page_yet_is_asked_again_later() {
    let mut browser = Browser::new(URL);
    browser.tick(ms(0));
    let id = browser.last("Target.getTargets").id;
    browser.reply(id, json!({"targetInfos": []}));
    assert_eq!(browser.count("Target.getTargets"), 1, "asked again at once");
    browser.tick(ms(50));
    assert_eq!(browser.count("Target.getTargets"), 2);
}

#[test]
fn a_failed_setup_command_ends_the_render() {
    let mut browser = Browser::new(URL);
    browser.tick(ms(0));
    let id = browser.last("Target.getTargets").id;
    browser.fail(id);
    assert_eq!(*browser.outcome(), Outcome::Broken);
}

#[test]
fn a_page_that_stays_is_the_marker_snapshot_when_the_one_grant_ends() {
    let mut browser = Browser::first(URL);
    // The marker is asked for first, then the grant.
    let order: Vec<_> = browser
        .sent
        .iter()
        .rev()
        .take(2)
        .map(|s| s.method.clone())
        .collect();
    assert_eq!(
        order,
        ["Emulation.setVirtualTimePolicy", "Page.createIsolatedWorld"]
    );
    browser.marked("<p>at ten seconds</p>");
    browser.undecided();
    browser.expire();
    assert_eq!(*browser.outcome(), page(URL, "<p>at ten seconds</p>", true));
    assert_eq!(
        browser.last("Emulation.setVirtualTimePolicy").params,
        json!({"policy": "pause"})
    );
}

#[test]
fn virtual_time_is_granted_once_however_many_documents_there_are() {
    let mut browser = Browser::first(URL);
    for loader in ["L2", "L3", "L4"] {
        browser.arrive(loader, "http://next.test/");
        browser.load(loader);
    }
    let grants = browser
        .sent
        .iter()
        .filter(|s| s.params["policy"] == "pauseIfNetworkFetchesPending");
    assert_eq!(grants.count(), 1);
    // But each document's snapshot is collected.
    assert_eq!(browser.count("Page.createIsolatedWorld"), 4);
}

#[test]
fn a_followed_page_replaces_the_one_before() {
    let mut browser = Browser::first(URL);
    let old = browser.marker();
    browser.requested("http://next.test/", "currentTab");
    browser.arrive("L2", "http://next.test/");
    browser.fail(old);
    browser.load("L2");
    browser.marked("<p>next</p>");
    browser.expire();
    assert_eq!(
        *browser.outcome(),
        page("http://next.test/", "<p>next</p>", true)
    );
}

#[test]
fn a_late_reply_from_a_replaced_page_is_not_the_new_pages() {
    let mut browser = Browser::first(URL);
    let old = browser.marker();
    browser.arrive("L2", "http://next.test/");
    browser.load("L2");
    let new = browser.marker();
    browser.value(old, json!({"html": "<p>old</p>"}));
    browser.value(new, json!({"html": "<p>new</p>"}));
    browser.expire();
    assert_eq!(
        *browser.outcome(),
        page("http://next.test/", "<p>new</p>", true)
    );
}

#[test]
fn the_final_url_follows_history_changes_but_not_after_the_snapshot() {
    let mut browser = Browser::first(URL);
    let within = |browser: &mut Browser, url: &str| {
        browser.event(
            "Page.navigatedWithinDocument",
            json!({"frameId": "MAIN", "url": url}),
        );
    };
    let evaluate = browser.marker();
    within(&mut browser, "http://public.test/pushed");
    browser.value(evaluate, json!({"html": "x"}));
    within(&mut browser, "http://public.test/later");
    browser.expire();
    assert_eq!(
        *browser.outcome(),
        page("http://public.test/pushed", "x", true)
    );
}

#[test]
fn urls_lose_their_credentials_and_keep_their_fragment() {
    let mut browser = Browser::navigating(URL);
    browser.request("L1", "http://user:pw@public.test/a");
    browser.response("L1", "http://user:pw@public.test/a", 200, None);
    browser.event(
        "Page.frameNavigated",
        json!({"frame": {"id": "MAIN", "loaderId": "L1",
               "url": "http://user:pw@public.test/a", "urlFragment": "#part"}}),
    );
    browser.load("L1");
    browser.marked("x");
    browser.expire();
    assert_eq!(
        *browser.outcome(),
        page("http://public.test/a#part", "x", true)
    );

    let mut browser = Browser::first(URL);
    browser.request("L2", "https://user:pw@private.test/x");
    browser.loading_failed("L2", TUNNEL, false);
    browser.error_page("L2", "https://user:pw@private.test/x");
    assert_eq!(
        *browser.outcome(),
        Outcome::Tunnel("private.test:443".into())
    );
}

#[test]
fn a_tunnel_is_named_by_host_and_port() {
    for (url, authority) in [
        ("https://private.test/x", "private.test:443"),
        ("https://private.test:8443/x", "private.test:8443"),
        ("https://[::1]/x", "[::1]:443"),
    ] {
        let mut browser = Browser::first(URL);
        browser.request("L2", url);
        browser.loading_failed("L2", TUNNEL, false);
        browser.error_page("L2", url);
        assert_eq!(*browser.outcome(), Outcome::Tunnel(authority.into()));
    }
}

// -- the verdict, one test for each row of the design's table

#[test]
fn a_committed_refusal_ends_the_render_at_once() {
    for kind in [
        Refused::PrivateAddress,
        Refused::BadRequest,
        Refused::CannotFetch,
        Refused::CannotConnect,
        Refused::BadResponse,
        Refused::RequestLimit,
    ] {
        let mut browser = Browser::first(URL);
        browser.marked("good");
        browser.request("L2", "http://private.test/");
        browser.response("L2", "http://private.test/", 403, Some(kind.name()));
        browser.undecided();
        browser.commit("L2", "http://private.test/");
        assert_eq!(*browser.outcome(), Outcome::Refused(kind));
        // Nothing afterwards changes it, and nothing more is sent.
        let sent = browser.sent.len();
        browser.load("L2");
        browser.arrive("L3", "http://next.test/");
        browser.expire();
        browser.tick(ms(26_000));
        assert_eq!(*browser.outcome(), Outcome::Refused(kind));
        assert_eq!(browser.sent.len(), sent);
    }
}

#[test]
fn a_mark_from_a_service_worker_or_with_an_unknown_value_is_ignored() {
    for (mark, worker) in [("PRIVATE_ADDRESS", true), ("what a site wrote", false)] {
        let mut browser = Browser::navigating(URL);
        browser.request("L1", URL);
        browser.answered("L1", URL, 200, headers(Some(mark)), worker);
        browser.commit("L1", URL);
        browser.load("L1");
        browser.marked("x");
        browser.expire();
        assert_eq!(*browser.outcome(), page(URL, "x", true), "{mark}");
    }
}

#[test]
fn another_error_page_names_chromiums_error() {
    for (error, named) in [
        (
            "net::ERR_TOO_MANY_REDIRECTS",
            Some("net::ERR_TOO_MANY_REDIRECTS"),
        ),
        ("net::ERR_EMPTY_RESPONSE", Some("net::ERR_EMPTY_RESPONSE")),
        // Only a name of Chromium's own shape is repeated.
        ("net::ERR_X <b>from a page</b>", None),
        ("anything else", None),
    ] {
        let mut browser = Browser::first(URL);
        browser.request("L2", "http://next.test/");
        browser.loading_failed("L2", error, false);
        browser.error_page("L2", "http://next.test/");
        assert_eq!(*browser.outcome(), Outcome::Net(named.map(str::to_owned)));
    }
}

#[test]
fn an_error_page_with_no_known_error_is_still_an_error() {
    // As an HTTPS-First interstitial would be.
    let mut browser = Browser::first(URL);
    browser.error_page("L2", "http://next.test/");
    assert_eq!(*browser.outcome(), Outcome::Net(None));
}

#[test]
fn a_first_navigation_that_fails_is_judged_from_its_reply() {
    let download = json!({"frameId": "MAIN", "loaderId": "L1",
                          "errorText": "net::ERR_ABORTED", "isDownload": true});
    let aborted = json!({"frameId": "MAIN", "loaderId": "L1",
                         "errorText": "net::ERR_ABORTED", "isDownload": false});
    for (reply, expected) in [(download, Outcome::Download), (aborted, Outcome::Net(None))] {
        let mut browser = Browser::navigating(URL);
        browser.request("L1", URL);
        browser.response("L1", URL, 200, None);
        browser.loading_failed("L1", "net::ERR_ABORTED", true);
        browser.undecided();
        browser.navigate_reply(reply);
        assert_eq!(*browser.outcome(), expected);
    }
    // The reply can come before the error page commits.
    let mut browser = Browser::navigating(URL);
    browser.request("L1", "https://private.test/x");
    browser.loading_failed("L1", TUNNEL, false);
    browser.navigate_reply(json!({"frameId": "MAIN", "loaderId": "L1", "errorText": TUNNEL}));
    assert_eq!(
        *browser.outcome(),
        Outcome::Tunnel("private.test:443".into())
    );
}

#[test]
fn a_first_navigation_refused_before_it_failed_is_that_refusal() {
    let mut browser = Browser::navigating(URL);
    browser.request("L1", URL);
    browser.response("L1", URL, 502, Some("Bad response"));
    browser.navigate_reply(json!({"frameId": "MAIN", "loaderId": "L1",
                                  "errorText": "net::ERR_INVALID_RESPONSE"}));
    assert_eq!(*browser.outcome(), Outcome::Refused(Refused::BadResponse));
}

#[test]
fn a_navigation_command_the_browser_rejects_is_a_failed_load() {
    let mut browser = Browser::navigating(URL);
    let id = browser.last("Page.navigate").id;
    browser.fail(id);
    assert_eq!(*browser.outcome(), Outcome::Net(None));
}

#[test]
fn a_cancelled_late_navigation_leaves_the_page_and_the_render_goes_on() {
    for status in [204, 200] {
        let mut browser = Browser::first(URL);
        browser.marked("kept");
        browser.requested("http://public.test/none", "currentTab");
        browser.request("L2", "http://public.test/none");
        browser.response("L2", "http://public.test/none", status, None);
        browser.loading_failed("L2", "net::ERR_ABORTED", true);
        browser.undecided();
        browser.expire();
        assert_eq!(*browser.outcome(), page(URL, "kept", true));
    }
}

// -- pending navigations

/// Each way a navigation is first seen.
type Step = fn(&mut Browser);

fn signals() -> [(&'static str, Step); 4] {
    [
        ("requested", |b| {
            b.requested("http://next.test/", "currentTab")
        }),
        ("started", |b| {
            b.started("L2", "http://next.test/", "differentDocument")
        }),
        ("reload", |b| b.started("L2", "http://next.test/", "reload")),
        ("request", |b| b.request("L2", "http://next.test/")),
    ]
}

#[test]
fn each_signal_alone_makes_a_navigation_pending() {
    for (name, signal) in signals() {
        let mut browser = Browser::first(URL);
        browser.marked("before");
        signal(&mut browser);
        browser.expire();
        browser.undecided();
        browser.tick(ms(25_000));
        browser.tick(ms(28_000));
        assert_eq!(*browser.outcome(), page(URL, "before", false), "{name}");
    }
}

#[test]
fn other_frames_other_tabs_and_changes_within_a_document_are_not_pending() {
    let others: [fn(&mut Browser); 5] = [
        |b| b.requested("http://next.test/", "newTab"),
        |b| b.requested("http://next.test/", "download"),
        |b| b.started("L2", URL, "sameDocument"),
        |b| b.started("L2", URL, "historySameDocument"),
        |b| {
            b.event(
                "Network.requestWillBeSent",
                json!({"requestId": "F2", "loaderId": "F2", "type": "Document",
                       "frameId": "CHILD", "request": {"url": "http://private.test/"}}),
            );
            b.event(
                "Network.responseReceived",
                json!({"requestId": "F2", "loaderId": "F2", "type": "Document", "frameId": "CHILD",
                       "response": {"url": "http://private.test/", "status": 403,
                                    "headers": headers(Some("PRIVATE_ADDRESS"))}}),
            );
            b.loading_failed("F2", TUNNEL, false);
            b.event(
                "Page.frameNavigated",
                json!({"frame": {"id": "CHILD", "parentId": "MAIN", "loaderId": "F2",
                       "url": "chrome-error://chromewebdata/",
                       "unreachableUrl": "https://private.test/"}}),
            );
        },
    ];
    for other in others {
        let mut browser = Browser::first(URL);
        browser.marked("x");
        other(&mut browser);
        browser.expire();
        assert_eq!(*browser.outcome(), page(URL, "x", true));
    }
}

#[test]
fn a_requested_navigation_that_never_starts_is_waited_for_only_briefly() {
    // A `mailto:` link, for one, is requested and never fetched.
    let mut browser = Browser::first(URL);
    browser.marked("x");
    browser.requested("mailto:someone@public.test", "currentTab");
    browser.expire();
    browser.tick(ms(900));
    browser.undecided();
    browser.tick(ms(1_000));
    assert_eq!(*browser.outcome(), page(URL, "x", false));
}

#[test]
fn a_navigation_still_pending_when_time_ends_may_yet_be_refused() {
    let mut browser = Browser::first(URL);
    browser.marked("x");
    browser.request("L2", "http://private.test/");
    browser.expire();
    browser.tick(ms(5_000));
    browser.undecided();
    browser.response("L2", "http://private.test/", 403, Some("PRIVATE_ADDRESS"));
    browser.commit("L2", "http://private.test/");
    assert_eq!(
        *browser.outcome(),
        Outcome::Refused(Refused::PrivateAddress)
    );
}

#[test]
fn a_page_that_arrives_after_time_ends_is_returned_unsettled() {
    let mut browser = Browser::first(URL);
    browser.marked("old");
    browser.request("L2", "http://next.test/");
    browser.expire();
    browser.response("L2", "http://next.test/", 200, None);
    browser.commit("L2", "http://next.test/");
    browser.load("L2");
    browser.tick(ms(1_000));
    browser.plain(json!({"html": "new"}));
    assert_eq!(*browser.outcome(), page("http://next.test/", "new", false));
}

#[test]
fn a_pending_navigation_that_is_cancelled_after_time_ends_settles_the_page() {
    let mut browser = Browser::first(URL);
    browser.marked("x");
    browser.request("L2", "http://public.test/none");
    browser.expire();
    browser.loading_failed("L2", "net::ERR_ABORTED", true);
    assert_eq!(*browser.outcome(), page(URL, "x", true));
}

#[test]
fn at_the_deadline_a_pending_navigations_refusal_is_reported() {
    let refused: [(Step, Outcome); 2] = [
        (
            |b| b.response("L2", "http://private.test/", 403, Some("PRIVATE_ADDRESS")),
            Outcome::Refused(Refused::PrivateAddress),
        ),
        (
            |b| b.loading_failed("L2", TUNNEL, false),
            Outcome::Tunnel("private.test:443".into()),
        ),
    ];
    for (answer, expected) in refused {
        let mut browser = Browser::first(URL);
        browser.marked("x");
        browser.request("L2", "https://private.test/");
        answer(&mut browser);
        browser.tick(ms(25_000));
        assert_eq!(*browser.outcome(), expected);
    }
}

#[test]
fn at_the_deadline_a_pending_navigation_with_no_outcome_keeps_the_old_page() {
    let mut browser = Browser::first(URL);
    browser.marked("kept");
    browser.request("L2", "http://next.test/");
    browser.tick(ms(24_999));
    browser.undecided();
    browser.tick(ms(25_000));
    assert_eq!(*browser.outcome(), page(URL, "kept", false));
}

// -- HTTPS-Upgrades, as the design reads Chromium's source (not recorded)

const PLAIN: &str = "http://site.test/";
const UPGRADED: &str = "https://site.test/";

/// The first navigation, upgraded by the browser itself.
fn upgraded() -> Browser {
    let mut browser = Browser::navigating(PLAIN);
    browser.request("L1", PLAIN);
    browser.redirect("L1", UPGRADED, 307, None);
    browser
}

/// The rest of a fallback to plain http that succeeds or is refused.
fn fallback(browser: &mut Browser, status: u16, mark: Option<&str>) {
    browser.redirect("L1", PLAIN, 307, None);
    browser.response("L1", PLAIN, status, mark);
    browser.commit("L1", PLAIN);
    browser.navigate_reply(json!({"frameId": "MAIN", "loaderId": "L1"}));
}

fn settle(browser: &mut Browser) {
    browser.load("L1");
    browser.marked("x");
    browser.expire();
}

#[test]
fn an_upgrade_that_succeeds_ends_at_https() {
    let mut browser = upgraded();
    browser.response("L1", UPGRADED, 200, None);
    browser.commit("L1", UPGRADED);
    settle(&mut browser);
    assert_eq!(*browser.outcome(), page(UPGRADED, "x", true));
}

#[test]
fn a_failed_upgrade_hop_is_not_the_verdict() {
    // With and without a report of the failed hop, which may also read as cancelled.
    for failure in [
        None,
        Some((TUNNEL, false)),
        Some(("net::ERR_ABORTED", true)),
    ] {
        let mut browser = upgraded();
        if let Some((error, canceled)) = failure {
            browser.loading_failed("L1", error, canceled);
        }
        fallback(&mut browser, 200, None);
        settle(&mut browser);
        assert_eq!(*browser.outcome(), page(PLAIN, "x", true), "{failure:?}");
    }
}

#[test]
fn a_refused_fallback_is_reported() {
    for kind in [
        Refused::PrivateAddress,
        Refused::BadResponse,
        Refused::CannotConnect,
    ] {
        let mut browser = upgraded();
        browser.loading_failed("L1", TUNNEL, false);
        fallback(&mut browser, 502, Some(kind.name()));
        assert_eq!(*browser.outcome(), Outcome::Refused(kind));
    }
}

#[test]
fn a_late_navigation_that_is_upgraded_and_then_refused_is_reported() {
    let mut browser = Browser::first(URL);
    browser.marked("x");
    browser.request("L2", "http://private.test/");
    browser.redirect("L2", "https://private.test/", 307, None);
    browser.loading_failed("L2", TUNNEL, false);
    browser.redirect("L2", "http://private.test/", 307, None);
    browser.response("L2", "http://private.test/", 403, Some("PRIVATE_ADDRESS"));
    browser.commit("L2", "http://private.test/");
    assert_eq!(
        *browser.outcome(),
        Outcome::Refused(Refused::PrivateAddress)
    );
}

#[test]
fn a_fallback_pending_at_the_deadline_forgets_the_refused_upgrade() {
    let mut browser = Browser::first(URL);
    browser.marked("x");
    browser.request("L2", "http://next.test/");
    browser.redirect("L2", "https://next.test/", 307, None);
    browser.loading_failed("L2", TUNNEL, false);
    browser.redirect("L2", "http://next.test/", 307, None);
    browser.tick(ms(25_000));
    assert_eq!(*browser.outcome(), page(URL, "x", false));
}

#[test]
fn a_marked_redirect_that_was_followed_is_not_reported() {
    let mut browser = Browser::navigating(URL);
    browser.request("L1", URL);
    browser.redirect("L1", "http://next.test/", 302, Some("PRIVATE_ADDRESS"));
    browser.response("L1", "http://next.test/", 200, None);
    browser.commit("L1", "http://next.test/");
    browser.load("L1");
    browser.marked("x");
    browser.expire();
    assert_eq!(*browser.outcome(), page("http://next.test/", "x", true));
}

/// A page whose navigation was only asked for, and whose marker has not replied.
#[test]
fn a_requested_navigation_leaves_the_current_page_to_be_snapshotted() {
    // With and without an older page's snapshot, which must not stand in.
    for older in [false, true] {
        let mut browser = Browser::first(URL);
        if older {
            browser.marked("older");
            browser.arrive("L2", "http://next.test/");
            browser.load("L2");
        }
        browser.marker();
        browser.requested("mailto:someone@public.test", "currentTab");
        browser.expire();
        browser.tick(ms(999));
        browser.undecided();
        browser.tick(ms(1_000));
        browser.plain(json!({"html": "current"}));
        let url = if older { "http://next.test/" } else { URL };
        assert_eq!(*browser.outcome(), page(url, "current", false), "{older}");
    }
}

/// A followed page that has its document but never finishes loading.
fn followed_without_load(older: bool) -> Browser {
    let mut browser = Browser::first(URL);
    if older {
        browser.marked("older");
    }
    browser.arrive("L2", "http://next.test/");
    browser.lifecycle("L2", "DOMContentLoaded");
    browser
}

#[test]
fn at_expiry_a_document_that_has_not_loaded_is_snapshotted_at_once() {
    for older in [false, true] {
        let mut browser = followed_without_load(older);
        browser.expire();
        // The first page's marker, if it was left unanswered, is not this one's.
        browser.plain(json!({"html": "partial"}));
        let expected = page("http://next.test/", "partial", false);
        assert_eq!(*browser.outcome(), expected, "{older}");
    }
}

#[test]
fn at_the_deadline_a_document_that_has_not_loaded_is_snapshotted() {
    for older in [false, true] {
        let mut browser = followed_without_load(older);
        browser.tick(ms(1_000));
        // The first page's marker world may be overdue, which is not what is tested.
        if !older {
            let world = browser.last("Page.createIsolatedWorld").id;
            browser.reply(world, json!({"executionContextId": 2}));
        }
        browser.tick(ms(25_000));
        browser.plain(json!({"html": "partial"}));
        let expected = page("http://next.test/", "partial", false);
        assert_eq!(*browser.outcome(), expected, "{older}");
    }
}

#[test]
fn the_last_document_allowed_is_snapshotted_if_it_has_only_its_document() {
    let mut browser = never_still(Some("first"));
    browser.lifecycle("L10", "DOMContentLoaded");
    browser.tick(ms(1_999));
    browser.undecided();
    browser.tick(ms(2_000));
    browser.plain(json!({"html": "tenth"}));
    let expected = page("http://again.test/", "tenth", false);
    assert_eq!(*browser.outcome(), expected);
}

#[test]
fn a_document_that_gets_its_document_after_expiry_is_snapshotted_then() {
    let mut browser = Browser::first(URL);
    browser.marked("older");
    browser.arrive("L2", "http://next.test/");
    browser.expire();
    browser.tick(ms(5_000));
    browser.undecided();
    browser.lifecycle("L2", "DOMContentLoaded");
    browser.plain(json!({"html": "partial"}));
    let expected = page("http://next.test/", "partial", false);
    assert_eq!(*browser.outcome(), expected);
}

// -- the marker and the end of the grant

#[test]
fn a_marker_that_never_replies_gives_way_to_a_plain_snapshot() {
    let mut browser = Browser::first(URL);
    let evaluate = browser.marker();
    browser.tick(ms(5_000));
    browser.undecided();
    browser.expire();
    let worlds = browser.count("Page.createIsolatedWorld");
    browser.tick(ms(5_999));
    assert_eq!(browser.count("Page.createIsolatedWorld"), worlds);
    browser.tick(ms(6_000));
    browser.plain(json!({"html": "plain"}));
    assert_eq!(*browser.outcome(), page(URL, "plain", true));
    // Its reply, if it ever comes, changes nothing.
    browser.value(evaluate, json!({"html": "late"}));
    assert_eq!(*browser.outcome(), page(URL, "plain", true));
}

#[test]
fn a_marker_that_replies_just_after_expiry_is_used() {
    let mut browser = Browser::first(URL);
    let evaluate = browser.marker();
    browser.expire();
    browser.tick(ms(500));
    browser.value(evaluate, json!({"html": "marked"}));
    assert_eq!(*browser.outcome(), page(URL, "marked", true));
}

#[test]
fn a_missing_or_failed_marker_is_no_snapshot() {
    let ends: [fn(&mut Browser, u64); 3] = [
        |b, id| b.value(id, json!({"missing": true})),
        |b, id| b.fail(id),
        |b, id| {
            b.reply(
                id,
                json!({"result": {"type": "object"}, "exceptionDetails": {}}),
            )
        },
    ];
    for end in ends {
        let mut browser = Browser::first(URL);
        let evaluate = browser.marker();
        end(&mut browser, evaluate);
        browser.expire();
        // Nothing left to wait for.
        browser.plain(json!({"html": "plain"}));
        assert_eq!(*browser.outcome(), page(URL, "plain", true));
    }
}

#[test]
fn a_page_too_large_to_return_says_so() {
    for value in [
        json!({"length": MAX_BYTES + 1}),
        json!({"html": "é".repeat(MAX_BYTES / 2 + 1)}),
    ] {
        let mut browser = Browser::first(URL);
        let evaluate = browser.marker();
        browser.value(evaluate, value);
        browser.expire();
        assert_eq!(*browser.outcome(), Outcome::TooLarge);
    }
}

#[test]
fn a_lone_surrogate_in_a_page_does_not_lose_it() {
    let mut browser = Browser::first(URL);
    let evaluate = browser.marker();
    // JavaScript strings can hold half a surrogate pair, which is not Unicode.
    let reply = format!(
        r#"{{"id":{evaluate},"result":{{"result":{{"type":"object","value":{{"html":"a\ud800b"}}}}}}}}"#
    );
    browser.raw(reply.as_bytes());
    browser.expire();
    let Outcome::Page { html, .. } = browser.outcome() else {
        panic!("{:?}", browser.outcome());
    };
    assert!(html.starts_with('a') && html.ends_with('b'), "{html:?}");
    assert!(html.contains('\u{fffd}'), "{html:?}");
}

// -- limits

#[test]
fn the_tenth_document_ends_the_render_unsettled() {
    let mut browser = Browser::first(URL);
    for number in 2..10 {
        browser.arrive(&format!("L{number}"), URL);
        browser.load(&format!("L{number}"));
    }
    browser.undecided();
    browser.arrive("L10", URL);
    browser.undecided();
    assert_eq!(
        browser.last("Emulation.setVirtualTimePolicy").params,
        json!({"policy": "pause"})
    );
    browser.load("L10");
    browser.plain(json!({"html": "tenth"}));
    assert_eq!(*browser.outcome(), page(URL, "tenth", false));
}

/// Ten documents, of which only the first may leave a snapshot, and no load of the last.
fn never_still(first: Option<&str>) -> Browser {
    let mut browser = Browser::first(URL);
    if let Some(html) = first {
        browser.marked(html);
    }
    for number in 2..=10 {
        browser.arrive(&format!("L{number}"), "http://again.test/");
    }
    browser
}

#[test]
fn at_the_document_limit_the_last_snapshot_stands_in() {
    let mut browser = never_still(Some("first"));
    browser.tick(ms(1_999));
    browser.undecided();
    browser.tick(ms(2_000));
    assert_eq!(*browser.outcome(), page(URL, "first", false));
}

#[test]
fn a_page_that_never_stays_still_is_stuck_navigating() {
    let mut browser = never_still(None);
    browser.tick(ms(2_000));
    assert_eq!(*browser.outcome(), Outcome::Stuck(Stuck::Navigating));
}

#[test]
fn a_refusal_beyond_the_document_limit_still_wins() {
    let mut browser = never_still(Some("first"));
    browser.request("L11", "http://private.test/");
    browser.response("L11", "http://private.test/", 403, Some("PRIVATE_ADDRESS"));
    browser.commit("L11", "http://private.test/");
    assert_eq!(
        *browser.outcome(),
        Outcome::Refused(Refused::PrivateAddress)
    );
}

#[test]
fn twenty_dialogs_are_answered_and_the_next_ends_the_render() {
    for (snapshot, expected) in [
        (None, Outcome::Stuck(Stuck::Dialogs)),
        (Some("x"), page(URL, "x", false)),
    ] {
        let mut browser = Browser::first(URL);
        if let Some(html) = snapshot {
            browser.marked(html);
        }
        for number in 0..20 {
            let kind = ["alert", "confirm", "prompt", "beforeunload"][number % 4];
            browser.dialog(kind);
            let handled = browser.last("Page.handleJavaScriptDialog");
            assert_eq!(handled.params, json!({"accept": kind == "beforeunload"}));
            browser.reply(handled.id, json!({}));
        }
        browser.undecided();
        let sent = browser.sent.len();
        browser.dialog("alert");
        // The renderer is blocked: nothing more is asked of it.
        assert_eq!(browser.sent.len(), sent);
        assert_eq!(*browser.outcome(), expected);
    }
}

#[test]
fn popups_are_closed_and_our_own_page_is_not() {
    let mut browser = Browser::first(URL);
    let created = |browser: &mut Browser, target: &str, kind: &str| {
        browser.message(json!({"method": "Target.targetCreated",
            "params": {"targetInfo": {"targetId": target, "type": kind}}}));
    };
    created(&mut browser, "MAIN", "page");
    created(&mut browser, "WORKER", "service_worker");
    assert_eq!(browser.count("Target.closeTarget"), 0);
    created(&mut browser, "POPUP", "page");
    let close = browser.last("Target.closeTarget");
    assert_eq!(close.params, json!({"targetId": "POPUP"}));
    assert_eq!(close.session, None);
    // No answer is waited for.
    browser.marked("x");
    browser.tick(ms(3_000));
    browser.undecided();
}

#[test]
fn a_command_left_unanswered_means_the_browser_is_unresponsive() {
    // A dialog's command, with and without an earlier snapshot to fall back on.
    let mut browser = Browser::first(URL);
    browser.dialog("alert");
    browser.tick(ms(1_999));
    browser.undecided();
    browser.tick(ms(2_000));
    assert_eq!(*browser.outcome(), Outcome::Stuck(Stuck::Unresponsive));

    let mut browser = Browser::first(URL);
    browser.marked("x");
    browser.dialog("alert");
    browser.tick(ms(2_000));
    assert_eq!(*browser.outcome(), page(URL, "x", false));
}

/// A first page that has loaded, with neither its marker's world nor the grant
/// answered, as from a page whose scripts hold its thread.
fn loaded_and_silent() -> Browser {
    let mut browser = Browser::navigating(URL);
    browser.arrive("L1", URL);
    browser.navigate_reply(json!({"frameId": "MAIN", "loaderId": "L1"}));
    browser.load("L1");
    browser
}

#[test]
fn only_the_deadline_bounds_the_markers_world_and_the_grant() {
    // Busy for good: the plain snapshot gets no answer either.
    let mut browser = loaded_and_silent();
    for at in [2_000, 10_000, 24_999, 25_000, 25_999] {
        browser.tick(ms(at));
        browser.undecided();
    }
    assert_eq!(browser.count("Page.createIsolatedWorld"), 1);
    browser.tick(ms(26_000));
    assert_eq!(browser.count("Page.createIsolatedWorld"), 2);
    browser.tick(ms(27_999));
    browser.undecided();
    browser.tick(ms(28_000));
    assert_eq!(*browser.outcome(), Outcome::Stuck(Stuck::Unresponsive));

    // Free again at the deadline: the page is returned, but not as settled.
    let mut browser = loaded_and_silent();
    browser.tick(ms(25_000));
    browser.tick(ms(26_000));
    browser.plain(json!({"html": "late"}));
    assert_eq!(*browser.outcome(), page(URL, "late", false));

    // A followed page that stays silent leaves the earlier one, unsettled.
    let mut browser = Browser::first(URL);
    browser.marked("x");
    browser.arrive("L2", URL);
    browser.load("L2");
    for at in [2_000, 24_999, 25_000, 26_000, 27_999] {
        browser.tick(ms(at));
        browser.undecided();
    }
    browser.tick(ms(28_000));
    assert_eq!(*browser.outcome(), page(URL, "x", false));
}

#[test]
fn the_navigation_the_marker_and_setup_may_take_longer_than_a_command() {
    let mut browser = Browser::navigating(URL);
    // A slow site answers after the two seconds that other commands get.
    browser.request("L1", URL);
    browser.tick(ms(14_000));
    browser.undecided();
    browser.response("L1", URL, 200, None);
    browser.commit("L1", URL);
    browser.navigate_reply(json!({"frameId": "MAIN", "loaderId": "L1"}));
    browser.load("L1");
    browser.marker();
    let grant = browser.last("Emulation.setVirtualTimePolicy").id;
    browser.reply(grant, json!({}));
    browser.tick(ms(20_000));
    browser.undecided();

    let mut browser = Browser::new(URL);
    browser.tick(ms(0));
    browser.tick(ms(5_000));
    browser.undecided();
}

#[test]
fn a_grant_the_browser_rejects_ends_the_render() {
    let mut browser = Browser::navigating(URL);
    browser.arrive("L1", URL);
    browser.load("L1");
    let grant = browser.last("Emulation.setVirtualTimePolicy").id;
    browser.fail(grant);
    assert_eq!(*browser.outcome(), Outcome::Broken);
}

#[test]
fn a_first_page_with_a_document_but_no_load_goes_on_after_fifteen_seconds() {
    let mut browser = Browser::navigating(URL);
    browser.arrive("L1", URL);
    browser.navigate_reply(json!({"frameId": "MAIN", "loaderId": "L1"}));
    browser.lifecycle("L1", "DOMContentLoaded");
    browser.tick(ms(14_999));
    assert_eq!(browser.count("Emulation.setVirtualTimePolicy"), 0);
    browser.tick(ms(15_000));
    assert_eq!(browser.count("Emulation.setVirtualTimePolicy"), 1);
    browser.marker();
    // Its load, if it comes, is not collected again.
    browser.load("L1");
    assert_eq!(browser.count("Page.createIsolatedWorld"), 1);
}

#[test]
fn a_first_page_with_no_document_after_fifteen_seconds_is_a_timeout() {
    for committed in [false, true] {
        let mut browser = Browser::navigating(URL);
        if committed {
            browser.arrive("L1", URL);
        }
        browser.tick(ms(15_000));
        assert_eq!(*browser.outcome(), Outcome::TimedOut, "{committed}");
    }
}

#[test]
fn a_browser_that_never_finishes_setup_is_a_timeout() {
    let mut browser = Browser::new(URL);
    browser.tick(ms(0));
    browser.tick(ms(15_000));
    assert_eq!(*browser.outcome(), Outcome::TimedOut);
}

#[test]
fn at_the_deadline_a_loaded_page_with_no_snapshot_is_snapshotted() {
    let mut browser = Browser::first(URL);
    let grant = browser.last("Emulation.setVirtualTimePolicy").id;
    browser.reply(grant, json!({}));
    browser.marker();
    browser.tick(ms(25_000));
    browser.tick(ms(26_000));
    browser.plain(json!({"html": "late"}));
    assert_eq!(*browser.outcome(), page(URL, "late", false));
}

/// A page whose time has ended with no marker, so that a plain snapshot has been asked
/// for and its world made, as for a large page whose reply is still on its way.
fn awaiting_a_plain_value(mut browser: Browser) -> (Browser, u64) {
    let evaluate = browser.marker();
    browser.value(evaluate, json!({"missing": true}));
    browser.expire();
    let world = browser.last("Page.createIsolatedWorld");
    browser.reply(world.id, json!({"executionContextId": 9}));
    let value = browser.last("Runtime.evaluate").id;
    (browser, value)
}

#[test]
fn a_plain_snapshot_has_until_the_end_of_the_wrap_up() {
    let (mut browser, value) = awaiting_a_plain_value(Browser::first(URL));
    for at in [2_000, 10_000, 25_000, 27_999] {
        browser.tick(ms(at));
        browser.undecided();
    }
    browser.value(value, json!({"html": "slow"}));
    assert_eq!(*browser.outcome(), page(URL, "slow", false));

    // Before the deadline, a slow one is as settled as a quick one.
    let (mut browser, value) = awaiting_a_plain_value(Browser::first(URL));
    browser.tick(ms(20_000));
    browser.value(value, json!({"html": "slow"}));
    assert_eq!(*browser.outcome(), page(URL, "slow", true));

    // Its world may be as slow, and the two commands share the one end.
    let mut browser = Browser::first(URL);
    let evaluate = browser.marker();
    browser.value(evaluate, json!({"missing": true}));
    browser.expire();
    browser.tick(ms(27_999));
    browser.undecided();
    browser.tick(ms(28_000));
    assert_eq!(*browser.outcome(), Outcome::Stuck(Stuck::Unresponsive));
}

#[test]
fn a_plain_snapshot_with_no_value_by_the_end_is_not_a_success() {
    let (mut browser, _) = awaiting_a_plain_value(Browser::first(URL));
    browser.tick(ms(28_000));
    assert_eq!(*browser.outcome(), Outcome::Stuck(Stuck::Unresponsive));

    let mut browser = Browser::first(URL);
    browser.marked("x");
    browser.arrive("L2", URL);
    browser.load("L2");
    let (mut browser, _) = awaiting_a_plain_value(browser);
    browser.tick(ms(27_999));
    browser.undecided();
    browser.tick(ms(28_000));
    assert_eq!(*browser.outcome(), page(URL, "x", false));
}

#[test]
fn the_wrap_up_after_a_limit_ends_within_three_seconds() {
    let mut browser = Browser::first(URL);
    let grant = browser.last("Emulation.setVirtualTimePolicy").id;
    browser.reply(grant, json!({}));
    browser.marker();
    for at in [25_000, 26_000, 27_000, 28_000] {
        browser.tick(ms(at));
    }
    assert_eq!(*browser.outcome(), Outcome::Stuck(Stuck::Unresponsive));
}

#[test]
fn a_message_that_is_not_the_protocols_ends_the_render() {
    let mut browser = Browser::first(URL);
    browser.raw(b"not JSON");
    assert_eq!(*browser.outcome(), Outcome::Broken);
}

// -- recorded sequences, from headless shell 1255 against the prototypes' fake proxy

/// Feeds a recorded sequence to the machine. A recorded reply answers the machine's
/// command of the same method and turn. Returns the replies that found none.
fn replay(browser: &mut Browser, recording: &str) -> Vec<String> {
    let mut commands = std::collections::HashMap::new();
    let mut turns = std::collections::HashMap::new();
    // Setup's commands are not recorded, so the machine's own are counted past.
    for sent in &browser.sent {
        if sent.method != "Page.navigate" {
            *turns.entry(sent.method.clone()).or_insert(0usize) += 1;
        }
    }
    let mut unanswered = Vec::new();
    for line in recording.lines() {
        let mut entry: Value = serde_json::from_str(line).unwrap();
        if entry["dir"] == ">" {
            let method = entry["method"].as_str().unwrap().to_owned();
            let turn = turns.entry(method.clone()).or_insert(0);
            commands.insert(entry["id"].as_u64().unwrap(), (method, *turn));
            *turn += 1;
            continue;
        }
        if let Some(id) = entry["id"].as_u64() {
            let (method, turn) = commands[&id].clone();
            match browser.nth(&method, turn) {
                Some(sent) => entry["id"] = sent.id.into(),
                None => {
                    unanswered.push(method);
                    continue;
                }
            }
        }
        browser.message(entry);
    }
    unanswered
}

macro_rules! recorded {
    ($name:literal) => {
        include_str!(concat!("fixtures/", $name, ".jsonl"))
    };
}

/// The whole recording of a render that follows a page to another site, made with the final flow.
#[test]
fn the_recorded_cross_site_render_returns_the_followed_pages_marker_snapshot() {
    let mut browser =
        Browser::navigating("http://public.test:8000/fa?to=http://other.test:8000/cross");
    let unanswered = replay(&mut browser, recorded!("followed_cross_site"));
    let Outcome::Page {
        status,
        url,
        html,
        settled,
    } = browser.outcome()
    else {
        panic!("{:?}", browser.outcome());
    };
    assert_eq!(
        (*status, url.as_str(), *settled),
        (Some(200), "http://other.test:8000/cross", true)
    );
    // Taken ten seconds of page time after the followed page's load.
    assert!(html.contains(">{t8000}{t9900}</div>"), "{html}");
    assert!(!html.contains(">{t8000}{t9900}{t10100}"), "{html}");
    // Only the probe's own comparison at the end went unasked.
    assert_eq!(unanswered, ["Page.createIsolatedWorld", "Runtime.evaluate"]);
}

#[test]
fn recorded_refusals_and_failures_are_errors() {
    let tunnel = || Outcome::Tunnel("private.test:443".into());
    let private = || Outcome::Refused(Refused::PrivateAddress);
    for (name, recording, expected) in [
        ("first https", recorded!("first_https_refused"), tunnel()),
        ("first http", recorded!("first_http_refused"), private()),
        ("302 to https", recorded!("302_https_refused"), tunnel()),
        ("302 to http", recorded!("302_http_refused"), private()),
        (
            "script to https",
            recorded!("script_after_https_refused"),
            tunnel(),
        ),
        (
            "meta to http",
            recorded!("meta_after_http_refused"),
            private(),
        ),
        ("first 204", recorded!("204_first"), Outcome::Net(None)),
        (
            "first download",
            recorded!("download_first"),
            Outcome::Download,
        ),
        (
            "redirect loop",
            recorded!("redirect_loop"),
            Outcome::Net(Some("net::ERR_TOO_MANY_REDIRECTS".into())),
        ),
    ] {
        let mut browser = Browser::navigating(URL);
        replay(&mut browser, recording);
        assert_eq!(browser.render.outcome(), Some(&expected), "{name}");
    }
}

/// These recordings' own timing is not used: the marker and the expiry are made here,
/// after everything recorded.
#[test]
fn recorded_pages_that_stay_are_pages() {
    for (name, recording, url) in [
        (
            "late 204",
            recorded!("204_late"),
            "http://public.test:8000/script?ms=15000&to=http://public.test:8000/204",
        ),
        (
            "late download",
            recorded!("download_late"),
            "http://public.test:8000/script?ms=15000&to=http://public.test:8000/download",
        ),
        (
            "refused subresources",
            recorded!("subresources"),
            "http://public.test:8000/subres",
        ),
        (
            "history",
            recorded!("pushstate"),
            "http://public.test:8000/pushed/a#frag",
        ),
        (
            "popup",
            recorded!("popup"),
            "http://public.test:8000/popup?to=http://public.test:8000/dest",
        ),
    ] {
        let mut browser = Browser::navigating(URL);
        replay(&mut browser, recording);
        assert_eq!(browser.render.outcome(), None, "{name}");
        browser.marked("x");
        browser.expire();
        assert_eq!(*browser.outcome(), page(url, "x", true), "{name}");
        let closed = usize::from(name == "popup");
        assert_eq!(browser.count("Target.closeTarget"), closed, "{name}");
    }
}

#[test]
fn a_recorded_self_reload_ends_at_the_document_limit() {
    let mut browser = Browser::navigating(URL);
    replay(&mut browser, recorded!("selfreload"));
    browser.tick(ms(2_000));
    assert_eq!(*browser.outcome(), Outcome::Stuck(Stuck::Navigating));
}
