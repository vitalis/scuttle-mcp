//! The DevTools protocol client's logic: message framing, a queue bounded in bytes,
//! the closed set of commands, and the state machine that turns the browser's messages
//! into one outcome. It starts no process and reads no clock: its caller passes in
//! each message and the time since the render began, and writes out what it returns.
//!
//! The client is written by hand because it talks over a pipe: the crates that were
//! considered need a network debugging port.
//!
//! The browser shows hostile pages. What it reports is bounded here and kept in state
//! that does not grow with the number of events.

use std::{
    collections::VecDeque,
    io::{BufRead, ErrorKind},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use reqwest::Url;
use serde::{Deserialize, Deserializer, de};
use serde_json::{Value, json};

use crate::{
    MAX_BYTES,
    proxy::{MARK, Refused},
};

// ---------------------------------------------------------------------- framing

/// The longest message accepted. Chromium writes every UTF-16 unit outside ASCII as
/// the six bytes of `\uXXXX`, so text takes at most three bytes here for each of its
/// bytes in UTF-8, and this holds any page of `MAX_BYTES`. Most control characters
/// take six, so a page made mostly of those is too large well before that.
pub const MAX_MESSAGE_BYTES: usize = 3 * MAX_BYTES + 64 * 1024;

#[derive(Debug, PartialEq)]
pub enum ReadError {
    /// The message passed the cap. The stream cannot be used any further.
    TooLong,
    /// The stream ended inside a message.
    Unterminated,
    Failed(ErrorKind),
}

/// Reads one NUL-ended message, never holding more than `cap` bytes of it. `None` is
/// the end of the stream.
pub fn read_message(reader: &mut impl BufRead, cap: usize) -> Result<Option<Vec<u8>>, ReadError> {
    let mut message = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(ReadError::Failed(error.kind())),
        };
        if available.is_empty() {
            return match message.is_empty() {
                true => Ok(None),
                false => Err(ReadError::Unterminated),
            };
        }
        let end = available.iter().position(|byte| *byte == 0);
        let taken = end.unwrap_or(available.len());
        if taken > cap - message.len() {
            return Err(ReadError::TooLong);
        }
        message.extend_from_slice(&available[..taken]);
        reader.consume(taken + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(Some(message));
        }
    }
}

// ------------------------------------------------------------------------ queue

/// The queue's budget in bytes. It is below `MAX_MESSAGE_BYTES`: a longer message
/// enters only an empty queue, so only one such message is ever queued.
pub const QUEUE_BYTES: usize = 2 * MAX_BYTES + 64 * 1024;

/// Passes messages from the thread that reads them to the controller. The bound is in
/// bytes: a bound on their number would allow that many of the largest ones.
pub fn queue(budget: usize) -> (Sender, Receiver) {
    let shared = Arc::new(Shared {
        budget,
        state: Mutex::new(State {
            held: 0,
            messages: VecDeque::new(),
            sending: true,
            receiving: true,
        }),
        changed: Condvar::new(),
    });
    (Sender(shared.clone()), Receiver(shared))
}

struct Shared {
    budget: usize,
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    /// Bytes of the messages that are queued, or taken and not yet dropped.
    held: usize,
    messages: VecDeque<Vec<u8>>,
    sending: bool,
    receiving: bool,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state());
        self.changed.notify_all();
    }
}

pub struct Sender(Arc<Shared>);

pub struct Receiver(Arc<Shared>);

/// A message whose bytes stay counted until it is dropped.
pub struct Queued {
    message: Vec<u8>,
    shared: Arc<Shared>,
}

#[derive(Debug, PartialEq)]
pub enum Empty {
    TimedOut,
    Closed,
}

impl Sender {
    /// Waits for room. While it waits nothing is read, so the pipe fills and the
    /// browser waits too. `false` means that the controller has gone.
    pub fn send(&self, message: Vec<u8>) -> bool {
        let shared = &self.0;
        let full = |state: &mut State| {
            let over = state.held.saturating_add(message.len()) > shared.budget;
            state.receiving && state.held > 0 && over
        };
        let mut state = shared
            .changed
            .wait_while(shared.state(), full)
            .unwrap_or_else(PoisonError::into_inner);
        if !state.receiving {
            return false;
        }
        state.held = state.held.saturating_add(message.len());
        state.messages.push_back(message);
        drop(state);
        shared.changed.notify_all();
        true
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        self.0.change(|state| state.sending = false);
    }
}

impl Receiver {
    /// How many messages are waiting.
    pub fn len(&self) -> usize {
        self.0.state().messages.len()
    }

    pub fn recv_timeout(&self, time: Duration) -> Result<Queued, Empty> {
        let shared = &self.0;
        let waiting = |state: &mut State| state.sending && state.messages.is_empty();
        let (mut state, _) = shared
            .changed
            .wait_timeout_while(shared.state(), time, waiting)
            .unwrap_or_else(PoisonError::into_inner);
        match state.messages.pop_front() {
            Some(message) => Ok(Queued {
                message,
                shared: shared.clone(),
            }),
            None if state.sending => Err(Empty::TimedOut),
            None => Err(Empty::Closed),
        }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.0.change(|state| {
            state.receiving = false;
            state.messages.clear();
        });
    }
}

impl std::ops::Deref for Queued {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.message
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        let length = self.message.len();
        self.shared
            .change(|state| state.held = state.held.saturating_sub(length));
    }
}

// --------------------------------------------------------------------- commands

/// The isolated world that the marker script and its collection share.
const WORLD: &str = "scuttle-marker";

