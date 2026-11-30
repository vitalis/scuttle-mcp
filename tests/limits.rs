//! Resource limits and child-process cleanup, driven through the real server.
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

#[path = "support/environment.rs"]
mod environment;
#[path = "support/process.rs"]
mod process;
use process::{alive, assert_all_exit, descendants, wait_for};
#[path = "support/shutdown.rs"]
mod shutdown;

struct Server {
    child: Child,
    input: Option<ChildStdin>,
    replies: Receiver<Value>,
    id: u64,
    temporary: Option<tempfile::TempDir>,
}

impl Server {
    fn start(environment: &[(&str, &Path)]) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let mut server = Self::start_in(temporary.path(), environment, &[]);
        server.temporary = Some(temporary);
        server
    }

    /// Starts a server on a temporary directory that outlives it, keeping the inherited
    /// settings named in `keep`.
    fn start_in(temporary: &Path, environment: &[(&str, &Path)], keep: &[&str]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_scuttle-mcp"));
        environment::isolate(&mut command, temporary, keep);
        command
            // These renders ask for a local page.
            .env("SCUTTLE_MCP_LOCAL_RENDER", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (name, value) in environment {
            command.env(name, value);
        }
        let mut child = command.spawn().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, replies) = channel();
        thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                let _ = sender.send(serde_json::from_str(&line).unwrap());
            }
        });
        let mut server = Server {
            input: child.stdin.take(),
            child,
            replies,
            id: 0,
            temporary: None,
        };
        let id = server.start_request(
            "initialize",
            json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
        );
        server.reply(id, Duration::from_secs(10));
        server.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        server
    }

    fn send(&mut self, message: Value) {
        writeln!(self.input.as_mut().unwrap(), "{message}").unwrap();
    }

    fn start_request(&mut self, method: &str, params: Value) -> u64 {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}));
        self.id
    }

    fn start_call(&mut self, tool: &str, arguments: Value) -> u64 {
        self.start_request("tools/call", json!({"name":tool,"arguments":arguments}))
    }

    fn reply(&mut self, id: u64, within: Duration) -> Value {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let reply = self.replies.recv_timeout(left).expect("no reply in time");
            if reply["id"] == id {
                return reply["result"].clone();
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.input.take();
        shutdown::finish(&mut self.child);
    }
}

fn script(directory: &Path, body: &str) -> PathBuf {
    let path = directory.join("browser");
    std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A browser that renders whatever the shell script `body` prints.
fn page_browser(directory: &Path, body: &str) -> PathBuf {
    let path = script(directory, "");
    std::fs::write(&path, include_str!("support/page_browser.pl")).unwrap();
    std::fs::write(directory.join("browser.sh"), body).unwrap();
    path
}

/// A browser with a child process, which records both ids and its profile, then hangs.
const HANGING_BROWSER: &str = r#"
for arg in "$@"; do case "$arg" in --user-data-dir=*) echo "${arg#--user-data-dir=}" > "$RECORD/profile" ;; esac; done
/bin/sleep 40 &
echo "$$ $!" > "$RECORD/pids.tmp"; mv "$RECORD/pids.tmp" "$RECORD/pids"
wait
"#;

struct Hanging {
    server: Server,
    id: u64,
    pids: Vec<u32>,
    /// The render's whole directory, which holds the browser's profile.
    run: PathBuf,
    _directory: tempfile::TempDir,
}

fn hanging_render() -> Hanging {
    let directory = tempfile::tempdir().unwrap();
    let browser = script(directory.path(), HANGING_BROWSER);
    let mut server = Server::start(&[
        ("SCUTTLE_MCP_BROWSER", &browser),
        ("RECORD", directory.path()),
    ]);
    let id = server.start_call(
        "web_fetch",
        json!({"url":"http://localhost:1/","render_js":true}),
    );
    let pids = wait_for("the browser", Duration::from_secs(10), || {
        std::fs::read_to_string(directory.path().join("pids")).ok()
    });
    let pids = pids
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect();
    let profile = std::fs::read_to_string(directory.path().join("profile")).unwrap();
    let run = run_directory(
        Path::new(profile.trim()),
        server.temporary.as_ref().unwrap().path(),
    );
    Hanging {
        server,
        id,
        pids,
        run,
        _directory: directory,
    }
}

/// The run directory holding `profile`, which must be one in `temporary`.
fn run_directory(profile: &Path, temporary: &Path) -> PathBuf {
    let run = profile.parent().unwrap();
    assert_eq!(profile.file_name().unwrap(), "profile", "{profile:?}");
    assert_eq!(run.parent().unwrap(), temporary, "{profile:?}");
    let name = run.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("scuttle-run-"), "{profile:?}");
    run.to_owned()
}

