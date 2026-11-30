//! Child processes for work on untrusted content.
//!
//! Parsing and rendering hostile documents can loop, exhaust memory or overflow the
//! stack, and a thread doing so cannot be stopped. Each job therefore runs in a child
//! copy of this server which limits its own time and memory and exits if the server
//! dies. The browser runs under a supervisor child that owns its process group and run
//! directory, and removes both when the server stops listening for any reason.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    ffi::OsString,
    io::{BufRead, BufReader, PipeReader, PipeWriter, Read, Write},
    os::{
        fd::AsRawFd,
        unix::process::{CommandExt, parent_id},
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinHandle,
};

use crate::{
    MAX_BYTES, MAX_LINK_BYTES,
    cdp::{self, Empty, Outcome, ReadError, Render, Stuck},
    html,
    proxy::Refused,
    render_pdf_page,
    sweep::{self, Run},
    window::{Span, Window},
};

/// The first argument that turns the server into a child.
pub const ARG: &str = "--worker";

const TIMED_OUT: i32 = 124;
const OUT_OF_MEMORY: i32 = 125;
const NOT_STARTED: i32 = 126;
/// How long after its limit a child ends itself, if the server has not done so.
const GRACE: Duration = Duration::from_secs(2);
/// Room for the reason that a text job gives when it fails.
const MAX_REASON_BYTES: usize = 256;
/// How long to keep reading browser output after its supervisor has exited.
const DRAIN: Duration = Duration::from_secs(1);

/// Counts allocations so that a child can cap its own memory. `setrlimit` cannot be
/// relied on for this on macOS.
pub(crate) struct CappedAllocator;

static ALLOCATED: AtomicUsize = AtomicUsize::new(0);
static ALLOCATION_LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);

#[cfg(test)]
pub(crate) fn allocated_bytes() -> usize {
    ALLOCATED.load(Ordering::Relaxed)
}

fn reserve(size: usize) {
    let total = ALLOCATED
        .fetch_add(size, Ordering::Relaxed)
        .saturating_add(size);
    if total > ALLOCATION_LIMIT.load(Ordering::Relaxed) {
        // SAFETY: `_exit` ends the process at once and does not allocate.
        unsafe { libc::_exit(OUT_OF_MEMORY) }
    }
}

fn release(size: usize) {
    ALLOCATED.fetch_sub(size, Ordering::Relaxed);
}

/// Uncounts `size` bytes if the allocation that reserved them failed.
fn counted(pointer: *mut u8, size: usize) -> *mut u8 {
    if pointer.is_null() {
        release(size);
    }
    pointer
}

