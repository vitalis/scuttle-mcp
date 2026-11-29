//! Keeps a test server apart from the developer's settings and temporary directory.
use std::{path::Path, process::Command};

/// Removes every inherited server setting except those in `keep`, and makes
/// `temporary` the server's temporary directory.
pub fn isolate(command: &mut Command, temporary: &Path, keep: &[&str]) {
    // The server sweeps its temporary directory when it starts.
    let canonical = |path: &Path| path.canonicalize().expect("the directory exists");
    assert_ne!(
        canonical(temporary),
        canonical(&std::env::temp_dir()),
        "a test server needs a temporary directory of its own"
    );
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        if text.starts_with("SCUTTLE_MCP_") && !keep.contains(&text.as_ref()) {
            command.env_remove(&name);
        }
    }
    command.env("TMPDIR", temporary);
}
