//! `--version` and `-v` print the version and exit without starting the server.
use std::{
    io::Read,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// Runs the server with `flag` and its stdin held open, so it can only finish by
/// exiting on its own.
fn assert_prints_version(flag: &str, settings: &[(&str, &str)]) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_scuttle-mcp"));
    command
        .arg(flag)
        .envs(settings.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let stdin = child.stdin.take();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("{flag} did not exit within 5 s");
        }
        thread::sleep(Duration::from_millis(20));
    };
    drop(stdin);
    let (mut stdout, mut stderr) = (String::new(), String::new());
    let mut pipe = child.stdout.take().unwrap();
    pipe.read_to_string(&mut stdout).unwrap();
    let mut pipe = child.stderr.take().unwrap();
    pipe.read_to_string(&mut stderr).unwrap();
    assert!(status.success(), "{flag}: {status}, stderr: {stderr}");
    assert_eq!(
        stdout,
        format!("scuttle-mcp {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(stderr, "");
}

#[test]
fn the_long_flag_prints_the_version_and_exits() {
    assert_prints_version("--version", &[]);
}

#[test]
fn the_short_flag_prints_the_version_and_exits() {
    assert_prints_version("-v", &[]);
}

#[test]
fn a_setting_that_stops_the_server_does_not_stop_the_version() {
    let broken = [("SCUTTLE_MCP_LOCAL_RENDER", "yes")];
    assert_prints_version("--version", &broken);
    assert_prints_version("-v", &broken);
}

/// The installer's `--uninstall` looks for this text in the file, so that it never has
/// to run the file to know it. Releases already published look for it too.
#[test]
fn the_server_holds_the_marker_the_installer_removes_it_by() {
    let marker: &[u8] = b"scuttle-mcp:installed-server:v1";
    let binary = std::fs::read(env!("CARGO_BIN_EXE_scuttle-mcp")).unwrap();
    assert!(binary.windows(marker.len()).any(|found| found == marker));
}