// SAFETY: every request is forwarded unchanged to `System`; this only keeps a count.
unsafe impl GlobalAlloc for CappedAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        reserve(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::alloc`.
        counted(unsafe { System.alloc(layout) }, layout.size())
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        reserve(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::alloc_zeroed`.
        counted(unsafe { System.alloc_zeroed(layout) }, layout.size())
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        release(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::dealloc`.
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // Both blocks can exist while the data moves, so count both until it has.
        reserve(size);
        // SAFETY: the caller upholds `GlobalAlloc::realloc`.
        let moved = counted(unsafe { System.realloc(pointer, layout, size) }, size);
        if !moved.is_null() {
            release(layout.size());
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: CappedAllocator = CappedAllocator;

/// The input of a `Job::Html`: the page's URL on a line of its own, then the page.
/// The URL can hold secrets, so it is not an argument, which the process list shows.
/// One too long to repeat in links is left out.
pub fn html_input(page_url: &str, mut page: Vec<u8>) -> Vec<u8> {
    let page_url = if page_url.len() <= MAX_LINK_BYTES && !page_url.contains('\n') {
        page_url
    } else {
        ""
    };
    page.splice(0..0, page_url.bytes().chain(*b"\n"));
    page
}

/// Reads a line of at most `limit` bytes, without its newline. `None` if the input
/// ends or the limit is passed first.
fn read_line(input: &mut impl BufRead, limit: usize) -> Option<String> {
    let mut line = Vec::new();
    input
        .take(limit as u64 + 1)
        .read_until(b'\n', &mut line)
        .ok()?;
    if line.pop() != Some(b'\n') {
        return None;
    }
    String::from_utf8(line).ok()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Job {
    /// A fetched page, whose input `html_input` makes. Like the other text jobs, it
    /// converts the whole document and returns one window of the text, as
    /// `Window::encode` writes it.
    Html(Span),
    /// A page that the browser printed. Its URL is not known, so its input is only the
    /// page.
    RenderedHtml(Span),
    /// Text that is only white space counts as no text.
    PdfText(Span),
    PdfPage(u32),
}

impl Job {
    /// The most bytes the server reads of this job's result or reason. For text, that
    /// is what the window can hold, with room for any reason.
    fn output_limit(self) -> usize {
        match self {
            Job::Html(span) | Job::RenderedHtml(span) | Job::PdfText(span) => {
                Window::max_encoded_bytes(span).max(MAX_REASON_BYTES)
            }
            Job::PdfPage(_) => MAX_BYTES,
        }
    }

    fn arguments(self) -> Vec<String> {
        let windowed = |name: &str, span: Span| {
            vec![
                name.into(),
                span.start.to_string(),
                span.max_length.to_string(),
            ]
        };
        match self {
            Job::Html(span) => windowed("html", span),
            Job::RenderedHtml(span) => windowed("rendered-html", span),
            Job::PdfText(span) => windowed("pdf-text", span),
            Job::PdfPage(page) => vec!["pdf-page".into(), page.to_string()],
        }
    }

    /// `page_url` is where a fetched HTML page came from, and empty for other jobs.
    fn run(self, page_url: &str, input: Vec<u8>) -> Result<Vec<u8>, String> {
        let windowed = |text: &str, span| Window::of(text.chars(), span).encode();
        let converted = |page_url, span| {
            html::to_text(&input, page_url)
                .map(|text| windowed(&text, span))
                .map_err(|_| "Could not read the HTML page".into())
        };
        match self {
            Job::Html(span) => converted(Some(page_url), span),
            Job::RenderedHtml(span) => converted(None, span),
            Job::PdfText(span) => pdf_extract::extract_text_from_mem(&input)
                .map(|text| {
                    let blank = text.trim().is_empty();
                    windowed(if blank { "" } else { &text }, span)
                })
                .map_err(|_| "Could not extract PDF text".into()),
            Job::PdfPage(page) => render_pdf_page(input, page),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub time: Duration,
    /// Bytes the child may have allocated at once.
    pub memory: usize,
}

#[derive(Debug, PartialEq)]
pub enum Failure {
    TimedOut,
    OutOfMemory,
    /// The job reported why it could not be done.
    Rejected(String),
    /// The child could not be run, or it crashed.
    Crashed,
}

/// macOS creates a pipe before marking it close-on-exec, so a child spawned in between
/// could inherit another child's pipe and delay its end of input. Spawn one at a time.
fn spawn_alone(command: &mut tokio::process::Command) -> std::io::Result<tokio::process::Child> {
    static SPAWNING: Mutex<()> = Mutex::new(());
    let _guard = SPAWNING.lock().unwrap_or_else(PoisonError::into_inner);
    command.spawn()
}

/// Runs a parsing job on `input` in a child of `server`.
pub async fn run(
    server: &Path,
    job: Job,
    input: Vec<u8>,
    limits: Limits,
) -> Result<Vec<u8>, Failure> {
    let mut command = tokio::process::Command::new(server);
    command
        .arg(ARG)
        .args([
            "job".to_string(),
            std::process::id().to_string(),
            limits.time.as_millis().to_string(),
            limits.memory.to_string(),
        ])
        .args(job.arguments())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = spawn_alone(&mut command).map_err(|_| Failure::Crashed)?;
    let mut stdin = child.stdin.take().ok_or(Failure::Crashed)?;
    let stdout = child.stdout.take().ok_or(Failure::Crashed)?;
    let exchange = async {
        let writer = async move {
            // A child that ends early closes the pipe; its exit status says why.
            let _ = stdin.write_all(&input).await;
            Ok(())
        };
        let reader = async {
            read_capped(stdout, job.output_limit())
                .await
                .ok_or(Failure::Crashed)
        };
        // An overrun ends the job at once, even if the child never reads its input.
        let ((), output) = tokio::try_join!(writer, reader)?;
        let status = child.wait().await.map_err(|_| Failure::Crashed)?;
        match status.code() {
            Some(0) => match output.split_first() {
                Some((b'+', result)) => Ok(result.to_vec()),
                Some((b'-', reason)) => Err(Failure::Rejected(
                    String::from_utf8_lossy(reason).into_owned(),
                )),
                _ => Err(Failure::Crashed),
            },
            Some(TIMED_OUT) => Err(Failure::TimedOut),
            Some(OUT_OF_MEMORY) => Err(Failure::OutOfMemory),
            _ => Err(Failure::Crashed),
        }
    };
    // Dropping the future on timeout or cancellation kills the child.
    tokio::time::timeout(limits.time, exchange)
        .await
        .map_err(|_| Failure::TimedOut)?
}

/// Reads to the end, or returns `None` once the output passes `limit` bytes.
async fn read_capped(reader: impl tokio::io::AsyncRead + Unpin, limit: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    // One extra byte for the status prefix, and one to detect an overrun.
    let allowed = limit + 1;
    reader
        .take(allowed as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    (bytes.len() <= allowed).then_some(bytes)
}

/// Runs the browser under a supervisor child and returns what it printed. `held` is
/// whatever must last as long as the browser: it is dropped only when the supervisor
/// has exited, having cleaned up, even if the caller stops waiting.
pub async fn run_browser(
    server: &Path,
    browser: &str,
    arguments: &[&str],
    time: Duration,
    held: impl Send + 'static,
) -> Result<Vec<u8>, String> {
    let supervisor = Supervisor {
        mode: Mode::Dump,
        input: Vec::new(),
        output_limit: MAX_BYTES,
    };
    supervisor.run(server, browser, arguments, time, held).await
}

/// As `run_browser`, but the supervisor drives the browser over the DevTools pipe to
/// render `url`, and returns what that came to. `url` goes to the supervisor on its
/// standard input and from there over the pipe, so no process list shows it.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the server switches to it next")
)]
pub async fn run_devtools(
    server: &Path,
    browser: &str,
    arguments: &[&str],
    url: &str,
    time: Duration,
    held: impl Send + 'static,
) -> Result<Outcome, String> {
    if url.len() > MAX_URL_BYTES || url.contains('\n') {
        return Err("The URL cannot be rendered".into());
    }
    let supervisor = Supervisor {
        mode: Mode::DevTools,
        input: format!("{url}\n").into_bytes(),
        output_limit: MAX_FRAME_BYTES,
    };
    let frame = supervisor
        .run(server, browser, arguments, time, held)
        .await?;
    decode(&frame).ok_or_else(|| "The browser failed".into())
}

/// How the supervisor gets the page from its browser.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// The browser prints it.
    Dump,
    /// The supervisor asks for it over the DevTools pipe.
    DevTools,
}

/// One supervisor child, as the server runs it.
struct Supervisor {
    mode: Mode,
    /// Written to its standard input, which then stays open.
    input: Vec<u8>,
    output_limit: usize,
}

impl Supervisor {
    async fn run(
        self,
        server: &Path,
        browser: &str,
        arguments: &[&str],
        time: Duration,
        held: impl Send + 'static,
    ) -> Result<Vec<u8>, String> {
        let kind = match self.mode {
            Mode::Dump => "browser",
            Mode::DevTools => "devtools",
        };
        let mut command = tokio::process::Command::new(server);
        command
            .arg(ARG)
            .args([kind.to_string(), time.as_millis().to_string()])
            .arg(browser)
            .args(arguments)
            // The supervisor treats this pipe closing as the order to clean up, so it
            // is never killed directly.
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Carries cleanup warnings; the browser's own stderr is discarded.
            .stderr(Stdio::inherit())
            .process_group(0);
        let mut supervisor =
            spawn_alone(&mut command).map_err(|_| "Could not start the browser")?;
        let mut lifeline = supervisor.stdin.take();
        let stdout = supervisor
            .stdout
            .take()
            .ok_or("Browser output unavailable")?;
        let finished = tokio::spawn(async move {
            let status = supervisor.wait().await;
            drop(held);
            status
        });
        let exchange = async {
            if let Some(pipe) = &mut lifeline {
                // A supervisor that ends early closes the pipe; its status says why.
                let _ = pipe.write_all(&self.input).await;
            }
            browser_output(stdout, finished, self.output_limit).await
        };
        let result = tokio::time::timeout(time + GRACE, exchange).await;
        drop(lifeline);
        Ok(result.map_err(|_| "The browser took too long")??)
    }
}

// The result frame, which a supervisor in DevTools mode writes once its browser is
// gone. A page is `+<status, or -> <settled|unsettled> <URL bytes> <HTML bytes>\n`
// followed by the URL and the HTML; anything else is
// `-<code> <detail bytes>\n<detail>`. The lengths show a frame that was cut short.

/// Chromium's limit on a URL.
const MAX_URL_BYTES: usize = 2 * 1024 * 1024;
const MAX_FRAME_BYTES: usize = MAX_BYTES + MAX_URL_BYTES + 128;

const STUCK: [(Stuck, &str); 3] = [
    (Stuck::Navigating, "navigating"),
    (Stuck::Dialogs, "dialogs"),
    (Stuck::Unresponsive, "unresponsive"),
];

pub(crate) fn encode(outcome: &Outcome) -> Vec<u8> {
    let failure = |code: &str, detail: &str| format!("-{code} {}\n{detail}", detail.len());
    match outcome {
        Outcome::Page {
            status,
            url,
            html,
            settled,
        } => {
            let status = status.map_or("-".into(), |status| status.to_string());
            let settled = if *settled { "settled" } else { "unsettled" };
            let (url_bytes, html_bytes) = (url.len(), html.len());
            format!("+{status} {settled} {url_bytes} {html_bytes}\n{url}{html}")
        }
        Outcome::Refused(refused) => failure(&format!("refused:{}", refused.name()), ""),
        Outcome::Tunnel(authority) => failure("tunnel", authority),
        Outcome::Net(error) => failure("net", error.as_deref().unwrap_or("")),
        Outcome::Download => failure("download", ""),
        Outcome::TooLarge => failure("size", ""),
        Outcome::TimedOut => failure("timeout", ""),
        Outcome::Stuck(stuck) => {
            let reason = STUCK.iter().find(|(kind, _)| kind == stuck);
            failure("stuck", reason.map_or("", |(_, name)| name))
        }
        Outcome::Broken => failure("broken", ""),
    }
    .into_bytes()
}

/// Reads what `encode` writes. `None` for anything else, such as a frame cut short.
pub(crate) fn decode(frame: &[u8]) -> Option<Outcome> {
    let frame = std::str::from_utf8(frame).ok()?;
    let (header, body) = frame.split_once('\n')?;
    // A refusal's name has spaces, so the length is the last word.
    let (words, length) = header.rsplit_once(' ')?;
    let length: usize = length.parse().ok()?;
    if let Some(words) = words.strip_prefix('+') {
        // For a page the last length is the HTML's, with the URL's before it.
        let (words, url_length) = words.rsplit_once(' ')?;
        let url_length: usize = url_length.parse().ok()?;
        let (status, settled) = words.split_once(' ')?;
        if url_length.checked_add(length) != Some(body.len()) {
            return None;
        }
        return Some(Outcome::Page {
            status: match status {
                "-" => None,
                status => Some(status.parse().ok()?),
            },
            url: body.get(..url_length)?.into(),
            html: body.get(url_length..)?.into(),
            settled: match settled {
                "settled" => true,
                "unsettled" => false,
                _ => return None,
            },
        });
    }
    let code = words.strip_prefix('-')?;
    if body.len() != length {
        return None;
    }
    if let Some(name) = code.strip_prefix("refused:") {
        return Refused::from_name(name).map(Outcome::Refused);
    }
    Some(match code {
        "tunnel" => Outcome::Tunnel(body.into()),
        "net" => Outcome::Net((!body.is_empty()).then(|| body.into())),
        "download" => Outcome::Download,
        "size" => Outcome::TooLarge,
        "timeout" => Outcome::TimedOut,
        "stuck" => Outcome::Stuck(STUCK.iter().find(|(_, name)| *name == body)?.0),
        "broken" => Outcome::Broken,
        _ => return None,
    })
}

/// Collects output until it ends, or until shortly after the supervisor has exited: a
/// process that left the browser's group can hold the pipe open indefinitely.
async fn browser_output(
    mut stdout: tokio::process::ChildStdout,
    mut finished: JoinHandle<std::io::Result<ExitStatus>>,
    limit: usize,
) -> Result<Vec<u8>, &'static str> {
    let mut output = Vec::new();
    let mut chunk = [0; 16 * 1024];
    let mut status = None;
    let mut give_up = tokio::time::Instant::now();
    let mut open = true;
    while open {
        tokio::select! {
            read = stdout.read(&mut chunk) => {
                let read = read.map_err(|_| "Could not read the browser output")?;
                open = read > 0;
                output.extend_from_slice(&chunk[..read]);
                if output.len() > limit {
                    return Err("Browser output exceeds the size limit");
                }
            }
            ended = &mut finished, if status.is_none() => {
                status = Some(ended);
                give_up = tokio::time::Instant::now() + DRAIN;
            }
            () = tokio::time::sleep_until(give_up), if status.is_some() => open = false,
        }
    }
    let status = match status {
        Some(ended) => ended,
        None => finished.await,
    };
    let status = status
        .ok()
        .and_then(Result::ok)
        .ok_or("Could not wait for the browser")?;
    match status.code() {
        Some(0) => Ok(output),
        Some(TIMED_OUT) => Err("The browser took too long"),
        Some(NOT_STARTED) => Err("Could not start the browser"),
        _ => Err("The browser failed"),
    }
}

/// Entry point for a child. `arguments` follow `ARG`.
pub fn child_main(arguments: Vec<String>) -> ! {
    let mut arguments = arguments.into_iter();
    let code = match arguments.next().as_deref() {
        Some("job") => job_child(arguments),
        Some("browser") => browser_supervisor(arguments, std::env::current_exe),
        Some("devtools") => supervise(Mode::DevTools, arguments, std::env::current_exe),
        Some("guard") => cleanup_guard(arguments),
        _ => None,
    };
    std::process::exit(code.unwrap_or(1))
}

fn job_child(mut arguments: impl Iterator<Item = String>) -> Option<i32> {
    let parent: u32 = arguments.next()?.parse().ok()?;
    let time = Duration::from_millis(arguments.next()?.parse().ok()?);
    let memory: usize = arguments.next()?.parse().ok()?;
    let kind = arguments.next()?;
    let mut number = || arguments.next()?.parse::<usize>().ok();
    let mut span = || {
        Some(Span {
            start: number()?,
            max_length: number()?,
        })
    };
    let job = match kind.as_str() {
        "html" => Job::Html(span()?),
        "rendered-html" => Job::RenderedHtml(span()?),
        "pdf-text" => Job::PdfText(span()?),
        "pdf-page" => Job::PdfPage(arguments.next()?.parse().ok()?),
        _ => return None,
    };
    // A killed server cannot stop its children, so each one watches for itself.
    let deadline = Instant::now() + time + GRACE;
    thread::spawn(move || {
        loop {
            if parent_id() != parent || Instant::now() >= deadline {
                std::process::exit(TIMED_OUT);
            }
            thread::sleep(Duration::from_millis(100));
        }
    });
    ALLOCATION_LIMIT.store(memory, Ordering::Relaxed);
    let mut stdin = std::io::stdin().lock();
    let page_url = match job {
        Job::Html(_) => read_line(&mut stdin, MAX_LINK_BYTES)?,
        Job::RenderedHtml(_) | Job::PdfText(_) | Job::PdfPage(_) => String::new(),
    };
    let mut input = Vec::new();
    stdin.take(MAX_BYTES as u64).read_to_end(&mut input).ok()?;
    let (prefix, body) = match job.run(&page_url, input) {
        Ok(result) => (b'+', result),
        Err(reason) => (b'-', reason.into_bytes()),
    };
    let mut stdout = std::io::stdout();
    stdout.write_all(&[prefix]).ok()?;
    stdout.write_all(&body).ok()?;
    stdout.flush().ok()?;
    Some(0)
}

/// Signals that ask a process to stop.
const STOP_SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn request_stop(_: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

fn on_stop_signals(handler: libc::sighandler_t) {
    for signal in STOP_SIGNALS {
        // SAFETY: the handler is either `SIG_IGN` or `request_stop`, which only
        // stores to an atomic and so is safe to run inside a signal handler.
        unsafe { libc::signal(signal, handler) };
    }
}

/// `guard_program` names the program to run as the cleanup guard: this server itself.
/// It is asked once the browser has started.
pub(crate) fn browser_supervisor(
    arguments: impl Iterator<Item = String>,
    guard_program: impl FnOnce() -> std::io::Result<PathBuf>,
) -> Option<i32> {
    supervise(Mode::Dump, arguments, guard_program)
}

/// Why the supervisor stopped watching its browser.
enum End {
    TimedOut,
    /// The browser exited, a stop was asked for, or the render came to an outcome,
    /// which only DevTools mode has.
    Over(Option<Outcome>),
}

fn supervise(
    mode: Mode,
    mut arguments: impl Iterator<Item = String>,
    guard_program: impl FnOnce() -> std::io::Result<PathBuf>,
) -> Option<i32> {
    let time = Duration::from_millis(arguments.next()?.parse().ok()?);
    let browser = arguments.next()?;
    // Installed first, so a signal can never skip the cleanup below.
    on_stop_signals(request_stop as extern "C" fn(libc::c_int) as libc::sighandler_t);
    let (url_sender, url_receiver) = mpsc::channel();
    thread::spawn(move || {
        if mode == Mode::DevTools {
            // The URL is the first line. Without all of it there is nothing to do.
            match read_line(&mut std::io::stdin().lock(), MAX_URL_BYTES) {
                Some(url) => drop(url_sender.send(url)),
                None => STOP_REQUESTED.store(true, Ordering::SeqCst),
            }
        }
        // Returns when the server closes the pipe or dies.
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        STOP_REQUESTED.store(true, Ordering::SeqCst);
    });
    let Ok(run) = Run::create(&std::env::temp_dir()) else {
        return Some(NOT_STARTED);
    };
    // The browser holds the run directory's lock through its standard input, which is
    // an empty file.
    let child = run.browser_stdin().and_then(|stdin| {
        let mut command = Command::new(browser);
        command
            .arg(profile_argument(&run.profile()))
            .args(arguments)
            .stdin(stdin)
            .stderr(Stdio::null())
            .process_group(0);
        let pipes = match mode {
            Mode::Dump => None,
            Mode::DevTools => Some(devtools_pipes(&mut command)?),
        };
        // Returning drops the command, and with it this process's copies of the
        // browser's ends, before anything else starts.
        command.spawn().map(|child| (child, pipes))
    });
    let Ok((mut child, pipes)) = child else {
        remove_run(&run.directory);
        return Some(NOT_STARTED);
    };
    let guard =
        guard_program().and_then(|program| start_guard(&program, child.id(), &run.directory));
    let Ok(mut guard) = guard else {
        stop_browser(child.id(), &run.directory);
        let _ = child.wait();
        return Some(NOT_STARTED);
    };
    let deadline = Instant::now() + time;
    let end = match pipes {
        None => watch(child.id(), deadline),
        Some(pipes) => control(child.id(), &url_receiver, pipes, deadline),
    };
    // The browser is not reaped yet, so its process group id cannot have been reused.
    stop_browser(child.id(), &run.directory);
    let status = child.wait();
    // Tells the guard there is nothing left to do.
    if let Some(mut pipe) = guard.stdin.take() {
        let _ = pipe.write_all(b"done");
    }
    let _ = guard.wait();
    Some(match (end, status) {
        (End::TimedOut, _) => TIMED_OUT,
        (_, Err(_)) => 1,
        (End::Over(_), Ok(status)) if mode == Mode::Dump => i32::from(!status.success()),
        // Written only now, so that a reader that stalls cannot delay the cleanup.
        // How the browser ended says nothing: this process has just killed it.
        (End::Over(Some(outcome)), Ok(_)) => {
            let mut stdout = std::io::stdout();
            let written = stdout.write_all(&encode(&outcome));
            i32::from(written.and_then(|()| stdout.flush()).is_err())
        }
        (End::Over(None), Ok(_)) => 1,
    })
}

/// How often the supervisor looks for a stop, its deadline and the browser's exit.
const POLL: Duration = Duration::from_millis(50);
/// How many commands may await writing. A browser that is this far behind has stopped
/// reading.
const MAX_UNWRITTEN: usize = 256;

/// Waits for a browser that works by itself.
fn watch(browser: u32, deadline: Instant) -> End {
    loop {
        match has_exited(browser) {
            Ok(false) if STOP_REQUESTED.load(Ordering::SeqCst) => return End::Over(None),
            Ok(false) if Instant::now() >= deadline => return End::TimedOut,
            Ok(false) => thread::sleep(POLL),
            Ok(true) | Err(_) => return End::Over(None),
        }
    }
}

/// The supervisor's ends of the DevTools pipes.
type Pipes = (PipeWriter, PipeReader);

/// Gives the browser the pipes it reads commands from, on descriptor 3, and writes
/// messages to, on descriptor 4. Its standard output goes nowhere, so only the
/// supervisor can write the result. `command` owns the browser's ends.
fn devtools_pipes(command: &mut Command) -> std::io::Result<Pipes> {
    // Both ends of each are close-on-exec.
    let (commands_in, commands_out) = std::io::pipe()?;
    let (messages_in, messages_out) = std::io::pipe()?;
    command
        .args(["--remote-debugging-pipe", "about:blank"])
        .stdout(Stdio::null());
    let place = move || {
        let ends = [commands_in.as_raw_fd(), messages_out.as_raw_fd()];
        let mut above = [0; 2];
        // Either end may be at 3 or 4 already, so both are first copied above them.
        // The copies close on exec.
        for (copy, end) in above.iter_mut().zip(ends) {
            // SAFETY: `fcntl` is async-signal-safe, and `end` is open: the closure
            // owns its pipe.
            *copy = unsafe { libc::fcntl(end, libc::F_DUPFD_CLOEXEC, 5) };
            if *copy < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        for (copy, target) in above.into_iter().zip([3, 4]) {
            // SAFETY: `dup2` is async-signal-safe. In the new process nothing else
            // needs what is at 3 or 4: the standard library's own descriptors were
            // opened after these pipes, which leave neither number free.
            if unsafe { libc::dup2(copy, target) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    };
    // SAFETY: between `fork` and `exec` the closure only makes the calls above, and
    // neither allocates nor takes a lock.
    unsafe { command.pre_exec(place) };
    Ok((commands_out, messages_in))
}

/// Renders over the pipes. Reading and writing each have a thread, because either can
/// block for as long as the browser likes, and this one has to keep watching.
fn control(browser: u32, url: &mpsc::Receiver<String>, pipes: Pipes, deadline: Instant) -> End {
    let url = loop {
        if STOP_REQUESTED.load(Ordering::SeqCst) {
            return End::Over(None);
        }
        if Instant::now() >= deadline {
            return End::TimedOut;
        }
        if let Ok(url) = url.recv_timeout(POLL) {
            break url;
        }
    };
    let (mut to_browser, from_browser) = pipes;
    let (commands, unwritten) = mpsc::sync_channel::<Vec<u8>>(MAX_UNWRITTEN);
    thread::spawn(move || {
        for command in unwritten {
            // Fails once the browser is gone, as reading then does too.
            if to_browser.write_all(&command).is_err() {
                break;
            }
        }
    });
    let (sender, messages) = cdp::queue(cdp::QUEUE_BYTES);
    let (failed, failure) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = BufReader::with_capacity(64 * 1024, from_browser);
        loop {
            match cdp::read_message(&mut reader, cdp::MAX_MESSAGE_BYTES) {
                Ok(Some(message)) => {
                    if !sender.send(message) {
                        break;
                    }
                }
                Ok(None) => break,
                // Sent before `sender` is dropped, so it is there once the queue ends.
                Err(error) => break drop(failed.send(error)),
            }
        }
    });
    let started = Instant::now();
    let mut exited: Option<Instant> = None;
    let mut render = Render::new(url);
    loop {
        if STOP_REQUESTED.load(Ordering::SeqCst) {
            return End::Over(None);
        }
        if Instant::now() >= deadline {
            return End::TimedOut;
        }
        for command in render.take_output() {
            if let Err(TrySendError::Full(_)) = commands.try_send(command) {
                render.closed();
            }
        }
        if let Some(outcome) = render.outcome() {
            return End::Over(Some(outcome.clone()));
        }
        if exited.is_none() && !matches!(has_exited(browser), Ok(false)) {
            exited = Some(Instant::now());
        }
        // What an exited browser wrote is still read, but a process that left its
        // group can hold the pipe open indefinitely.
        let drained = exited.is_some_and(|at| at.elapsed() >= DRAIN);
        if drained || !turn(&messages, POLL, || started.elapsed(), &mut render) {
            match failure.try_recv() {
                Ok(ReadError::TooLong) => render.too_long(),
                _ => render.closed(),
            }
        }
    }
}

/// What the controller drives: `cdp::Render`, or a stand-in in tests.
pub(crate) trait Machine {
    fn receive(&mut self, now: Duration, message: &[u8]);
    fn tick(&mut self, now: Duration);
}

impl Machine for Render {
    fn receive(&mut self, now: Duration, message: &[u8]) {
        Render::receive(self, now, message);
    }

    fn tick(&mut self, now: Duration) {
        Render::tick(self, now);
    }
}

/// Waits up to `wait` for a message, hands over all that are then queued, and ticks.
/// `false` means that no more will come.
///
/// The time is read before the queue is counted, so a time limit is judged only after
/// everything that had arrived by then. Messages that arrive later are left for the
/// next turn, so a flood cannot put off the tick.
pub(crate) fn turn(
    messages: &cdp::Receiver,
    wait: Duration,
    clock: impl Fn() -> Duration,
    machine: &mut impl Machine,
) -> bool {
    let first = match messages.recv_timeout(wait) {
        Ok(message) => Some(message),
        Err(Empty::TimedOut) => None,
        Err(Empty::Closed) => return false,
    };
    let now = clock();
    let waiting = messages.len();
    if let Some(message) = first {
        machine.receive(now, &message);
    }
    for _ in 0..waiting {
        let Ok(message) = messages.recv_timeout(Duration::ZERO) else {
            break;
        };
        machine.receive(now, &message);
    }
    machine.tick(now);
    true
}

/// Built without converting the path to text, which could change it.
fn profile_argument(profile: &Path) -> OsString {
    let mut argument = OsString::from("--user-data-dir=");
    argument.push(profile);
    argument
}

/// Whether the child has exited, leaving it unreaped.
fn has_exited(child: u32) -> std::io::Result<bool> {
    // SAFETY: all-zero bytes are a valid `siginfo_t`.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: `info` is valid for writes; `WNOWAIT` leaves the child waitable.
    if unsafe { libc::waitid(libc::P_PID, child as libc::id_t, &mut info, options) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `waitid` succeeded, so the field is either filled in or still zero.
    Ok(unsafe { info.si_pid() } != 0)
}

/// Kills the browser's process group and removes its run directory. A process that has
/// left the group is not reached.
fn stop_browser(group: u32, run: &Path) {
    // SAFETY: only signals the group that was created for this browser.
    unsafe { libc::killpg(group as libc::pid_t, libc::SIGKILL) };
    remove_run(run);
}

fn remove_run(run: &Path) {
    if let Err(error) = sweep::remove(run) {
        sweep::warn(format_args!(
            "Could not remove the browser directory {}: {error}",
            run.display()
        ));
    }
}

/// Starts a process that cleans up if this supervisor dies without doing so, which a
/// forced kill makes unavoidable.
fn start_guard(program: &Path, group: u32, run: &Path) -> std::io::Result<std::process::Child> {
    Command::new(program)
        .arg(ARG)
        .arg("guard")
        .arg(group.to_string())
        .arg(run)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()
}

fn cleanup_guard(mut arguments: impl Iterator<Item = String>) -> Option<i32> {
    // Stopping every server process at once must not stop the one that cleans up.
    on_stop_signals(libc::SIG_IGN);
    let group: u32 = arguments.next()?.parse().ok()?;
    let run = PathBuf::from(arguments.next()?);
    // 0 and 1 would signal this group or every process.
    if group <= 1 {
        return None;
    }
    // Held until this process exits, so that no later server takes the directory for
    // abandoned. Cleaning up matters more than holding it, so a failure is ignored.
    let _lock = sweep::hold(&run);
    let mut message = Vec::new();
    // Ends when the supervisor closes the pipe or dies.
    let _ = std::io::stdin().read_to_end(&mut message);
    if message != b"done" {
        stop_browser(group, &run);
    }
    Some(0)
}
