//! What the real server tells a client about itself over stdio.
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

use serde_json::{Value, json};

#[path = "support/environment.rs"]
mod environment;
#[path = "support/shutdown.rs"]
mod shutdown;

/// The server's whole reply to an `initialize` request for `protocol`.
fn initialize(protocol: &str) -> Value {
    let temporary = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_scuttle-mcp"));
    environment::isolate(&mut command, temporary.path(), &[]);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let request = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":protocol,"capabilities":{},"clientInfo":{"name":"test","version":"1"}
    }});
    writeln!(input, "{request}").unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    drop(input);
    shutdown::finish(&mut child);
    serde_json::from_str(&line).unwrap()
}

#[test]
fn initialize_names_this_server_and_its_version() {
    // An older version than the newest, so the reply has to follow the request.
    let protocol = "2025-06-18";
    assert_eq!(
        initialize(protocol)["result"],
        json!({
            "protocolVersion": protocol,
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "scuttle-mcp", "version": env!("CARGO_PKG_VERSION")},
        })
    );
}
