//! A real X11 workspace and its accessibility bus, with the AT-SPI registry
//! named by AGENT_WORKSPACE_ATSPI_REGISTRY.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const OVERRIDE: &str = "AGENT_WORKSPACE_ATSPI_REGISTRY";

struct Workspace {
    root: PathBuf,
    registry: PathBuf,
}

impl Workspace {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("awl-a11y-{name}-{}", std::process::id()));
        fs::create_dir_all(&root).expect("create runtime");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).expect("private runtime");
        let registry = root.join("store/org.a11y.atspi.Registry.service");
        Self { root, registry }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_agent-workspace-linux"))
            .args(args)
            .env("XDG_RUNTIME_DIR", &self.root)
            .env(OVERRIDE, &self.registry)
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

    fn start(&self) -> serde_json::Value {
        self.json(&[
            "workspace",
            "start",
            "--id",
            "a11y",
            "--ack-hidden-workspace",
        ])["status"]
            .clone()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        self.run(&["workspace", "stop", "--id", "a11y"]);
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn named_registry_serves_the_accessibility_bus() {
    let workspace = Workspace::new("named");
    let service = "[D-BUS Service]\nName=org.a11y.atspi.Registry\nExec=/bin/false\n";
    fs::create_dir_all(workspace.registry.parent().unwrap()).unwrap();
    fs::write(&workspace.registry, service).unwrap();

    let doctor = workspace.json(&["doctor"]);
    assert_eq!(doctor["runtime"]["accessibility"]["ok"], true);

    let status = workspace.start();
    assert!(status["accessibility_warning"].is_null(), "{status}");
    let runtime = Path::new(status["runtime_dir"].as_str().unwrap());
    assert!(runtime.join("atspi-address").is_file());
    let copied = runtime
        .join("accessibility-services")
        .join(workspace.registry.file_name().unwrap());
    assert_eq!(fs::read_to_string(copied).unwrap(), service);
}

#[test]
fn missing_registry_is_reported_by_doctor_status_and_log() {
    let workspace = Workspace::new("missing");
    let names_path_and_override = |text: &str| {
        assert!(
            text.contains(workspace.registry.to_str().unwrap()),
            "{text}"
        );
        assert!(text.contains(OVERRIDE), "{text}");
    };

    let doctor = workspace.json(&["doctor"]);
    assert_eq!(doctor["runtime"]["accessibility"]["ok"], false);
    names_path_and_override(
        doctor["runtime"]["accessibility"]["detail"]
            .as_str()
            .unwrap(),
    );

    let status = workspace.start();
    names_path_and_override(status["accessibility_warning"].as_str().expect("warning"));
    let runtime = Path::new(status["runtime_dir"].as_str().unwrap());
    assert!(!runtime.join("atspi-address").exists());
    names_path_and_override(&fs::read_to_string(runtime.join("daemon.err.log")).unwrap());
}
