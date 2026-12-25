//! A workspace is ready only once its window manager handles new windows.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Workspace {
    root: PathBuf,
}

impl Workspace {
    fn run(&self, args: &[&str]) -> Output {
        let path = std::env::var("PATH").expect("PATH");
        Command::new(env!("CARGO_BIN_EXE_agent-workspace-linux"))
            .args(args)
            .env("XDG_RUNTIME_DIR", &self.root)
            .env(
                "PATH",
                format!("{}:{path}", self.root.join("bin").display()),
            )
            .env_remove("AGENT_WORKSPACE_ID")
            .env_remove("AGENT_WORKSPACE_RUNTIME_DIR")
            .env_remove("AGENT_WORKSPACE_SOCKET")
            .output()
            .expect("run agent-workspace-linux")
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let output = self.run(args);
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).expect("JSON output")
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        self.run(&["workspace", "stop", "--id", "wm"]);
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn start_waits_for_a_slow_window_manager() {
    let openbox = std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|dir| dir.join("openbox"))
        .find(|path| path.is_file())
        .expect("openbox is installed");
    let root = std::env::temp_dir().join(format!("awl-wm-{}", std::process::id()));
    fs::create_dir_all(root.join("bin")).expect("create runtime");
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).expect("private runtime");
    let workspace = Workspace { root };
    let slow = workspace.root.join("bin/openbox");
    fs::write(
        &slow,
        format!("#!/bin/sh\nsleep 2\nexec {} \"$@\"\n", openbox.display()),
    )
    .expect("write slow openbox");
    fs::set_permissions(&slow, fs::Permissions::from_mode(0o755)).expect("executable");

    let status = workspace.json(&["workspace", "start", "--id", "wm", "--ack-hidden-workspace"])
        ["status"]
        .clone();
    let root_window = Command::new("xprop")
        .args(["-root", "_OPENBOX_PID"])
        .env("DISPLAY", status["display"].as_str().expect("display"))
        .env(
            "XAUTHORITY",
            status["xauthority_path"].as_str().expect("xauthority"),
        )
        .output()
        .expect("run xprop");
    let text = String::from_utf8_lossy(&root_window.stdout);
    assert!(text.contains("_OPENBOX_PID(CARDINAL) = "), "{text}");

    // The window used to check the window manager is gone again.
    let windows = workspace.json(&["workspace", "windows", "--id", "wm", "--all"]);
    assert_eq!(windows["windows"], serde_json::json!([]));
}