fn assert_removed(path: &Path) {
    wait_for("run directory removal", Duration::from_secs(5), || {
        (!path.exists()).then_some(())
    });
}

#[test]
fn killing_the_server_stops_the_browser_and_removes_its_profile() {
    let mut render = hanging_render();
    render.server.child.kill().unwrap();
    render.server.child.wait().unwrap();
    assert_all_exit(&render.pids);
    assert_removed(&render.run);
}

#[test]
fn cancelling_a_render_stops_the_browser_and_removes_its_profile() {
    let mut render = hanging_render();
    let id = render.id;
    render.server.send(
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id}}),
    );
    assert_all_exit(&render.pids);
    assert_removed(&render.run);
}

#[test]
fn at_most_two_children_run_at_once() {
    let directory = tempfile::tempdir().unwrap();
    // `mkdir` is atomic, so each run claims a slot and reports how many are held.
    let browser = page_browser(
        directory.path(),
        r#"
mkdir "$RECORD/running.$$"
ls -d "$RECORD"/running.* | wc -l >> "$RECORD/overlap"
/bin/sleep 0.5
rmdir "$RECORD/running.$$"
printf '<html><body>done</body></html>'
"#,
    );
    let mut server = Server::start(&[
        ("SCUTTLE_MCP_BROWSER", &browser),
        ("RECORD", directory.path()),
    ]);
    let ids: Vec<_> = (0..6)
        .map(|_| {
            server.start_call(
                "web_fetch",
                json!({"url":"http://localhost:1/","render_js":true}),
            )
        })
        .collect();
    let mut remaining = ids.len();
    while remaining > 0 {
        let reply = server
            .replies
            .recv_timeout(Duration::from_secs(30))
            .unwrap();
        assert!(reply["result"].to_string().contains("done"), "{reply}");
        remaining -= 1;
    }
    let overlap = std::fs::read_to_string(directory.path().join("overlap")).unwrap();
    let most = overlap
        .split_whitespace()
        .map(|n| n.parse::<u32>().unwrap())
        .max();
    assert_eq!(most, Some(2), "ran {most:?} at once");
}

#[test]
fn calls_beyond_a_full_line_are_refused() {
    let directory = tempfile::tempdir().unwrap();
    // Records each run and then hangs, so no admitted call can finish.
    let browser = script(
        directory.path(),
        "echo \"$$\" >> \"$RECORD/pids\"\nexec /bin/sleep 40\n",
    );
    let mut server = Server::start(&[
        ("SCUTTLE_MCP_BROWSER", &browser),
        ("RECORD", directory.path()),
    ]);
    let render = |server: &mut Server| {
        server.start_call(
            "web_fetch",
            json!({"url":"http://localhost:1/","render_js":true}),
        )
    };
    let refusal = |server: &Server| {
        let reply = server
            .replies
            .recv_timeout(Duration::from_secs(10))
            .expect("no call was refused");
        assert_eq!(
            reply["result"]["content"][0]["text"], "Too many requests are waiting",
            "{reply}"
        );
        reply["id"].as_u64().unwrap()
    };
    // One more than the 8 in progress and 32 waiting. The server may handle them in any
    // order, so any one of them may be refused.
    let first: Vec<_> = (0..41).map(|_| render(&mut server)).collect();
    assert!(first.contains(&refusal(&server)));
    // That refusal means the other 40 hold every place, so the next reply must be the
    // refusal of the next call, not of one of those.
    let next = render(&mut server);
    assert_eq!(refusal(&server), next);

    let browsers = wait_for("both browsers", Duration::from_secs(10), || {
        let record = std::fs::read_to_string(directory.path().join("pids")).ok()?;
        let pids: Vec<u32> = record.lines().filter_map(|pid| pid.parse().ok()).collect();
        (pids.len() == 2).then_some(pids)
    });
    drop(server);
    assert_all_exit(&browsers);
}

#[test]
fn signalling_the_supervisor_still_stops_the_browser() {
    for signal in ["-TERM", "-INT", "-HUP", "-KILL"] {
        let render = hanging_render();
        let tree = descendants(render.server.child.id());
        // The supervisor is the server's only direct child.
        let supervisor = tree[0];
        assert!(!render.pids.contains(&supervisor));
        Command::new("kill")
            .args([signal, &supervisor.to_string()])
            .status()
            .unwrap();
        assert_all_exit(&render.pids);
        assert_removed(&render.run);
        assert_all_exit(&tree);
    }
}