/// What `--dump-dom` prints. The length limit in each script is `MAX_BYTES`.
macro_rules! serialize {
    () => {
        r"(document.doctype?new XMLSerializer().serializeToString(document.doctype)+'\n':'')+(document.documentElement?document.documentElement.outerHTML:'')"
    };
}

/// Takes the copy ten seconds of page time from now, and gives it to `resolve`.
/// `AbortSignal.timeout` is a timer that a page's `clearTimeout` cannot cancel.
macro_rules! copy_later {
    () => {
        concat!(
            "AbortSignal.timeout(10000).addEventListener('abort',()=>{const s=",
            serialize!(),
            ";resolve(s.length>20000000?{length:s.length}:{html:s})})"
        )
    };
}

/// Runs in every new document before its own scripts, in a world that the page cannot
/// reach: ten seconds of page time after the main frame's `load`, it serializes the
/// document into a promise.
///
/// The shell runs it only once a document runs script. Where the first to run is the
/// handler of `load` in an attribute, `load` has already been sent, and the state then
/// is `complete`: the ten seconds start at once. They start only once.
const MARKER_SOURCE: &str = concat!(
    "(()=>{if(window!==window.top)return;let resolve,armed=false;",
    "globalThis.__scuttleSnapshot=new Promise(r=>resolve=r);",
    "const arm=()=>{if(armed)return;armed=true;",
    copy_later!(),
    "};if(document.readyState==='complete')arm();",
    "addEventListener('load',e=>{if(!e.isTrusted||e.target!==document)return;arm()},",
    "{capture:true})})()",
);

/// Collects the installed script's copy. In a document that has run no script, there
/// is none, and the ten seconds start here, at its `load`. Page time may be running by
/// then: if it ends before they start, they never do, and the copy is the plain snapshot,
/// which for a document that runs no script differs in nothing a script could change.
const COLLECT_MARKER: &str = concat!(
    "globalThis.__scuttleSnapshot||(globalThis.__scuttleSnapshot=new Promise(resolve=>",
    copy_later!(),
    "))",
);

const SNAPSHOT: &str = concat!(
    "(()=>{const s=",
    serialize!(),
    ";return s.length>20000000?{length:s.length}:{html:s}})()",
);

/// The only JavaScript the client evaluates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Expression {
    /// Waits for the marker's promise.
    Marker,
    /// Serializes the document now.
    Snapshot,
}

/// Every command the client can send. No other can be expressed.
#[derive(Debug, PartialEq)]
pub enum Command<'a> {
    GetTargets,
    AttachToTarget {
        target: &'a str,
    },
    DiscoverTargets,
    CloseTarget {
        target: &'a str,
    },
    DenyDownloads,
    EnablePage,
    GetFrameTree,
    EnableLifecycleEvents,
    EnableNetwork,
    BypassServiceWorker,
    AddMarker,
    Navigate {
        url: &'a str,
    },
    HandleDialog {
        accept: bool,
    },
    CreateIsolatedWorld {
        frame: &'a str,
        marker: bool,
    },
    Evaluate {
        context: u64,
        expression: Expression,
    },
    GrantVirtualTime,
    PauseVirtualTime,
}

impl Command<'_> {
    pub fn method(&self) -> &'static str {
        match self {
            Command::GetTargets => "Target.getTargets",
            Command::AttachToTarget { .. } => "Target.attachToTarget",
            Command::DiscoverTargets => "Target.setDiscoverTargets",
            Command::CloseTarget { .. } => "Target.closeTarget",
            Command::DenyDownloads => "Browser.setDownloadBehavior",
            Command::EnablePage => "Page.enable",
            Command::GetFrameTree => "Page.getFrameTree",
            Command::EnableLifecycleEvents => "Page.setLifecycleEventsEnabled",
            Command::EnableNetwork => "Network.enable",
            Command::BypassServiceWorker => "Network.setBypassServiceWorker",
            Command::AddMarker => "Page.addScriptToEvaluateOnNewDocument",
            Command::Navigate { .. } => "Page.navigate",
            Command::HandleDialog { .. } => "Page.handleJavaScriptDialog",
            Command::CreateIsolatedWorld { .. } => "Page.createIsolatedWorld",
            Command::Evaluate { .. } => "Runtime.evaluate",
            Command::GrantVirtualTime | Command::PauseVirtualTime => {
                "Emulation.setVirtualTimePolicy"
            }
        }
    }

    pub fn params(&self) -> Value {
        match *self {
            Command::GetTargets | Command::EnablePage | Command::GetFrameTree => json!({}),
            Command::AttachToTarget { target } => json!({"targetId": target, "flatten": true}),
            Command::DiscoverTargets => json!({"discover": true}),
            Command::CloseTarget { target } => json!({"targetId": target}),
            Command::DenyDownloads => json!({"behavior": "deny"}),
            Command::EnableLifecycleEvents => json!({"enabled": true}),
            // Bodies are never read.
            Command::EnableNetwork => {
                json!({"maxTotalBufferSize": 65536, "maxResourceBufferSize": 16384})
            }
            // So that no worker answers for the page, or marks its reply.
            Command::BypassServiceWorker => json!({"bypass": true}),
            Command::AddMarker => json!({"source": MARKER_SOURCE, "worldName": WORLD}),
            Command::Navigate { url } => json!({"url": url}),
            Command::HandleDialog { accept } => json!({"accept": accept}),
            Command::CreateIsolatedWorld {
                frame,
                marker: true,
            } => json!({"frameId": frame, "worldName": WORLD}),
            Command::CreateIsolatedWorld { frame, .. } => json!({"frameId": frame}),
            Command::Evaluate {
                context,
                expression: Expression::Marker,
            } => json!({"contextId": context, "expression": COLLECT_MARKER,
                        "awaitPromise": true, "returnByValue": true}),
            Command::Evaluate { context, .. } => {
                json!({"contextId": context, "expression": SNAPSHOT, "returnByValue": true})
            }
            Command::GrantVirtualTime => {
                json!({"policy": "pauseIfNetworkFetchesPending", "budget": GRANT_MS,
                       "maxVirtualTimeTaskStarvationCount": 9999})
            }
            Command::PauseVirtualTime => json!({"policy": "pause"}),
        }
    }

    /// Whether it goes to the browser, not to the page's session.
    fn for_browser(&self) -> bool {
        let method = self.method();
        method.starts_with("Target.") || method.starts_with("Browser.")
    }
}

