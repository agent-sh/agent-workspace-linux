//! Native COSMIC under a private, software-only Weston headless parent.
//! Kiosk mode disables launch shortcuts; its immutable PATH contains only the
//! authenticated XWayland wrapper and xrdb, never desktop launchers or shells.
use super::private::{bus_address, prepare_child, wait_for, PrivateSession};
use crate::workspace::{
    cleanup_stale_process_pid, command_path_check, DaemonOptions, WorkspaceOutput,
};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::{
    fs,
    io::Read,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            fs::{MetadataExt, PermissionsExt},
            net::UnixStream,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
const ENV_FILE: &str = "cosmic-client.json";
pub(crate) fn blockers() -> Vec<String> {
    ["cosmic-comp",
        "bwrap","weston","Xwayland","xrdb","xauth","dbus-daemon","wl-copy","wl-paste","timeout"].into_iter().filter(|n|!command_path_check(n).ok).map(|n|format!("Install {n} for native COSMIC workspaces (COSMIC 1.0 with EI text input, Weston headless kiosk shell). ")).collect()
}
/// The variable a cosmic-comp build with offscreen winit outputs reads:
/// `WIDTHxHEIGHT[,WIDTHxHEIGHT...]`, one offscreen output each.
const VIRTUAL_OUTPUTS_ENV: &str = "COSMIC_WINIT_VIRTUAL_OUTPUTS";
/// Overrides where `scripts/cosmic_extras.sh` installed its builds.
const EXTRAS_PREFIX_ENV: &str = "AGENT_WORKSPACE_COSMIC_PREFIX";
/// The portal services a session started, for stale cleanup after a crash.
const PORTAL_CHILDREN_FILE: &str = "portal-children.json";
/// Runs a portal service inside its sandbox; see [`portal_child`].
pub(crate) const PORTAL_CHILD_COMMAND: &str = "__cosmic-portal-child";

/// The user prefix holding what a distribution may not ship: a cosmic-comp
/// with offscreen winit outputs and xdg-desktop-portal-cosmic. The user
/// chooses and supplies both, as binaries or as source to build.
fn extras_prefix() -> Option<PathBuf> {
    std::env::var_os(EXTRAS_PREFIX_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".local/opt/agent-workspace-linux-cosmic"))
        })
}

/// Whether a compositor binary reads the virtual-output variable. Stock
/// cosmic-comp creates exactly one output on every backend usable here.
fn supports_virtual_outputs(path: &Path) -> bool {
    use std::{collections::HashMap, sync::Mutex, time::SystemTime};
    type Seen = HashMap<(PathBuf, u64, Option<SystemTime>), bool>;
    static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    let key = (path.to_owned(), metadata.len(), metadata.modified().ok());
    let mut seen = SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *seen
        .get_or_insert_with(HashMap::new)
        .entry(key)
        .or_insert_with(|| {
            fs::read(path).is_ok_and(|bytes| {
                let needle = VIRTUAL_OUTPUTS_ENV.as_bytes();
                bytes.windows(needle.len()).any(|window| window == needle)
            })
        })
}

/// The compositor for a session with more than one output: the build in the
/// extras prefix, or the installed one once it has the same support.
fn virtual_output_compositor_in(prefix: Option<&Path>, system: Option<PathBuf>) -> Option<PathBuf> {
    prefix
        .map(|prefix| prefix.join("bin/cosmic-comp"))
        .into_iter()
        .chain(system)
        .find(|path| supports_virtual_outputs(path))
}
fn virtual_output_compositor() -> Option<PathBuf> {
    virtual_output_compositor_in(extras_prefix().as_deref(), executable("cosmic-comp").ok())
}

pub(crate) fn multi_output_blockers() -> Vec<String> {
    if virtual_output_compositor().is_some() {
        return Vec::new();
    }
    vec![format!(
        "More than one COSMIC output needs a cosmic-comp build with offscreen winit outputs, \
         which this project does not contain, distribute or point to: the choice of build is \
         yours. Put a compositor binary that reads {VIRTUAL_OUTPUTS_ENV} at {}, or build a \
         source directory of your own with COSMIC_COMP_SRC=DIR scripts/cosmic_extras.sh comp.",
        extras_prefix()
            .unwrap_or_else(|| PathBuf::from("$AGENT_WORKSPACE_COSMIC_PREFIX"))
            .join("bin/cosmic-comp")
            .display()
    )]
}

/// The programs of a private desktop portal.
#[derive(Debug)]
struct PortalParts {
    pipewire: PathBuf,
    wireplumber: PathBuf,
    permission_store: PathBuf,
    frontend: PathBuf,
    backend: PathBuf,
    /// The backend's `cosmic.portal` description.
    description: PathBuf,
}

/// The portal services are not on PATH; distributions keep them in one of these.
const SERVICE_DIRS: [&str; 2] = ["/usr/libexec", "/usr/lib"];

fn portal_parts_in(
    prefix: Option<&Path>,
    service_dirs: &[&Path],
    on_path: impl Fn(&str) -> Option<PathBuf>,
) -> std::result::Result<PortalParts, Vec<String>> {
    let mut missing = Vec::new();
    let mut need = |name: &str, found: bool, hint: &str| {
        if !found {
            missing.push(format!("{hint} {name} for the COSMIC workspace portal."));
        }
    };
    let service = |name: &str| {
        service_dirs
            .iter()
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    };
    let pipewire = on_path("pipewire");
    need("pipewire", pipewire.is_some(), "Install");
    let wireplumber = on_path("wireplumber");
    need("wireplumber", wireplumber.is_some(), "Install");
    let permission_store = service("xdg-permission-store");
    need(
        "xdg-permission-store (xdg-desktop-portal)",
        permission_store.is_some(),
        "Install",
    );
    let frontend = service("xdg-desktop-portal");
    need("xdg-desktop-portal", frontend.is_some(), "Install");
    // Each backend ships its description under share, beside its program.
    let backend = prefix
        .map(|prefix| prefix.join("libexec"))
        .into_iter()
        .chain(service_dirs.iter().map(|dir| dir.to_path_buf()))
        .find_map(|dir| {
            let backend = dir.join("xdg-desktop-portal-cosmic");
            let description = dir
                .parent()?
                .join("share/xdg-desktop-portal/portals/cosmic.portal");
            (backend.is_file() && description.is_file()).then_some((backend, description))
        });
    need(
        "xdg-desktop-portal-cosmic (COSMIC_PORTAL_SRC=DIR scripts/cosmic_extras.sh portal builds \
         a source directory of your own)",
        backend.is_some(),
        "Install or build",
    );
    match (pipewire, wireplumber, permission_store, frontend, backend) {
        (
            Some(pipewire),
            Some(wireplumber),
            Some(permission_store),
            Some(frontend),
            Some((backend, description)),
        ) => Ok(PortalParts {
            pipewire,
            wireplumber,
            permission_store,
            frontend,
            backend,
            description,
        }),
        _ => Err(missing),
    }
}
fn portal_parts() -> std::result::Result<PortalParts, Vec<String>> {
    let dirs = SERVICE_DIRS.map(Path::new);
    portal_parts_in(extras_prefix().as_deref(), &dirs, |name| {
        executable(name).ok()
    })
}