#[test]
fn signalling_every_server_process_still_stops_the_browser() {
    // Like `pkill scuttle-mcp`, which matches the server and its children.
    let render = hanging_render();
    let mut ours = vec![render.server.child.id()];
    ours.extend(
        descendants(ours[0])
            .into_iter()
            .filter(|pid| !render.pids.contains(pid)),
    );
    let targets: Vec<_> = ours.iter().map(u32::to_string).collect();
    Command::new("kill")
        .arg("-TERM")
        .args(&targets)
        .status()
        .unwrap();
    assert_all_exit(&render.pids);
    assert_removed(&render.run);
}

#[test]
fn guard_survives_a_stop_signal_and_still_cleans_up() {
    let render = hanging_render();
    let supervisor = descendants(render.server.child.id())[0];
    let helpers: Vec<_> = descendants(supervisor)
        .into_iter()
        .filter(|pid| !render.pids.contains(pid))
        .collect();
    assert_eq!(helpers.len(), 1, "expected only the guard: {helpers:?}");
    let signal = |name: &str, pid: u32| {
        Command::new("kill")
            .args([name, &pid.to_string()])
            .status()
            .unwrap();
    };
    signal("-TERM", helpers[0]);
    thread::sleep(Duration::from_millis(300));
    // The supervisor cannot clean up after this, so only the guard can.
    signal("-KILL", supervisor);
    assert_all_exit(&render.pids);
    assert_removed(&render.run);
}

#[test]
fn a_render_directory_is_readable_by_its_owner_only() {
    let render = hanging_render();
    for path in [render.run.clone(), render.run.join("profile")] {
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o700, "{path:?}");
    }
}

/// A hanging render in a temporary directory that later servers can be started on.
struct Crashable {
    server: Server,
    browser: u32,
    /// When it started and what it ran, so that cleanup can tell it from another.
    identity: String,
    supervisor: u32,
    guard: u32,
    run: PathBuf,
    temporary: tempfile::TempDir,
    _directory: tempfile::TempDir,
}