// --------------------------------------------------------------------- messages

/// What is read of every message. The rest is parsed only if it is wanted.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Head {
    id: Option<u64>,
    method: Option<String>,
    session_id: Option<String>,
    error: Option<de::IgnoredAny>,
}

#[derive(Deserialize)]
struct Params<T> {
    params: T,
}

#[derive(Deserialize)]
struct Reply<T> {
    result: T,
}

fn params<T: de::DeserializeOwned>(message: &[u8]) -> Option<T> {
    let parsed = serde_json::from_slice::<Params<T>>(message);
    parsed.ok().map(|message| message.params)
}

fn result<T: de::DeserializeOwned>(message: &[u8]) -> Option<T> {
    let parsed = serde_json::from_slice::<Reply<T>>(message);
    parsed.ok().map(|message| message.result)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InFrame {
    frame_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    target_id: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Targets {
    target_infos: Vec<Target>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetCreated {
    target_info: Target,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attached {
    session_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrameTree {
    frame_tree: FrameBranch,
}

#[derive(Deserialize)]
struct FrameBranch {
    frame: FrameId,
}

#[derive(Deserialize)]
struct FrameId {
    id: String,
}

#[derive(Deserialize)]
struct Navigated {
    frame: Frame,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Frame {
    id: String,
    parent_id: Option<String>,
    loader_id: String,
    url: String,
    url_fragment: Option<String>,
    unreachable_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Requested {
    disposition: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Started {
    loader_id: String,
    navigation_type: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocumentEvent {
    request_id: String,
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct RequestSent {
    request: Request,
}

#[derive(Deserialize)]
struct Request {
    url: String,
}

#[derive(Deserialize)]
struct Received {
    response: Response,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    status: u16,
    headers: Headers,
    #[serde(default)]
    from_service_worker: bool,
}

/// Of a response's headers, only the proxy's mark is kept. The proxy writes it in
/// lower case, and Chromium keeps the case it was sent in.
#[derive(Deserialize)]
struct Headers {
    #[serde(rename = "scuttle-refused")]
    mark: Option<String>,
}

const _: () = assert!(matches!(MARK.as_bytes(), b"scuttle-refused"));

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadingFailed {
    request_id: String,
    error_text: String,
    #[serde(default)]
    canceled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Lifecycle {
    loader_id: String,
    name: String,
}

#[derive(Deserialize)]
struct WithinDocument {
    url: String,
}

#[derive(Deserialize)]
struct Dialog {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NavigateResult {
    error_text: Option<String>,
    #[serde(default)]
    is_download: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct World {
    execution_context_id: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Evaluated {
    result: RemoteObject,
    exception_details: Option<de::IgnoredAny>,
}

#[derive(Deserialize)]
struct RemoteObject {
    value: Option<Serialized>,
}

/// What both snapshot expressions evaluate to.
#[derive(Deserialize)]
struct Serialized {
    html: Option<Lossy>,
    /// Given in place of a page that is too long.
    length: Option<u64>,
}

/// A string from JavaScript, which can hold half of a surrogate pair. Reading it as
/// text would fail the whole message, so each such half is replaced, by up to three
/// replacement characters: nine bytes in place of three. `None` is a string of more
/// than `MAX_BYTES` before that, which is too long for a page and is not copied.
struct Lossy(Option<String>);

impl<'de> Deserialize<'de> for Lossy {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Bytes;
        impl de::Visitor<'_> for Bytes {
            type Value = Lossy;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a string")
            }

            fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<Lossy, E> {
                if bytes.len() > MAX_BYTES {
                    return Ok(Lossy(None));
                }
                Ok(Lossy(Some(match std::str::from_utf8(bytes) {
                    Ok(text) => text.to_owned(),
                    Err(_) => String::from_utf8_lossy(bytes).into_owned(),
                })))
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Lossy, E> {
                Ok(Lossy((text.len() <= MAX_BYTES).then(|| text.to_owned())))
            }
        }
        deserializer.deserialize_bytes(Bytes)
    }
}

// ---------------------------------------------------------------------- outcome

/// Why a render that reached a limit has no page to return.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stuck {
    /// It kept loading new documents.
    Navigating,
    Dialogs,
    Unresponsive,
}

/// What a render came to. No URL in it has credentials.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Page {
        /// `None` for a document that no response made, such as `about:blank`.
        status: Option<u16>,
        url: String,
        html: String,
        /// `false` if a limit ended the render while the page was still moving.
        settled: bool,
    },
    Refused(Refused),
    /// The host and port of a tunnel that the proxy did not open. Its record of
    /// refusals says why.
    Tunnel(String),
    /// Chromium's name for the error, if it gave one.
    Net(Option<String>),
    Download,
    TooLarge,
    TimedOut,
    Stuck(Stuck),
    /// The browser did not speak the protocol as expected.
    Broken,
}

const TUNNEL_FAILED: &str = "net::ERR_TUNNEL_CONNECTION_FAILED";
const ABORTED: &str = "net::ERR_ABORTED";

/// An error page's outcome. The error's name is repeated only if it has the shape of
/// Chromium's own names.
fn failed_load(error: Option<&str>) -> Outcome {
    let known = error.filter(|error| {
        error.len() <= 100
            && error.strip_prefix("net::ERR_").is_some_and(|name| {
                name.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            })
    });
    Outcome::Net(known.map(str::to_owned))
}

fn failed_tunnel(url: &str) -> Option<Outcome> {
    let url = Url::parse(url).ok()?;
    let (host, port) = (url.host_str()?, url.port_or_known_default()?);
    Some(Outcome::Tunnel(format!("{host}:{port}")))
}

/// `url` without its user name and password, or nothing if they cannot be removed.
fn redact(url: String) -> String {
    let Ok(mut parsed) = Url::parse(&url) else {
        return String::new();
    };
    if parsed.username().is_empty() && parsed.password().is_none() {
        return url;
    }
    match (parsed.set_username(""), parsed.set_password(None)) {
        (Ok(()), Ok(())) => parsed.into(),
        _ => String::new(),
    }
}

// ----------------------------------------------------------------- state machine

/// Page time, granted once. A second grant would not replace the first, and an expiry
/// does not say which grant it ends. The browser starts it again for each document.
const GRANT_MS: u32 = 30_000;
/// How long most commands may go unanswered.
const COMMAND_TIME: Duration = Duration::from_secs(2);
/// When the wrap-up ends, which is when a plain snapshot, world and value together,
/// must have come. A large page can take seconds to be copied and sent, and a busy one
/// to answer, so it has no shorter limit. The supervisor's own deadline is 2 s later.
const WRAP_UP_END: Duration = DEADLINE.saturating_add(Duration::from_secs(3));
/// When a first page that has not loaded is used as it is, or given up.
const LOAD_CUTOFF: Duration = Duration::from_secs(15);
/// When all waiting for the page ends. What follows takes at most three seconds.
const DEADLINE: Duration = Duration::from_secs(25);
/// How long after the grant ends, or at a limit, the marker and a navigation that was
/// only asked for are waited for.
const GRACE: Duration = Duration::from_secs(1);
/// How long the last document allowed is given to load.
const LAST_LOAD_TIME: Duration = Duration::from_secs(2);
const MAX_DOCUMENTS: usize = 10;
const MAX_DIALOGS: usize = 20;

/// The commands sent one after another before the navigation.
#[derive(Clone, Copy)]
enum Setup {
    Targets,
    Attach,
    Discover,
    Downloads,
    Page,
    FrameTree,
    Lifecycle,
    Network,
    Bypass,
    Marker,
}

/// What an awaited reply is for. A number is that of a document.
enum Purpose {
    Setup(Setup),
    Navigate,
    Dialog,
    Grant,
    MarkerWorld(usize),
    MarkerValue {
        document: usize,
        status: Option<u16>,
        url: String,
    },
    PlainWorld(usize),
    PlainValue(usize),
}

struct Awaited {
    id: u64,
    purpose: Purpose,
    /// `None` for what may rightly take long: setup of a starting browser and the
    /// navigation, which the load cutoff bounds, and the marker's promise.
    due: Option<Duration>,
}

/// A navigation of the main frame that has not committed, failed or been cancelled.
#[derive(Default)]
struct Pending {
    /// Also the ID of its document request. `None` while it has only been asked for.
    loader: Option<String>,
    /// The URL of the latest hop, and what is known of that hop alone.
    url: Option<String>,
    status: Option<u16>,
    refused: Option<Refused>,
    error: Option<String>,
}

impl Pending {
    /// What this navigation has already come to, if it ends the render.
    fn verdict(&self) -> Option<Outcome> {
        if let Some(refused) = self.refused {
            return Some(Outcome::Refused(refused));
        }
        if self.error.as_deref() != Some(TUNNEL_FAILED) {
            return None;
        }
        failed_tunnel(self.url.as_deref()?)
    }
}

/// The main frame's committed document.
struct Document {
    number: usize,
    loader: String,
    url: String,
    status: Option<u16>,
    dom_ready: bool,
    loaded: bool,
}

enum Content {
    Html(String),
    TooLarge,
}

/// A serialized document. Only the latest is kept.
struct Snapshot {
    document: usize,
    status: Option<u16>,
    url: String,
    content: Content,
}

#[derive(Clone, Copy, PartialEq)]
enum Limit {
    /// The one grant of page time ran out.
    Expiry,
    Deadline,
    Documents,
    Dialogs,
    Unresponsive,
}

/// Page time has stopped, and what to return is being settled.
struct Ending {
    limit: Limit,
    since: Duration,
    /// The document that was current when it began.
    document: usize,
    /// The document that a plain snapshot was last asked of.
    asked: Option<usize>,
    /// Whether that snapshot could not be had.
    unavailable: bool,
}

/// One render of one page.
pub struct Render {
    /// The caller's URL: the one URL the client ever navigates to.
    url: String,
    now: Duration,
    out: Vec<Vec<u8>>,
    last_id: u64,
    awaited: Vec<Awaited>,
    ask_for_targets: bool,
    target: String,
    session: Option<String>,
    main_frame: String,
    pending: Option<Pending>,
    document: Option<Document>,
    documents: usize,
    snapshot: Option<Snapshot>,
    granted: bool,
    dialogs: usize,
    ending: Option<Ending>,
    outcome: Option<Outcome>,
}

impl Render {
    pub fn new(url: String) -> Self {
        let mut render = Render {
            url,
            now: Duration::ZERO,
            out: Vec::new(),
            last_id: 0,
            awaited: Vec::new(),
            ask_for_targets: false,
            target: String::new(),
            session: None,
            main_frame: String::new(),
            pending: None,
            document: None,
            documents: 0,
            snapshot: None,
            granted: false,
            dialogs: 0,
            ending: None,
            outcome: None,
        };
        render.set_up(Setup::Targets);
        render
    }

    /// The messages to write to the browser, in order, each ending with its NUL.
    pub fn take_output(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.out)
    }

    /// Once there is one, the render is over and the browser can be stopped.
    pub fn outcome(&self) -> Option<&Outcome> {
        self.outcome.as_ref()
    }

    /// The browser's messages have ended, or no more can be sent to it. A refusal
    /// already answered to the pending navigation is still the outcome; a page kept
    /// from before is not, as after any other failure of the browser.
    pub fn closed(&mut self) {
        if self.outcome.is_none() {
            self.conclude(Outcome::Broken);
        }
    }

    /// The browser sent a message over the cap. The stream cannot be read further.
    pub fn too_long(&mut self) {
        if self.outcome.is_none() {
            self.conclude(Outcome::TooLarge);
        }
    }

    /// Takes one message from the browser, without its NUL. `now` is the time since
    /// the render began.
    pub fn receive(&mut self, now: Duration, message: &[u8]) {
        self.now = now;
        if self.outcome.is_some() {
            return;
        }
        let Ok(head) = serde_json::from_slice::<Head>(message) else {
            return self.finish(Outcome::Broken);
        };
        if let Some(id) = head.id {
            if let Some(at) = self.awaited.iter().position(|awaited| awaited.id == id) {
                let awaited = self.awaited.swap_remove(at);
                self.replied(awaited, head.error.is_some(), message);
            }
        } else if let Some(method) = head.method {
            if method == "Target.targetCreated" {
                self.target_created(message);
            } else if head.session_id.is_some() && head.session_id == self.session {
                self.event(&method, message);
            }
        }
        self.advance();
    }

    /// Acts on the passing of time. To be called often, whether or not anything came.
    pub fn tick(&mut self, now: Duration) {
        self.now = now;
        if self.outcome.is_some() {
            return;
        }
        if std::mem::take(&mut self.ask_for_targets) {
            self.set_up(Setup::Targets);
        }
        let overdue = |awaited: &Awaited| awaited.due.is_some_and(|due| now >= due);
        if let Some(ending) = &mut self.ending {
            let document = self.document.as_ref().map(|document| document.number);
            for awaited in self.awaited.iter().filter(|awaited| overdue(awaited)) {
                if let Purpose::PlainWorld(asked) | Purpose::PlainValue(asked) = awaited.purpose {
                    ending.unavailable |= Some(asked) == document;
                }
            }
            self.awaited.retain(|awaited| !overdue(awaited));
        } else if now >= DEADLINE {
            self.end(Limit::Deadline);
        } else if !self.granted && now >= LOAD_CUTOFF {
            self.load_cutoff();
        } else if self.awaited.iter().any(overdue) {
            self.end(Limit::Unresponsive);
        }
        self.advance();
    }

    fn send(&mut self, command: Command) -> u64 {
        self.last_id += 1;
        let mut message = json!({"id": self.last_id, "method": command.method(),
                                 "params": command.params()});
        if let Some(session) = self.session.as_ref().filter(|_| !command.for_browser()) {
            message["sessionId"] = session.as_str().into();
        }
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        self.out.push(bytes);
        self.last_id
    }

    /// Sends a command whose reply matters.
    fn ask(&mut self, command: Command, purpose: Purpose, due: Option<Duration>) {
        let id = self.send(command);
        self.awaited.push(Awaited { id, purpose, due });
    }

    fn soon(&self) -> Option<Duration> {
        Some(self.now + COMMAND_TIME)
    }

    fn set_up(&mut self, step: Setup) {
        let target = self.target.clone();
        let command = match step {
            Setup::Targets => Command::GetTargets,
            Setup::Attach => Command::AttachToTarget { target: &target },
            Setup::Discover => Command::DiscoverTargets,
            Setup::Downloads => Command::DenyDownloads,
            Setup::Page => Command::EnablePage,
            Setup::FrameTree => Command::GetFrameTree,
            Setup::Lifecycle => Command::EnableLifecycleEvents,
            Setup::Network => Command::EnableNetwork,
            Setup::Bypass => Command::BypassServiceWorker,
            Setup::Marker => Command::AddMarker,
        };
        self.ask(command, Purpose::Setup(step), None);
    }

    /// Takes the reply to a setup command and sends the next one. `None` means that
    /// setup cannot go on.
    fn set_up_replied(&mut self, step: Setup, message: &[u8]) -> Option<()> {
        let next = match step {
            Setup::Targets => {
                let targets = result::<Targets>(message)?.target_infos;
                let Some(page) = targets.into_iter().find(|t| t.kind == "page") else {
                    // A browser that is starting may not have its page yet.
                    self.ask_for_targets = true;
                    return Some(());
                };
                self.target = page.target_id;
                Setup::Attach
            }
            Setup::Attach => {
                self.session = Some(result::<Attached>(message)?.session_id);
                Setup::Discover
            }
            Setup::Discover => Setup::Downloads,
            Setup::Downloads => Setup::Page,
            Setup::Page => Setup::FrameTree,
            Setup::FrameTree => {
                // Asked before navigating: events for the navigation come before its
                // reply. The frame keeps this ID from one document to the next.
                self.main_frame = result::<FrameTree>(message)?.frame_tree.frame.id;
                Setup::Lifecycle
            }
            Setup::Lifecycle => Setup::Network,
            Setup::Network => Setup::Bypass,
            Setup::Bypass => Setup::Marker,
            Setup::Marker => {
                let url = self.url.clone();
                self.ask(Command::Navigate { url: &url }, Purpose::Navigate, None);
                return Some(());
            }
        };
        self.set_up(next);
        Some(())
    }

    fn replied(&mut self, awaited: Awaited, error: bool, message: &[u8]) {
        match awaited.purpose {
            Purpose::Setup(step) => {
                if error || self.set_up_replied(step, message).is_none() {
                    self.finish(Outcome::Broken);
                }
            }
            Purpose::Navigate if error => self.finish(Outcome::Net(None)),
            Purpose::Navigate => self.navigation_replied(message),
            Purpose::Grant if error => self.finish(Outcome::Broken),
            // A dialog may have closed by itself.
            Purpose::Grant | Purpose::Dialog => {}
            Purpose::MarkerWorld(number) => {
                // An error means that the document has gone.
                let world = result::<World>(message).filter(|_| !error);
                let current = self.document.as_ref().filter(|d| d.number == number);
                let (Some(world), Some(document)) = (world, current) else {
                    return;
                };
                let purpose = Purpose::MarkerValue {
                    document: number,
                    status: document.status,
                    url: document.url.clone(),
                };
                let command = Command::Evaluate {
                    context: world.execution_context_id,
                    expression: Expression::Marker,
                };
                self.ask(command, purpose, None);
            }
            Purpose::MarkerValue {
                document,
                status,
                url,
            } => {
                if let Some(content) = content(message).filter(|_| !error) {
                    self.keep(Snapshot {
                        document,
                        status,
                        url,
                        content,
                    });
                }
            }
            Purpose::PlainWorld(number) => match result::<World>(message).filter(|_| !error) {
                Some(world) => {
                    let command = Command::Evaluate {
                        context: world.execution_context_id,
                        expression: Expression::Snapshot,
                    };
                    // Both commands share one time limit.
                    self.ask(command, Purpose::PlainValue(number), awaited.due);
                }
                None => self.no_plain_snapshot(number),
            },
            Purpose::PlainValue(number) => {
                let current = self.document.as_ref().filter(|d| d.number == number);
                let (Some(content), Some(document)) =
                    (content(message).filter(|_| !error), current)
                else {
                    return self.no_plain_snapshot(number);
                };
                self.keep(Snapshot {
                    document: number,
                    status: document.status,
                    url: document.url.clone(),
                    content,
                });
            }
        }
    }

    /// Only a failed navigation's reply says anything that its events do not. It can
    /// come before the error page commits, so that is not waited for.
    fn navigation_replied(&mut self, message: &[u8]) {
        let Some(reply) = result::<NavigateResult>(message) else {
            return self.finish(Outcome::Broken);
        };
        if reply.is_download {
            return self.finish(Outcome::Download);
        }
        let Some(error) = reply.error_text.filter(|error| !error.is_empty()) else {
            return;
        };
        let pending = self.pending.take();
        let refused = pending.as_ref().and_then(|pending| pending.refused);
        let tunnel = || {
            let url = pending.as_ref()?.url.as_deref()?;
            failed_tunnel(url).filter(|_| error == TUNNEL_FAILED)
        };
        let outcome = match refused {
            Some(refused) => Outcome::Refused(refused),
            None if error == ABORTED => Outcome::Net(None),
            None => tunnel().unwrap_or_else(|| failed_load(Some(&error))),
        };
        self.finish(outcome);
    }

    fn target_created(&mut self, message: &[u8]) {
        let Some(created) = params::<TargetCreated>(message) else {
            return;
        };
        let target = created.target_info;
        // The browser is to block new windows itself; this closes one that it did not.
        if target.kind == "page" && target.target_id != self.target {
            let target = &target.target_id;
            self.send(Command::CloseTarget { target });
        }
    }

    fn event(&mut self, method: &str, message: &[u8]) {
        // Whether the event names the main frame. Nothing else is read of another's.
        let main = || params::<InFrame>(message).is_some_and(|p| p.frame_id == self.main_frame);
        match method {
            "Page.frameRequestedNavigation" if main() => {
                let current = |p: Requested| p.disposition == "currentTab";
                if params::<Requested>(message).is_some_and(current) {
                    self.pending.get_or_insert_default();
                }
            }
            "Page.frameStartedNavigating" if main() => self.navigation_started(message),
            "Network.requestWillBeSent" if main() => self.request_sent(message),
            "Network.responseReceived" if main() => self.response_received(message),
            // It names no frame, only the request.
            "Network.loadingFailed" => self.loading_failed(message),
            "Page.frameNavigated" => self.committed(message),
            "Page.lifecycleEvent" if main() => self.lifecycle(message),
            "Page.navigatedWithinDocument" if main() => self.moved_within_document(message),
            "Page.javascriptDialogOpening" => self.dialog_opened(message),
            "Emulation.virtualTimeBudgetExpired" if self.granted && self.ending.is_none() => {
                self.end(Limit::Expiry);
            }
            _ => {}
        }
    }

    fn navigation_started(&mut self, message: &[u8]) {
        let Some(started) = params::<Started>(message) else {
            return;
        };
        let kind = started.navigation_type.as_str();
        if kind == "sameDocument" || kind == "historySameDocument" {
            return;
        }
        self.navigation(started.loader_id);
    }

    /// The pending navigation known by `loader`. Any other is replaced.
    fn navigation(&mut self, loader: String) -> &mut Pending {
        let other = |pending: &mut Pending| {
            pending
                .loader
                .as_ref()
                .is_some_and(|known| *known != loader)
        };
        drop(self.pending.take_if(other));
        let pending = self.pending.get_or_insert_default();
        pending.loader = Some(loader);
        pending
    }

    /// The document request of the pending navigation, if `id` is its ID.
    fn pending_request(&mut self, id: &str) -> Option<&mut Pending> {
        let pending = self.pending.as_mut()?;
        (pending.loader.as_deref() == Some(id)).then_some(pending)
    }

    fn request_sent(&mut self, message: &[u8]) {
        let Some(event) = params::<DocumentEvent>(message) else {
            return;
        };
        if event.kind.as_deref() != Some("Document") {
            return;
        }
        let Some(sent) = params::<RequestSent>(message) else {
            return;
        };
        let pending = self.navigation(event.request_id);
        // A new hop: whatever became of the one before is no longer the navigation's.
        *pending = Pending {
            loader: pending.loader.take(),
            url: Some(sent.request.url),
            ..Pending::default()
        };
    }

    fn response_received(&mut self, message: &[u8]) {
        let Some(event) = params::<DocumentEvent>(message) else {
            return;
        };
        if event.kind.as_deref() != Some("Document") {
            return;
        }
        let Some(Received { response }) = params::<Received>(message) else {
            return;
        };
        if let Some(pending) = self.pending_request(&event.request_id) {
            pending.status = Some(response.status);
            pending.error = None;
            let mark = response
                .headers
                .mark
                .filter(|_| !response.from_service_worker);
            pending.refused = mark.as_deref().and_then(Refused::from_name);
        }
    }

    fn loading_failed(&mut self, message: &[u8]) {
        let Some(failed) = params::<LoadingFailed>(message) else {
            return;
        };
        let Some(pending) = self.pending_request(&failed.request_id) else {
            return;
        };
        if failed.canceled || failed.error_text == ABORTED {
            // A download, a 204 or a replaced navigation: no document comes of it.
            self.pending = None;
        } else {
            pending.error = Some(failed.error_text);
        }
    }

    fn committed(&mut self, message: &[u8]) {
        let Some(Navigated { frame }) = params::<Navigated>(message) else {
            return;
        };
        if frame.id != self.main_frame || frame.parent_id.is_some() {
            return;
        }
        let ours = |pending: &mut Pending| {
            pending
                .loader
                .as_ref()
                .is_none_or(|known| *known == frame.loader_id)
        };
        let navigation = self.pending.take_if(ours).unwrap_or_default();
        // A refusal commits the proxy's reply or an error page. Neither runs a script,
        // so nothing can lead away from it.
        if let Some(refused) = navigation.refused {
            return self.finish(Outcome::Refused(refused));
        }
        if let Some(unreachable) = frame.unreachable_url {
            let error = navigation.error.as_deref();
            let tunnel = failed_tunnel(&unreachable).filter(|_| error == Some(TUNNEL_FAILED));
            return self.finish(tunnel.unwrap_or_else(|| failed_load(error)));
        }
        let url = frame.url + frame.url_fragment.as_deref().unwrap_or_default();
        self.documents += 1;
        self.document = Some(Document {
            number: self.documents,
            loader: frame.loader_id,
            url: redact(url),
            status: navigation.status,
            dom_ready: false,
            loaded: false,
        });
        if self.documents == MAX_DOCUMENTS && self.ending.is_none() {
            self.end(Limit::Documents);
        }
    }

    fn lifecycle(&mut self, message: &[u8]) {
        let Some(event) = params::<Lifecycle>(message) else {
            return;
        };
        let current = self.document.as_mut();
        let Some(document) = current.filter(|d| d.loader == event.loader_id) else {
            return;
        };
        match event.name.as_str() {
            "DOMContentLoaded" => document.dom_ready = true,
            "load" if !document.loaded => {
                document.loaded = true;
                // After a limit, a plain snapshot is taken in place of the marker's.
                if self.ending.is_none() {
                    self.collect_marker();
                }
            }
            _ => {}
        }
    }

    /// Asks for the current document's marker snapshot, and grants page time if this
    /// is the first.
    fn collect_marker(&mut self) {
        let Some(number) = self.document.as_ref().map(|d| d.number) else {
            return;
        };
        let frame = self.main_frame.clone();
        let command = Command::CreateIsolatedWorld {
            frame: &frame,
            marker: true,
        };
        // Neither this nor the grant has a reply limit of its own: they are sent as the
        // page loads, when its own scripts may hold its thread for seconds. The deadline
        // bounds the wait.
        self.ask(command, Purpose::MarkerWorld(number), None);
        if !std::mem::replace(&mut self.granted, true) {
            self.ask(Command::GrantVirtualTime, Purpose::Grant, None);
        }
    }

    fn load_cutoff(&mut self) {
        match &mut self.document {
            // As `--dump-dom` does, go on with a document that has not finished.
            Some(document) if document.dom_ready => {
                document.loaded = true;
                self.collect_marker();
            }
            _ => self.conclude(Outcome::TimedOut),
        }
    }

    fn moved_within_document(&mut self, message: &[u8]) {
        let Some(event) = params::<WithinDocument>(message) else {
            return;
        };
        let Some(document) = &mut self.document else {
            return;
        };
        document.url = redact(event.url);
        for awaited in &mut self.awaited {
            if let Purpose::MarkerValue {
                document: number,
                url,
                ..
            } = &mut awaited.purpose
                && *number == document.number
            {
                url.clone_from(&document.url);
            }
        }
    }

    fn dialog_opened(&mut self, message: &[u8]) {
        let Some(dialog) = params::<Dialog>(message) else {
            return;
        };
        self.dialogs += 1;
        if self.dialogs > MAX_DIALOGS {
            // Left open: it blocks the renderer, and the browser is stopped next.
            match &mut self.ending {
                Some(ending) => ending.limit = Limit::Dialogs,
                None => self.end(Limit::Dialogs),
            }
            return;
        }
        let command = Command::HandleDialog {
            accept: dialog.kind == "beforeunload",
        };
        self.ask(command, Purpose::Dialog, self.soon());
    }

    fn keep(&mut self, snapshot: Snapshot) {
        let newest = |kept: &Snapshot| kept.document <= snapshot.document;
        if self.snapshot.as_ref().is_none_or(newest) {
            self.snapshot = Some(snapshot);
        }
    }

    fn no_plain_snapshot(&mut self, number: usize) {
        // Not if another document has since replaced the one asked.
        let current = self.document.as_ref().is_some_and(|d| d.number == number);
        if let Some(ending) = &mut self.ending {
            ending.unavailable |= current;
        }
    }

    fn end(&mut self, limit: Limit) {
        // With the last dialog open, nothing more is asked of the browser.
        if limit != Limit::Dialogs && self.granted {
            self.send(Command::PauseVirtualTime);
        }
        self.ending = Some(Ending {
            limit,
            since: self.now,
            document: self.documents,
            asked: None,
            unavailable: false,
        });
    }

    /// Finishes an ending as soon as it can be.
    fn advance(&mut self) {
        let now = self.now;
        if self.outcome.is_some() {
            return;
        }
        let Some(ending) = &mut self.ending else {
            return;
        };
        // What was still awaited when the grant ran out is waited for until here.
        if ending.limit == Limit::Expiry && now >= DEADLINE {
            ending.limit = Limit::Deadline;
            ending.since = now;
        }
        let (limit, since, asked) = (ending.limit, ending.since, ending.asked);
        let settled_so_far = limit == Limit::Expiry && ending.document == self.documents;
        if ending.unavailable || matches!(limit, Limit::Dialogs | Limit::Unresponsive) {
            return self.fall_back(false);
        }
        if let Some(pending) = &self.pending {
            if limit == Limit::Expiry {
                // A navigation under way may yet be refused. One only asked for may
                // never start, as with a `mailto:` link, so after a moment the
                // current document is what there is.
                if pending.loader.is_some() || now < since + GRACE {
                    return;
                }
            } else if limit != Limit::Documents && self.snapshot.is_some() {
                // The snapshot there is stands for the page that is being left.
                return self.fall_back(false);
            }
        }
        let Some(document) = &self.document else {
            return self.fall_back(false);
        };
        let number = document.number;
        if self.snapshot.as_ref().is_some_and(|s| s.document == number) {
            let still = self.pending.is_none() && document.loaded;
            return self.fall_back(settled_so_far && still);
        }
        let marker_due = self.awaited.iter().any(|awaited| match awaited.purpose {
            Purpose::MarkerWorld(of) | Purpose::MarkerValue { document: of, .. } => of == number,
            _ => false,
        });
        if limit != Limit::Documents && marker_due && now < since + GRACE {
            return;
        }
        if !document.loaded {
            if limit == Limit::Documents && now < since + LAST_LOAD_TIME {
                return;
            }
            // With its DOM there, it is serialized as it is, as `--dump-dom` would.
            // Without, only a grant that ran out leaves time to wait for it.
            if !document.dom_ready {
                if limit != Limit::Expiry {
                    self.fall_back(false);
                }
                return;
            }
        }
        if asked != Some(number) {
            if let Some(ending) = &mut self.ending {
                ending.asked = Some(number);
            }
            let frame = self.main_frame.clone();
            let command = Command::CreateIsolatedWorld {
                frame: &frame,
                marker: false,
            };
            self.ask(command, Purpose::PlainWorld(number), Some(WRAP_UP_END));
        }
    }

    /// Ends with the latest snapshot, or else with why there is none.
    fn fall_back(&mut self, settled: bool) {
        let outcome = match self.snapshot.take() {
            Some(Snapshot {
                status,
                url,
                content: Content::Html(html),
                ..
            }) => Outcome::Page {
                status,
                url,
                html,
                settled,
            },
            Some(_) => Outcome::TooLarge,
            None => {
                let ending = self.ending.as_ref();
                match ending.map(|ending| (ending.limit, ending.unavailable)) {
                    Some((Limit::Documents, _)) => Outcome::Stuck(Stuck::Navigating),
                    Some((Limit::Dialogs, _)) => Outcome::Stuck(Stuck::Dialogs),
                    Some((Limit::Unresponsive, _) | (_, true)) => {
                        Outcome::Stuck(Stuck::Unresponsive)
                    }
                    _ if self.documents > 1 => Outcome::Stuck(Stuck::Navigating),
                    _ => Outcome::TimedOut,
                }
            }
        };
        self.conclude(outcome);
    }

    /// Ends at a limit. A refusal already answered to the pending navigation is the
    /// outcome in place of `otherwise`.
    fn conclude(&mut self, otherwise: Outcome) {
        let refusal = self.pending.as_ref().and_then(Pending::verdict);
        self.finish(refusal.unwrap_or(otherwise));
    }

    fn finish(&mut self, outcome: Outcome) {
        self.awaited.clear();
        self.snapshot = None;
        self.outcome = Some(outcome);
    }
}

/// The page in a snapshot expression's reply, if it has one.
fn content(message: &[u8]) -> Option<Content> {
    let evaluated = result::<Evaluated>(message)?;
    if evaluated.exception_details.is_some() {
        return None;
    }
    match evaluated.result.value? {
        Serialized {
            html: Some(Lossy(Some(html))),
            ..
        } if html.len() <= MAX_BYTES => Some(Content::Html(html)),
        Serialized {
            html: None,
            length: None,
        } => None,
        _ => Some(Content::TooLarge),
    }
}

#[cfg(test)]
mod tests;