pub(crate) fn portal_blockers() -> Vec<String> {
    portal_parts().err().unwrap_or_default()
}

/// WirePlumber must not open the user's sound cards, Bluetooth or cameras.
const WIREPLUMBER_NO_HARDWARE: &str = "wireplumber.profiles = {
  main = {
    hardware.audio = disabled
    hardware.bluetooth = disabled
    hardware.video-capture = disabled
  }
}
";

fn client_environment(runtime: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(runtime.join(ENV_FILE))?)?)
}
pub(crate) fn wayland_socket(runtime: &Path) -> Result<PathBuf> {
    let env = client_environment(runtime)?;
    let socket = env["WAYLAND_DISPLAY"]
        .as_str()
        .context("COSMIC did not publish a Wayland socket")?;
    if socket.contains('/') || !socket.starts_with("wayland-") {
        bail!("invalid private COSMIC socket name");
    }
    Ok(runtime.join(socket))
}
pub(crate) fn configure_process_environment(
    command: &mut Command,
    runtime: &Path,
    display: &str,
    xauthority: &Path,
) {
    crate::launch::scrub_host_session_environment(command);
    command
        .env("XDG_RUNTIME_DIR", runtime)
        .env("DBUS_SESSION_BUS_ADDRESS", bus_address(runtime))
        .env(
            "DBUS_SYSTEM_BUS_ADDRESS",
            super::private::socket_address(&runtime.join("system-bus")),
        )
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_CURRENT_DESKTOP", "COSMIC")
        .env("XDG_SESSION_DESKTOP", "COSMIC")
        .env("XDG_CONFIG_HOME", runtime.join("session-config"))
        .env("XDG_DATA_HOME", runtime.join("session-data"))
        .env("XDG_CACHE_HOME", runtime.join("session-cache"))
        .env_remove(VIRTUAL_OUTPUTS_ENV)
        .env("GDK_BACKEND", "wayland")
        .env("QT_QPA_PLATFORM", "wayland")
        .env("SDL_VIDEODRIVER", "wayland")
        .env("CLUTTER_BACKEND", "wayland")
        .env("MOZ_ENABLE_WAYLAND", "1")
        .env("ELECTRON_OZONE_PLATFORM_HINT", "wayland")
        .env("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1")
        .env("NO_AT_BRIDGE", "0")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("COSMIC_SESSION_SOCK")
        .env_remove("AGENT_WORKSPACE_COSMIC_GUARD_FD")
        .env_remove("AGENT_WORKSPACE_XWAYLAND_BACKEND")
        .env_remove("NOTIFY_SOCKET");
    if let Ok(socket) = wayland_socket(runtime) {
        command.env("WAYLAND_DISPLAY", socket.file_name().unwrap());
    } else {
        command.env_remove("WAYLAND_DISPLAY");
    }
    if let Ok(address) = fs::read_to_string(runtime.join("atspi-address")) {
        command.env("AT_SPI_BUS_ADDRESS", address.trim());
    }
    if display.is_empty() {
        command.env_remove("DISPLAY").env_remove("XAUTHORITY");
    } else {
        command
            .env("DISPLAY", display)
            .env("XAUTHORITY", xauthority);
    }
}
pub(crate) fn control(runtime: &Path, operation: &str, args: &Value) -> Result<Value> {
    let endpoint = if operation == "input" {
        bus_address(runtime)
    } else {
        wayland_socket(runtime)?.to_string_lossy().into_owned()
    };
    run_helper(runtime, &endpoint, operation, args, |_| {})
}
/// Whether keyboard focus is on an XWayland client.
pub(crate) fn x11_keyboard_focus(runtime: &Path, display: &str, xauthority: &Path) -> Result<bool> {
    if display.is_empty() {
        return Ok(false);
    }
    run_helper(runtime, "xwayland", "x11-focus", &json!({}), |command| {
        command
            .env("DISPLAY", display)
            .env("XAUTHORITY", xauthority);
    })?["x11"]
        .as_bool()
        .context("COSMIC XWayland focus unavailable")
}
fn run_helper(
    runtime: &Path,
    endpoint: &str,
    operation: &str,
    args: &Value,
    prepare: impl FnOnce(&mut Command),
) -> Result<Value> {
    let mut command = Command::new("timeout");
    configure_process_environment(&mut command, runtime, "", &runtime.join("Xauthority"));
    command
        .args(["--kill-after=1s", "8s"])
        .arg(crate::workspace::daemon_executable_path()?)
        .args([
            "__cosmic-control",
            endpoint,
            operation,
            &serde_json::to_string(args)?,
        ]);
    prepare(&mut command);
    let result = command.output().context("run COSMIC control helper")?;
    if !result.status.success() {
        bail!(
            "COSMIC {operation} failed ({}): {}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
    }
    Ok(serde_json::from_slice(&result.stdout)?)
}
pub(crate) fn helper(args: &[String]) -> Result<()> {
    let endpoint = args.first().context("COSMIC endpoint missing")?;
    let operation = args.get(1).context("COSMIC operation missing")?;
    let args: Value = serde_json::from_str(args.get(2).context("COSMIC arguments missing")?)?;
    let value = if operation == "input" {
        crate::desktop::cosmic_input::run(endpoint, &args)?
    } else if operation == "x11-focus" {
        crate::desktop::cosmic::x11_focus_probe()?
    } else {
        crate::desktop::cosmic_protocol::run(Path::new(endpoint), operation, &args)?
    };
    println!("{}", value);
    Ok(())
}
pub(crate) fn session_guard(path: &Path) -> Result<()> {
    let private_path = std::env::var_os("PATH").context("private COSMIC PATH missing")?;
    let private_path = Path::new(&private_path);
    if std::env::split_paths(private_path).count() != 1 {
        bail!("COSMIC PATH must contain only its private launcher directory");
    }
    let probe = private_path.join("cosmic-settings");
    if fs::write(&probe, b"launcher isolation probe").is_ok() {
        let _ = fs::remove_file(&probe);
        bail!("COSMIC launcher directory is writable inside the compositor namespace");
    }
    if Command::new("/bin/sh")
        .args(["-c", "cosmic-settings accessibility-magnifier"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success()
    {
        bail!("COSMIC magnifier settings launcher escaped the private PATH");
    }
    let value = json!({"WAYLAND_DISPLAY":std::env::var("WAYLAND_DISPLAY")?,"DISPLAY":std::env::var("DISPLAY").unwrap_or_default(),"launcher_restricted":true});
    let staging = path.with_extension("staging");
    fs::write(&staging, serde_json::to_vec(&value)?)?;
    fs::rename(staging, path)?;
    // Closing the parent endpoint exits the kiosk child. COSMIC then follows
    // its normal shutdown path and releases its Wayland and XWayland sockets.
    let fd = std::env::var("AGENT_WORKSPACE_COSMIC_GUARD_FD")?.parse::<i32>()?;
    if fd < 3 {
        bail!("invalid COSMIC lifetime descriptor");
    }
    let mut lifetime = unsafe { UnixStream::from_raw_fd(fd) };
    let mut byte = [0u8; 1];
    if lifetime.read(&mut byte)? != 0 {
        bail!("unexpected COSMIC lifetime message");
    }
    Ok(())
}
fn executable(name: &str) -> Result<PathBuf> {
    let check = command_path_check(name);
    if !check.ok {
        bail!("missing COSMIC dependency {name}");
    }
    Ok(fs::canonicalize(check.detail)?)
}
const XWAYLAND_CONFIG_FD: i32 = 198;
fn xwayland_config() -> Result<(PathBuf, Value)> {
    let path = format!("/proc/self/fd/{XWAYLAND_CONFIG_FD}");
    let config: Value = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("read COSMIC launcher config from {path}"))?,
    )?;
    let authority = config["authority"]
        .as_str()
        .context("COSMIC Xauthority path missing")?;
    let runtime = Path::new(authority)
        .parent()
        .context("COSMIC runtime directory missing")?
        .to_owned();
    Ok((runtime, config))
}
pub(crate) fn xwayland() -> Result<()> {
    let log = xwayland_config()
        .ok()
        .map(|(runtime, _)| runtime.join("xwayland.log"));
    let result = xwayland_exec();
    if let Err(error) = result {
        if let Some(log) = log {
            use std::io::Write as _;
            if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(log) {
                let _ = writeln!(file, "COSMIC XWayland dispatch failed: {error:#}");
            }
        }
        return Err(error);
    }
    Ok(())
}
fn xwayland_exec() -> Result<()> {
    if std::env::var("AGENT_WORKSPACE_XWAYLAND_BACKEND").is_ok_and(|v| v != "cosmic") {
        bail!("Xwayland argv0 dispatch has the wrong backend discriminator");
    }
    let (runtime, config) = xwayland_config()?;
    if config["backend"] != "cosmic" {
        bail!("Xwayland launcher is not configured for COSMIC");
    }
    let authority = config["authority"].as_str().unwrap();
    if std::env::var("XAUTHORITY").is_ok_and(|value| value != authority) {
        bail!("COSMIC Xauthority does not match the launcher configuration");
    }
    let executable = config["executable"]
        .as_str()
        .context("COSMIC XWayland executable missing")?;
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if args.iter().any(|arg| arg == "-ac" || arg == "-auth") {
        bail!("COSMIC XWayland authorization cannot be overridden");
    }
    // An X server given an unreadable or empty -auth file has no cookie to
    // check. Refuse to start rather than run a display without authorization.
    let metadata = fs::metadata(authority).context("COSMIC Xauthority file is unreadable")?;
    if !metadata.is_file()
        || metadata.len() == 0
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        bail!("COSMIC Xauthority file must be a non-empty private file owned by the workspace");
    }
    let stderr = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(runtime.join("xwayland.log"))?;
    let mut command = Command::new(executable);
    command
        .args(args)
        .arg("-auth")
        .arg(authority)
        .stderr(Stdio::from(stderr));
    // The compositor does not pass its environment on to XWayland.
    super::private::use_mesa_egl(&mut command);
    let error = command.exec();
    Err(error).context("exec authenticated COSMIC XWayland")
}
fn set_cookie(authority: &Path, display: &str, cookie: &str) -> Result<()> {
    let result = Command::new("xauth")
        .args(["-f"])
        .arg(authority)
        .args(["add", display, "MIT-MAGIC-COOKIE-1", cookie])
        .output()?;
    if !result.status.success() {
        bail!(
            "initialize COSMIC XWayland authorization: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    fs::set_permissions(authority, fs::Permissions::from_mode(0o600))?;
    Ok(())
}
/// One append-mode file for both streams, so neither overwrites the other.
fn log_file(path: &Path) -> Result<(Stdio, Stdio)> {
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.set_len(0)?;
    Ok((Stdio::from(file.try_clone()?), Stdio::from(file)))
}
/// Copy the allowlisted launcher into a separate, read-only mount. A network-only
/// client can write host files, so permissions on the host PATH directory alone
/// are insufficient. Neither chmod nor replacing that directory changes this copy.
fn compositor_namespace(runtime: &Path, wrapper: Option<&Path>) -> Result<Command> {
    let mut command = Command::new(executable("bwrap")?);
    command.args([
        "--bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--die-with-parent",
    ]);
    let destination = runtime.join(if wrapper.is_some() {
        "cosmic-bin"
    } else {
        "parent-bin"
    });
    if wrapper.is_none() {
        // --die-with-parent stops Weston only from inside a PID namespace;
        // without one Weston outlives a crashed daemon. cosmic-comp keeps the
        // host PID view for client credentials and exits with its guard socket.
        command.arg("--unshare-pid");
    }
    command.arg("--tmpfs").arg(&destination);
    if let Some(wrapper) = wrapper {
        let file = fs::File::open(wrapper)?;
        let config = fs::File::open(wrapper.with_file_name("xwayland.json"))?;
        command
            .args(["--perms", "0500", "--ro-bind-data"])
            .arg(file.as_raw_fd().to_string())
            .arg(destination.join("Xwayland"))
            .args(["--perms", "0400", "--ro-bind-data"])
            .arg(config.as_raw_fd().to_string())
            .arg(destination.join("xwayland.json"));
        command
            .arg("--ro-bind")
            .arg(executable("xrdb")?)
            .arg(destination.join("xrdb"));
        unsafe {
            command.pre_exec(move || {
                for fd in [file.as_raw_fd(), config.as_raw_fd()] {
                    if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                if libc::dup2(config.as_raw_fd(), XWAYLAND_CONFIG_FD) < 0
                    || libc::fcntl(XWAYLAND_CONFIG_FD, libc::F_SETFD, 0) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    command.arg("--remount-ro").arg(&destination).arg("--");
    Ok(command)
}

pub(crate) struct CosmicSession {
    private: PrivateSession,
    /// The private portal's services, in start order.
    portal: Vec<Child>,
    outputs: Vec<WorkspaceOutput>,
    parent: Option<Child>,
    lifetime: Option<UnixStream>,
    runtime: PathBuf,
    stopped: bool,
    xwayland_files: Vec<(PathBuf, u64, u64)>,
    xwayland_lock_pid: Option<u32>,
}
impl CosmicSession {
    pub(crate) fn start(options: &mut DaemonOptions) -> Result<Self> {
        if options.width == 0 || options.height == 0 {
            bail!("workspace dimensions must be positive");
        }
        let runtime = &options.runtime_dir;
        for name in [
            "session-home",
            "session-config",
            "session-data",
            "session-cache",
            "session-state",
            "cosmic-bin",
            "parent-bin",
        ] {
            fs::create_dir_all(runtime.join(name))?;
        }
        let env_file = runtime.join(ENV_FILE);
        if env_file.exists() {
            fs::remove_file(&env_file)?;
        }
        if options.xauthority_path.exists() {
            fs::remove_file(&options.xauthority_path)?;
        }
        let mut random = [0u8; 16];
        fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
        let cookie = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        set_cookie(&options.xauthority_path, ":0", &cookie)?;
        let bin = runtime.join("cosmic-bin");
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700))?;
        // This directory is never a client sandbox resource. Clear only owned files.
        for entry in fs::read_dir(&bin)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                bail!("unexpected directory in private COSMIC PATH");
            }
            fs::remove_file(entry.path())?;
        }
        let xwayland = executable("Xwayland")?;
        std::os::unix::fs::symlink(
            crate::workspace::daemon_executable_path()?,
            bin.join("Xwayland"),
        )?;
        std::os::unix::fs::symlink(executable("xrdb")?, bin.join("xrdb"))?;
        fs::write(
            bin.join("xwayland.json"),
            serde_json::to_vec(&json!({
                "backend": "cosmic",
                "executable": xwayland,
                "authority": options.xauthority_path,
            }))?,
        )?;
        fs::set_permissions(bin.join("xwayland.json"), fs::Permissions::from_mode(0o400))?;
        // The compositor never uses this directory directly: Bubblewrap copies
        // its files into a read-only mount. It stays writable by the owner so
        // stop and stale cleanup can remove the runtime.
        // No cosmic-session, panels, settings service, portal launcher or system bus.
        let mut private = PrivateSession::start(
            runtime,
            |c| configure_process_environment(c, runtime, "", &options.xauthority_path),
            "",
        )?;
        private.start_system_bus(runtime, |c| {
            configure_process_environment(c, runtime, "", &options.xauthority_path)
        })?;
        let mut session = Self {
            private,
            portal: Vec::new(),
            outputs: Vec::new(),
            parent: None,
            lifetime: None,
            runtime: runtime.to_owned(),
            stopped: false,
            xwayland_files: vec![],
            xwayland_lock_pid: None,
        };
        let parent_socket = runtime.join("cosmic-parent");
        if parent_socket.exists() {
            fs::remove_file(&parent_socket)?;
        }
        let mut parent = compositor_namespace(runtime, None)?;
        parent.arg(executable("weston")?);
        configure_process_environment(&mut parent, runtime, "", &options.xauthority_path);
        parent
            .env("HOME", runtime.join("session-home"))
            .env("PATH", runtime.join("parent-bin"))
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env_remove("WAYLAND_DISPLAY")
            .args([
                "--backend=headless-backend.so",
                "--renderer=gl",
                "--shell=kiosk-shell.so",
                "--idle-time=0",
                "--no-config",
                "--socket=cosmic-parent",
            ])
            .arg(format!("--width={}", options.width))
            .arg(format!("--height={}", options.height));
        super::private::use_mesa_egl(&mut parent);
        prepare_child(&mut parent);
        let (stdout, stderr) = log_file(&runtime.join("cosmic-parent.log"))?;
        parent.stdout(stdout).stderr(stderr);
        session.parent = Some(parent.spawn()?);
        wait_for(
            Duration::from_secs(10),
            || {
                // Observe without reaping, so shutdown's group signals cannot
                // reach a recycled process group.
                if let super::private::UnreapedExit::Exited(status) =
                    super::private::unreaped_exit(session.parent.as_ref().unwrap().id())
                {
                    bail!("private COSMIC parent exited: {status}");
                }
                Ok(parent_socket.exists())
            },
            "private COSMIC Wayland parent",
        )?;
        let mut compositor = compositor_namespace(runtime, Some(&bin.join("Xwayland")))?;
        let extra_outputs = &options.extras.outputs;
        compositor.arg(if extra_outputs.is_empty() {
            executable("cosmic-comp")?
        } else {
            fs::canonicalize(
                virtual_output_compositor().with_context(|| multi_output_blockers().join(" "))?,
            )?
        });
        configure_process_environment(&mut compositor, runtime, "", &options.xauthority_path);
        if !extra_outputs.is_empty() {
            compositor.env(
                VIRTUAL_OUTPUTS_ENV,
                extra_outputs
                    .iter()
                    .map(|output| format!("{}x{}", output.width, output.height))
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
        compositor
            .env("HOME", runtime.join("session-home"))
            .env("PATH", &bin)
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("COSMIC_BACKEND", "winit")
            .env("WINIT_UNIX_BACKEND", "wayland")
            .env("WAYLAND_DISPLAY", "cosmic-parent")
            .env("XAUTHORITY", &options.xauthority_path)
            .env("AGENT_WORKSPACE_XWAYLAND_BACKEND", "cosmic")
            .arg(crate::workspace::daemon_executable_path()?)
            .arg("__cosmic-session-guard")
            .arg(&env_file);
        let (lifetime, guard) = UnixStream::pair()?;
        compositor.env(
            "AGENT_WORKSPACE_COSMIC_GUARD_FD",
            guard.as_raw_fd().to_string(),
        );
        unsafe {
            compositor.pre_exec(move || {
                if libc::fcntl(guard.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        session.lifetime = Some(lifetime);
        super::private::use_mesa_egl(&mut compositor);
        prepare_child(&mut compositor);
        let (stdout, stderr) = log_file(&runtime.join("cosmic.log"))?;
        compositor.stdout(stdout).stderr(stderr);
        session.private.compositor = Some(compositor.spawn()?);
        wait_for(
            Duration::from_secs(20),
            || {
                let pid = session.private.compositor.as_ref().unwrap().id();
                if let super::private::UnreapedExit::Exited(status) =
                    super::private::unreaped_exit(pid)
                {
                    bail!("private COSMIC compositor exited: {status}; inspect cosmic.log");
                }
                Ok(env_file.exists())
            },
            "native COSMIC readiness",
        )?;
        options.display = client_environment(runtime)?["DISPLAY"]
            .as_str()
            .context("COSMIC client display missing")?
            .to_owned();
        if options.display.is_empty() {
            bail!("COSMIC did not start authenticated XWayland");
        }
        set_cookie(&options.xauthority_path, &options.display, &cookie)?;
        let number = options
            .display
            .strip_prefix(':')
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .context("invalid COSMIC XWayland display")?;
        let lock = PathBuf::from(format!("/tmp/.X{number}-lock"));
        session.xwayland_lock_pid = fs::read_to_string(&lock)
            .ok()
            .and_then(|s| s.trim().parse().ok());
        for path in [PathBuf::from(format!("/tmp/.X11-unix/X{number}")), lock] {
            let metadata = fs::symlink_metadata(&path)?;
            session
                .xwayland_files
                .push((path, metadata.dev(), metadata.ino()));
        }

        let snapshot = if options.extras.outputs.is_empty() {
            control(runtime, "scale", &json!({"scale":options.session.scale}))?;
            control(runtime, "snapshot", &json!({}))?
        } else {
            let requested = std::iter::once((options.width, options.height, options.session.scale))
                .chain(
                    options
                        .extras
                        .outputs
                        .iter()
                        .map(|output| (output.width, output.height, output.scale)),
                )
                .collect::<Vec<_>>();
            let scales = requested.iter().map(|r| r.2).collect::<Vec<_>>();
            control(runtime, "scale", &json!({"scales":scales}))?;
            let snapshot = control(runtime, "snapshot", &json!({}))?;
            let outputs: Vec<WorkspaceOutput> = serde_json::from_value(snapshot["outputs"].clone())
                .context("COSMIC outputs unavailable")?;
            check_outputs(&requested, &outputs)?;
            session.outputs = outputs;
            snapshot
        };
        let scale = snapshot["scale"]
            .as_f64()
            .context("COSMIC scale unavailable")?;
        if (scale - options.session.scale).abs() > 0.5 / 256. {
            bail!("COSMIC did not apply requested output scale");
        }
        options.session.scale = scale;
        options.width = snapshot["width"]
            .as_u64()
            .context("COSMIC width unavailable")? as u32;
        options.height = snapshot["height"]
            .as_u64()
            .context("COSMIC height unavailable")? as u32;
        // Probe input before advertising a ready desktop. No synthesized events.
        control(runtime, "input", &json!([]))?;
        if options.extras.portal {
            session.start_portal(&options.xauthority_path)?;
        }
        Ok(session)
    }
    pub(crate) fn pid(&self) -> Option<u32> {
        self.private.pid()
    }
    pub(crate) fn outputs(&self) -> Vec<WorkspaceOutput> {
        self.outputs.clone()
    }
    /// PipeWire, WirePlumber, the permission store, the COSMIC portal backend
    /// and the portal frontend, on the workspace's own buses and runtime
    /// directory. The session bus activates nothing, so each is started here.
    /// PipeWire, WirePlumber and the backend get a private `/dev` like the
    /// compositor's: no sound card, camera, input or DRM device exists for
    /// them to open.
    fn start_portal(&mut self, xauthority: &Path) -> Result<()> {
        let parts = portal_parts().map_err(|missing| anyhow::anyhow!(missing.join(" ")))?;
        let runtime = self.runtime.clone();
        let config = runtime.join("session-config");
        let wireplumber = config.join("wireplumber/wireplumber.conf.d");
        fs::create_dir_all(&wireplumber)?;
        fs::write(
            wireplumber.join("90-no-hardware.conf"),
            WIREPLUMBER_NO_HARDWARE,
        )?;
        fs::create_dir_all(config.join("xdg-desktop-portal"))?;
        fs::write(
            config.join("xdg-desktop-portal/portals.conf"),
            "[preferred]\ndefault=cosmic\n",
        )?;
        // Only the COSMIC backend: the host's other portal backends stay unknown.
        let descriptions = runtime.join("portal-descriptions");
        fs::create_dir_all(&descriptions)?;
        fs::copy(&parts.description, descriptions.join("cosmic.portal"))?;
        let bus = zbus::blocking::connection::Builder::address(bus_address(&runtime).as_str())?
            .method_timeout(Duration::from_secs(3))
            .build()?;
        let owned = |name: &str| -> Result<bool> {
            Ok(bus
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "NameHasOwner",
                    &(name,),
                )?
                .body()
                .deserialize()?)
        };
        let pipewire_socket = runtime.join("pipewire-0");
        for stale in [
            "pipewire-0",
            "pipewire-0.lock",
            "pipewire-0-manager",
            "pipewire-0-manager.lock",
        ] {
            let _ = fs::remove_file(runtime.join(stale));
        }
        let mut recorded = Vec::new();
        let services: [(&str, &Path, Option<&str>); 5] = [
            ("pipewire", &parts.pipewire, None),
            ("wireplumber", &parts.wireplumber, None),
            (
                "permission-store",
                &parts.permission_store,
                Some("org.freedesktop.impl.portal.PermissionStore"),
            ),
            (
                "backend",
                &parts.backend,
                Some("org.freedesktop.impl.portal.desktop.cosmic"),
            ),
            (
                "frontend",
                &parts.frontend,
                Some("org.freedesktop.portal.Desktop"),
            ),
        ];
        for (name, program, bus_name) in services {
            // The frontend identifies a caller through /proc/PID/root, which a
            // user namespace may not open; it runs as a plain process and
            // opens no devices itself. The others get a private /dev.
            let mut command = if name == "frontend" {
                Command::new(program)
            } else {
                // bwrap's --die-with-parent does not reach the service: it
                // survived a killed daemon. The service arms its own
                // parent-death signal through `portal_child` instead.
                let mut command = Command::new(executable("bwrap")?);
                command
                    .args(["--bind", "/", "/", "--dev", "/dev", "--proc", "/proc"])
                    .args(["--die-with-parent", "--"])
                    .arg(crate::workspace::daemon_executable_path()?)
                    .arg(PORTAL_CHILD_COMMAND)
                    .arg(std::process::id().to_string())
                    .arg(program);
                command
            };
            configure_process_environment(&mut command, &runtime, "", xauthority);
            command
                .env("HOME", runtime.join("session-home"))
                .env("XDG_STATE_HOME", runtime.join("session-state"))
                .env("XDG_DESKTOP_PORTAL_DIR", &descriptions)
                // Portal screenshots are written to the temporary directory.
                .env("TMPDIR", runtime.join("session-cache"))
                .env("LIBGL_ALWAYS_SOFTWARE", "1");
            super::private::use_mesa_egl(&mut command);
            prepare_child(&mut command);
            let log = format!("portal-{name}.log");
            let (stdout, stderr) = log_file(&runtime.join(&log))?;
            command.stdout(stdout).stderr(stderr);
            self.portal.push(
                command
                    .spawn()
                    .with_context(|| format!("start portal {name}"))?,
            );
            let pid = self.portal.last().unwrap().id();
            // Recorded before the service is ready: a daemon killed from here
            // on leaves a record for `workspace cleanup`.
            recorded.push(PortalChild {
                name: name.to_owned(),
                pid,
            });
            fs::write(
                runtime.join(PORTAL_CHILDREN_FILE),
                serde_json::to_vec(&recorded)?,
            )?;
            wait_for(
                Duration::from_secs(15),
                || {
                    if let super::private::UnreapedExit::Exited(status) =
                        super::private::unreaped_exit(pid)
                    {
                        bail!("COSMIC portal {name} exited: {status}; inspect {log}");
                    }
                    match (name, bus_name) {
                        ("pipewire", _) => Ok(pipewire_socket.exists()),
                        (_, Some(bus_name)) => owned(bus_name),
                        // WirePlumber has no readiness signal the portal needs.
                        _ => Ok(true),
                    }
                },
                &format!("COSMIC portal {name}"),
            )?;
        }
        Ok(())
    }
    pub(crate) fn shutdown(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        // The portal's services are clients of the compositor and the bus.
        while let Some(mut child) = self.portal.pop() {
            let group = -(child.id() as i32);
            unsafe {
                libc::kill(group, libc::SIGTERM);
            }
            let _ = wait_for(
                Duration::from_secs(2),
                || {
                    Ok(!matches!(
                        super::private::unreaped_exit(child.id()),
                        super::private::UnreapedExit::Running
                    ))
                },
                "COSMIC portal stop",
            );
            unsafe {
                libc::kill(group, libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_file(self.runtime.join(PORTAL_CHILDREN_FILE));
        self.lifetime.take();
        let socket = wayland_socket(&self.runtime).ok();
        if let Some(pid) = self
            .private
            .compositor
            .as_ref()
            .map(std::process::Child::id)
        {
            // Leave the leader unreaped so the group signal in
            // `private.shutdown` cannot reach a recycled process group.
            let _ = wait_for(
                Duration::from_secs(3),
                || {
                    if let Some(socket) = socket.as_ref() {
                        let _ = UnixStream::connect(socket);
                    }
                    Ok(!matches!(
                        super::private::unreaped_exit(pid),
                        super::private::UnreapedExit::Running
                    ))
                },
                "COSMIC graceful stop",
            );
        }
        self.private.shutdown();
        if let Some(mut parent) = self.parent.take() {
            // Signal the group: Weston survives the death of its bwrap
            // supervisor despite --die-with-parent. The unreaped leader keeps
            // the group number from being recycled before the SIGKILL.
            let group = -(parent.id() as i32);
            unsafe {
                libc::kill(group, libc::SIGTERM);
            }
            let _ = wait_for(
                Duration::from_secs(3),
                || {
                    Ok(!matches!(
                        super::private::unreaped_exit(parent.id()),
                        super::private::UnreapedExit::Running
                    ))
                },
                "COSMIC parent stop",
            );
            unsafe {
                libc::kill(group, libc::SIGKILL);
            }
            let _ = parent.kill();
            let _ = parent.wait();
        }
        // Smithay owns these paths rather than XWayland itself. A compositor
        // terminated through its namespace supervisor can leave them behind.
        // Never remove a reused display or any socket outside this exact lease.
        let owner_gone = self.xwayland_lock_pid.is_some_and(|pid| {
            let gone = (unsafe { libc::kill(pid as i32, 0) < 0 })
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            let exited = fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .is_some_and(|s| {
                    s.rsplit_once(") ").is_some_and(|(_, tail)| {
                        matches!(tail.as_bytes().first(), Some(b'Z' | b'X'))
                    })
                });
            gone || exited
        });
        if owner_gone {
            for (path, dev, ino) in self.xwayland_files.drain(..) {
                if fs::symlink_metadata(&path).is_ok_and(|m| m.dev() == dev && m.ino() == ino) {
                    let _ = fs::remove_file(path);
                }
            }
        }
        // bwrap may terminate the nested process before its socket destructors
        // run. These paths belong only to this stopped workspace, never /tmp.
        for path in socket
            .into_iter()
            .chain(std::iter::once(self.runtime.join("cosmic-parent")))
        {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(path.with_extension("lock"));
        }
    }
}
impl Drop for CosmicSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}
/// The compositor must have created every requested output at its size and scale.
fn check_outputs(requested: &[(u32, u32, f64)], outputs: &[WorkspaceOutput]) -> Result<()> {
    if outputs.len() != requested.len() {
        bail!(
            "COSMIC has {} outputs, not the {} requested",
            outputs.len(),
            requested.len()
        );
    }
    for (index, ((width, height, scale), output)) in requested.iter().zip(outputs).enumerate() {
        // The first output's size comes from the parent and is read back as it is.
        if index > 0 && (output.width, output.height) != (*width, *height) {
            bail!(
                "COSMIC output {} is {}x{}, not the requested {width}x{height}",
                output.name,
                output.width,
                output.height
            );
        }
        if (output.scale - scale).abs() > 0.5 / 256. {
            bail!(
                "COSMIC did not apply scale {scale} to output {}",
                output.name
            );
        }
    }
    Ok(())
}

/// One portal service: the leader of its own process group.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct PortalChild {
    name: String,
    pid: u32,
}

/// Runs as the sandboxed command of a portal service: `DAEMON_PID PROGRAM`.
/// Arms a parent-death signal after the sandbox has set up its namespaces,
/// then becomes the service. The parent is the sandbox supervisor, which the
/// kernel kills with the daemon, so a killed daemon takes the service along.
pub(crate) fn portal_child(args: &[String]) -> Result<()> {
    let daemon: i32 = args
        .first()
        .context("workspace daemon pid missing")?
        .parse()
        .context("invalid workspace daemon pid")?;
    let program = args.get(1).context("portal service program missing")?;
    if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) } != 0 {
        return Err(std::io::Error::last_os_error()).context("arm portal service parent-death");
    }
    // The daemon may have died before the signal was armed.
    if daemon <= 1 || unsafe { libc::kill(daemon, 0) } != 0 {
        bail!("workspace daemon {daemon} is gone");
    }
    let error = Command::new(program).args(&args[2..]).exec();
    Err(error).with_context(|| format!("exec portal service {program}"))
}

/// Processes in process group `group` that run in this workspace: their
/// environment names its runtime directory, which nothing else uses.
fn portal_group_members(group: u32, runtime: &Path) -> Vec<u32> {
    use std::os::unix::ffi::OsStrExt;
    let mut wanted = b"XDG_RUNTIME_DIR=".to_vec();
    wanted.extend_from_slice(runtime.as_os_str().as_bytes());
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            let in_group = fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| {
                    // Fields after the parenthesised comm: state, ppid, pgrp.
                    let rest = stat.rsplit_once(") ")?.1.to_owned();
                    let mut fields = rest.split_whitespace();
                    let state = fields.next()?;
                    let pgrp = fields.nth(1)?.parse::<u32>().ok()?;
                    Some(pgrp == group && state != "Z" && state != "X")
                })
                .unwrap_or(false);
            in_group
                && fs::read(format!("/proc/{pid}/environ")).is_ok_and(|environment| {
                    environment
                        .split(|byte| *byte == 0)
                        .any(|variable| variable == wanted.as_slice())
                })
        })
        .collect()
}

/// Stop the portal services a crashed daemon left behind. A service whose
/// sandbox supervisor is already gone is still in the recorded process group.
pub(crate) fn cleanup_stale_portal(runtime: &Path, dry_run: bool, actions: &mut Vec<String>) {
    let Ok(record) = fs::read(runtime.join(PORTAL_CHILDREN_FILE)) else {
        return;
    };
    let Ok(children) = serde_json::from_slice::<Vec<PortalChild>>(&record) else {
        actions.push("skipped COSMIC portal services: their record is unreadable".to_owned());
        return;
    };
    let alive = |pid: u32| {
        fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(") ")
                .is_some_and(|(_, rest)| !rest.starts_with('Z') && !rest.starts_with('X'))
        })
    };
    for child in children.iter().rev() {
        if child.pid <= 1 || child.pid > i32::MAX as u32 {
            continue;
        }
        let members = portal_group_members(child.pid, runtime);
        if members.is_empty() {
            continue;
        }
        let label = format!(
            "COSMIC portal {} pid {}",
            child.name,
            members
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        if dry_run {
            actions.push(format!("would terminate {label}"));
            continue;
        }
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            for pid in members.iter().filter(|pid| alive(**pid)) {
                unsafe {
                    libc::kill(*pid as i32, signal);
                }
            }
            let _ = wait_for(
                Duration::from_secs(2),
                || Ok(!members.iter().any(|pid| alive(*pid))),
                "COSMIC portal stop",
            );
        }
        if members.iter().any(|pid| alive(*pid)) {
            actions.push(format!("failed to terminate {label}"));
        } else {
            actions.push(format!("terminated {label}"));
        }
    }
}

/// The outputs the compositor has now and the size of the workspace they
/// span, for a session with more than one: what `status` reports and input
/// converts with.
pub(crate) fn current_outputs(runtime: &Path) -> Result<(u32, u32, Vec<WorkspaceOutput>)> {
    let snapshot = control(runtime, "snapshot", &json!({}))?;
    let outputs: Vec<WorkspaceOutput> = serde_json::from_value(snapshot["outputs"].clone())
        .context("COSMIC outputs unavailable")?;
    let size = |name: &str| {
        snapshot[name]
            .as_u64()
            .with_context(|| format!("COSMIC {name} unavailable"))
    };
    Ok((size("width")? as u32, size("height")? as u32, outputs))
}

pub(crate) fn cleanup_stale_processes(pid: Option<u32>, dry_run: bool, actions: &mut Vec<String>) {
    if let Some(pid) = pid {
        cleanup_stale_process_pid(
            pid,
            "COSMIC compositor",
            &["cosmic-comp", "bwrap"],
            dry_run,
            actions,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{check_outputs, portal_parts_in, virtual_output_compositor_in};
    use crate::workspace::WorkspaceOutput;
    use std::{fs, path::Path};

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("awl-cosmic-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_a_compositor_that_reads_the_variable_gets_more_outputs() {
        let dir = scratch("comp");
        let stock = dir.join("stock");
        fs::write(&stock, b"\x7fELF COSMIC_BACKEND winit").unwrap();
        assert_eq!(
            virtual_output_compositor_in(None, Some(stock.clone())),
            None
        );
        // An empty prefix falls through to the installed compositor.
        assert_eq!(
            virtual_output_compositor_in(Some(&dir), Some(stock.clone())),
            None
        );
        fs::create_dir_all(dir.join("bin")).unwrap();
        let capable = dir.join("bin/cosmic-comp");
        fs::write(&capable, b"\x7fELF\0COSMIC_WINIT_VIRTUAL_OUTPUTS\0").unwrap();
        assert_eq!(
            virtual_output_compositor_in(Some(&dir), Some(stock)),
            Some(capable.clone())
        );
        // An installed compositor with the same support needs no prefix.
        assert_eq!(
            virtual_output_compositor_in(None, Some(capable.clone())),
            Some(capable)
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_portal_names_each_missing_part() {
        let dir = scratch("portal");
        let services = dir.join("usr/libexec");
        fs::create_dir_all(&services).unwrap();
        let service_dirs = [services.as_path()];
        let none = |_: &str| None;
        let missing = portal_parts_in(None, &service_dirs, none).unwrap_err();
        assert_eq!(missing.len(), 5, "{missing:?}");
        for part in [
            "pipewire",
            "wireplumber",
            "xdg-permission-store",
            "xdg-desktop-portal ",
            "xdg-desktop-portal-cosmic",
        ] {
            assert!(missing.iter().any(|m| m.contains(part)), "{part}");
        }
        for name in ["xdg-permission-store", "xdg-desktop-portal"] {
            fs::write(services.join(name), b"").unwrap();
        }
        let on_path = |name: &str| Some(Path::new("/usr/bin").join(name));
        // A backend without its description is not usable.
        let prefix = dir.join("prefix");
        fs::create_dir_all(prefix.join("libexec")).unwrap();
        fs::write(prefix.join("libexec/xdg-desktop-portal-cosmic"), b"").unwrap();
        let missing = portal_parts_in(Some(&prefix), &service_dirs, on_path).unwrap_err();
        assert_eq!(missing.len(), 1);
        assert!(missing[0].contains("xdg-desktop-portal-cosmic"));
        let descriptions = prefix.join("share/xdg-desktop-portal/portals");
        fs::create_dir_all(&descriptions).unwrap();
        fs::write(descriptions.join("cosmic.portal"), b"[portal]\n").unwrap();
        let parts = portal_parts_in(Some(&prefix), &service_dirs, on_path).unwrap();
        assert_eq!(
            parts.backend,
            prefix.join("libexec/xdg-desktop-portal-cosmic")
        );
        assert_eq!(parts.description, descriptions.join("cosmic.portal"));
        assert_eq!(parts.frontend, services.join("xdg-desktop-portal"));
        assert_eq!(parts.pipewire, Path::new("/usr/bin/pipewire"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_requested_output_must_exist_at_its_size_and_scale() {
        let output = |name: &str, width, height, scale| WorkspaceOutput {
            name: name.into(),
            x: 0,
            y: 0,
            width,
            height,
            scale,
            logical_x: 0,
            logical_y: 0,
        };
        let requested = [(3840, 2160, 2.0), (1280, 1920, 1.5)];
        let created = [
            output("WINIT-0", 3840, 2160, 2.0),
            output("WINIT-1", 1280, 1920, 1.5),
        ];
        check_outputs(&requested, &created).unwrap();
        // A stock compositor ignores the variable and has one output.
        assert!(check_outputs(&requested, &created[..1]).is_err());
        let wrong_size = [created[0].clone(), output("WINIT-1", 1280, 1000, 1.5)];
        assert!(check_outputs(&requested, &wrong_size).is_err());
        let wrong_scale = [created[0].clone(), output("WINIT-1", 1280, 1920, 1.0)];
        assert!(check_outputs(&requested, &wrong_scale).is_err());
    }

    // PR 237 review: a killed daemon left the private PipeWire and
    // WirePlumber running, and stale cleanup did not know them.
    #[test]
    fn stale_cleanup_stops_recorded_portal_services_of_this_workspace_only() {
        use std::os::unix::process::CommandExt;
        let runtime = scratch("portal-stale");
        let other = scratch("portal-other");
        let service = |runtime: &Path, script: &str| {
            std::process::Command::new("sh")
                .args(["-c", script])
                .env("XDG_RUNTIME_DIR", runtime)
                .process_group(0)
                .spawn()
                .unwrap()
        };
        // A sandbox supervisor that dies and leaves its service in the group.
        let mut orphaned = service(
            &runtime,
            "sleep 60 & echo $! > \"$XDG_RUNTIME_DIR/service\"; exec sleep 60",
        );
        let mut plain = service(&runtime, "exec sleep 60");
        // Same group id recorded, but another workspace's process.
        let mut foreign = service(&other, "exec sleep 60");
        let orphan = loop {
            if let Some(pid) = fs::read_to_string(runtime.join("service"))
                .ok()
                .and_then(|pid| pid.trim().parse::<u32>().ok())
            {
                break pid;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        orphaned.kill().unwrap();
        orphaned.wait().unwrap();
        let alive = |pid: u32| unsafe { libc::kill(pid as i32, 0) == 0 };
        assert!(alive(orphan));
        let record = serde_json::json!([
            {"name": "pipewire", "pid": orphaned.id()},
            {"name": "wireplumber", "pid": plain.id()},
            {"name": "backend", "pid": foreign.id()},
        ]);
        fs::write(
            runtime.join(super::PORTAL_CHILDREN_FILE),
            record.to_string(),
        )
        .unwrap();

        let mut actions = Vec::new();
        super::cleanup_stale_portal(&runtime, true, &mut actions);
        assert_eq!(actions.len(), 2, "{actions:?}");
        assert!(actions.iter().all(|a| a.starts_with("would terminate")));
        assert!(alive(orphan));

        actions.clear();
        super::cleanup_stale_portal(&runtime, false, &mut actions);
        assert_eq!(
            actions,
            [
                format!("terminated COSMIC portal wireplumber pid {}", plain.id()),
                format!("terminated COSMIC portal pipewire pid {orphan}"),
            ]
        );
        plain.wait().unwrap();
        // The orphan is not this test's child: it is gone or awaits its reaper.
        let orphan_state = fs::read_to_string(format!("/proc/{orphan}/stat")).unwrap_or_default();
        assert!(
            orphan_state.is_empty() || orphan_state.contains(") Z "),
            "{orphan_state}"
        );
        // The other workspace's process was not touched.
        assert!(foreign.try_wait().unwrap().is_none());
        foreign.kill().unwrap();
        foreign.wait().unwrap();
        // Without a record there is nothing to do.
        actions.clear();
        super::cleanup_stale_portal(&other, false, &mut actions);
        assert!(actions.is_empty());
        fs::remove_dir_all(&runtime).unwrap();
        fs::remove_dir_all(&other).unwrap();
    }

    #[test]
    fn compositor_log_keeps_interleaved_stdout_and_stderr() {
        let dir = std::env::temp_dir().join(format!("awl-cosmic-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cosmic.log");
        std::fs::write(&path, "previous session\n").unwrap();
        let (stdout, stderr) = super::log_file(&path).unwrap();
        let status = std::process::Command::new("sh")
            .args(["-c", "echo out1; echo err1 >&2; echo out2; echo err2 >&2"])
            .stdout(stdout)
            .stderr(stderr)
            .status()
            .unwrap();
        assert!(status.success());
        let log = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(log, "out1\nerr1\nout2\nerr2\n");
    }
}