fn ps(pid: u32, fields: &str) -> String {
    let output = Command::new("ps")
        .args(["-ww", "-o", fields, "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn command_of(pid: u32) -> String {
    ps(pid, "command=")
}

fn kill(signal: &str, pids: &[u32]) {
    let sent = Command::new("kill")
        .arg(signal)
        .args(pids.iter().map(u32::to_string))
        .status()
        .unwrap();
    assert!(sent.success());
}

impl Crashable {
    /// With a fake browser that becomes `sleep`.
    fn start() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let browser = script(
            directory.path(),
            "echo \"$$\" > \"$RECORD/tmp\"; mv \"$RECORD/tmp\" \"$RECORD/pid\"\nexec /bin/sleep 40\n",
        );
        let settings: [(&str, &Path); 2] = [
            ("SCUTTLE_MCP_BROWSER", &browser),
            ("RECORD", directory.path()),
        ];
        let server = Server::start_in(temporary.path(), &settings, &[]);
        let record = directory.path().join("pid");
        Self::render(server, "http://localhost:1/", temporary, directory, |_| {
            let pid = std::fs::read_to_string(&record).ok()?;
            let pid: u32 = pid.trim().parse().ok()?;
            // Until the final `exec`, the shell is still running the script.
            command_of(pid).starts_with("/bin/sleep").then_some(pid)
        })
    }

    fn render(
        mut server: Server,
        url: &str,
        temporary: tempfile::TempDir,
        directory: tempfile::TempDir,
        mut ready: impl FnMut(&Path) -> Option<u32>,
    ) -> Self {
        server.start_call("web_fetch", json!({"url":url,"render_js":true}));
        let (browser, run) = wait_for("the browser", Duration::from_secs(15), || {
            let run = std::fs::read_dir(temporary.path())
                .unwrap()
                .flatten()
                .find(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("scuttle-run-")
                })?
                .path();
            Some((ready(&run)?, run))
        });
        let supervisor = descendants(server.child.id())[0];
        let guard = wait_for("the guard", Duration::from_secs(5), || {
            descendants(supervisor)
                .into_iter()
                .find(|pid| command_of(*pid).contains("--worker guard "))
        });
        assert!(descendants(supervisor).contains(&browser));
        Crashable {
            server,
            identity: ps(browser, "lstart=,command="),
            browser,
            supervisor,
            guard,
            run,
            temporary,
            _directory: directory,
        }
    }

    /// Kills the guard and then the supervisor, so that neither cleans up.
    fn kill_both_cleaners(&self) {
        kill("-KILL", &[self.guard, self.supervisor]);
        assert_all_exit(&[self.guard, self.supervisor]);
        assert!(alive(self.browser), "the browser did not outlive them");
        assert!(self.run.join("profile").is_dir());
    }

    /// Starts another server and waits until its sweep has reached a directory that
    /// anything may remove, and then long enough for it to finish the others.
    fn start_another_server(&self) -> Server {
        let decoy = self.temporary.path().join("scuttle-run-decoy");
        std::fs::create_dir(&decoy).unwrap();
        std::fs::set_permissions(&decoy, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(decoy.join("owner.lock"), "").unwrap();
        let server = Server::start_in(self.temporary.path(), &[], &[]);
        assert_removed(&decoy);
        thread::sleep(Duration::from_secs(1));
        server
    }
}

impl Drop for Crashable {
    fn drop(&mut self) {
        // Only if it is still the process this test started.
        if alive(self.browser) && ps(self.browser, "lstart=,command=") == self.identity {
            kill("-KILL", &[self.browser]);
        }
    }
}

/// Requires another server to keep the directory of a browser that outlived both
/// processes which would have cleaned up, to leave that browser running, and a server
/// started after the browser has ended to remove the directory.
fn assert_kept_until_the_browser_ends(render: Crashable) {
    render.kill_both_cleaners();
    let next = render.start_another_server();
    assert!(render.run.join("profile").is_dir(), "removed while in use");
    assert!(alive(render.browser), "the browser was ended");
    drop(next);
    kill("-KILL", &[render.browser]);
    assert_all_exit(&[render.browser]);
    // A real browser's helpers can outlast it, holding the lock. The third server
    // sweeps only once, so wait for them. Nothing else tries the lock meanwhile.
    let lock = std::fs::File::open(render.run.join("owner.lock")).unwrap();
    wait_for("the lock to be free", Duration::from_secs(15), || {
        lock.try_lock().ok()
    });
    drop(lock);
    let _third = render.start_another_server();
    assert!(!render.run.exists());
}

#[test]
fn a_directory_is_kept_for_as_long_as_an_orphaned_browser_lives() {
    assert_kept_until_the_browser_ends(Crashable::start());
}

#[test]
fn another_server_leaves_a_live_render_alone_even_without_its_guard() {
    let render = Crashable::start();
    kill("-KILL", &[render.guard]);
    assert_all_exit(&[render.guard]);
    let _next = render.start_another_server();
    assert!(alive(render.browser));
    assert!(alive(render.supervisor));
    assert!(render.run.join("profile").is_dir());
    // The first server's exit still cleans up, through the supervisor.
    let (browser, run) = (render.browser, render.run.clone());
    let Crashable { server, .. } = &render;
    kill("-KILL", &[server.child.id()]);
    assert_all_exit(&[browser]);
    assert_removed(&run);
}

#[test]
fn a_server_sweeps_the_temporary_directory_it_was_given() {
    let temporary = tempfile::tempdir().unwrap();
    let left = temporary.path().join("scuttle-run-left");
    std::fs::create_dir(&left).unwrap();
    std::fs::set_permissions(&left, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(left.join("owner.lock"), "").unwrap();
    let _server = Server::start_in(temporary.path(), &[], &[]);
    assert_removed(&left);
}

#[test]
#[ignore = "needs headless Chromium"]
fn an_orphaned_real_browser_ends_with_its_pipe_and_its_directory_is_removed() {
    // A script that never ends keeps the browser busy: only the closing of the
    // DevTools pipe, which the supervisor held, can end it.
    let site = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", site.local_addr().unwrap());
    let (loading, loaded) = channel();
    thread::spawn(move || {
        const PAGE: &str = "<html><body><script>for (;;) {}</script></body></html>";
        for stream in site.incoming() {
            let mut stream = stream.unwrap();
            let _ = std::io::Read::read(&mut stream, &mut [0; 4096]);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                PAGE.len()
            );
            let _ = loading.send(());
        }
    });
    let temporary = tempfile::tempdir().unwrap();
    let server = Server::start_in(temporary.path(), &[], &["SCUTTLE_MCP_BROWSER"]);
    let host = server.child.id();
    let mut waited = false;
    let render = Crashable::render(
        server,
        &url,
        temporary,
        tempfile::tempdir().unwrap(),
        |run| {
            waited = waited || loaded.try_recv().is_ok();
            let profile = format!("--user-data-dir={} ", run.join("profile").display());
            // Only the browser's first process is given the profile.
            waited.then(|| {
                descendants(host)
                    .into_iter()
                    .find(|pid| command_of(*pid).contains(&profile))
            })?
        },
    );
    // Time for the script to start.
    thread::sleep(Duration::from_secs(1));
    let helpers = descendants(render.browser);
    kill("-KILL", &[render.guard, render.supervisor]);
    assert_all_exit(&[render.guard, render.supervisor, render.browser]);
    assert_all_exit(&helpers);
    let _later = render.start_another_server();
    assert_removed(&render.run);
}
