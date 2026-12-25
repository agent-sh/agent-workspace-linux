//! Updating the binary must not stop a running MCP server from opening the viewer.
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

fn write_executable(path: &std::path::Path, contents: &[u8]) {
    fs::write(path, contents).expect("write executable");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("make executable");
}

#[test]
fn running_server_opens_the_viewer_after_an_update() {
    let root = std::env::temp_dir().join(format!("awl-update-{}", std::process::id()));
    fs::create_dir_all(&root).expect("create test dir");
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).expect("private runtime dir");
    let binary = root.join("agent-workspace-linux");
    let built = fs::read(env!("CARGO_BIN_EXE_agent-workspace-linux")).expect("read built binary");
    write_executable(&binary, &built);

    let mut server = Command::new(&binary)
        .arg("mcp")
        .env("XDG_RUNTIME_DIR", &root)
        .env("DISPLAY", ":65000")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("AGENT_WORKSPACE_ID")
        .env_remove("AGENT_WORKSPACE_PERMISSIONS")
        .env_remove("AGENT_WORKSPACE_VIEWER_BACKEND")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start MCP server");
    let mut stdin = server.stdin.take().expect("server stdin");
    let mut stdout = BufReader::new(server.stdout.take().expect("server stdout"));
    let mut request = |message: Value| -> Value {
        writeln!(stdin, "{message}").expect("send request");
        if message.get("id").is_none() {
            return Value::Null;
        }
        loop {
            let mut line = String::new();
            assert_ne!(stdout.read_line(&mut line).expect("read response"), 0);
            let response: Value = serde_json::from_str(&line).expect("JSON response");
            if response["id"] == message["id"] {
                return response;
            }
        }
    };
    request(
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "update-test", "version": "1"}
        }}),
    );
    request(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    // The update: a new file takes the place of the one the server runs from.
    let launched = root.join("launched");
    let update = root.join("update");
    write_executable(
        &update,
        format!("#!/bin/sh\necho \"$@\" > '{}'\n", launched.display()).as_bytes(),
    );
    fs::rename(&update, &binary).expect("replace the binary");

    let response = request(
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": "workspace_open_viewer", "arguments": {"id": "updated"}
        }}),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut arguments = String::new();
    while arguments.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        arguments = fs::read_to_string(&launched).unwrap_or_default();
    }
    let _ = server.kill();
    let _ = server.wait();
    fs::remove_dir_all(&root).expect("remove test dir");

    assert!(
        arguments.starts_with("viewer --id updated"),
        "the updated binary was not started as the viewer: {arguments:?}, {response}"
    );
}
