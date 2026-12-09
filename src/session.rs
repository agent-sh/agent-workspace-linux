pub(crate) mod cosmic;
pub(crate) mod gnome;
pub(crate) mod host_services;
pub(crate) mod hyprland;
pub(crate) mod i3;
pub(crate) mod kwin;
pub(crate) mod private;
pub(crate) mod runtime;
pub(crate) mod x11;

use crate::desktop::DesktopControl;
use crate::workspace::{DaemonOptions, WorkspaceStatus};
use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{fmt, path::Path, process::Command, str::FromStr};

/// True when this user may read and write a DRM render node, which is what a
/// compositor needs to draw with the GPU instead of the software renderer.
pub(crate) fn render_node_available() -> bool {
    use std::os::unix::{ffi::OsStrExt, fs::FileTypeExt};
    std::fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let name = entry.file_name();
            if !name
                .to_string_lossy()
                .strip_prefix("renderD")
                .is_some_and(|suffix| {
                    !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_digit())
                })
            {
                return false;
            }
            if !entry.file_type().is_ok_and(|kind| kind.is_char_device()) {
                return false;
            }
            let Ok(path) = std::ffi::CString::new(entry.path().as_os_str().as_bytes()) else {
                return false;
            };
            unsafe { libc::access(path.as_ptr(), libc::R_OK | libc::W_OK) == 0 }
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionSpec {
    #[serde(default)]
    pub backend: SessionBackend,
    /// Compositor version in a prepared runtime. Omit to use the host runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub version: Option<runtime::Version>,
    #[serde(default = "default_scale", skip_serializing_if = "is_default_scale")]
    pub scale: f64,
}

impl SessionSpec {
    pub fn resolve(explicit: Option<Self>, profile: Option<Self>) -> Self {
        explicit.or(profile).unwrap_or_default()
    }

    pub fn matches(self, other: Self) -> bool {
        self.backend == other.backend
            && self.version == other.version
            && (self.scale - other.scale).abs()
                <= match self.backend {
                    SessionBackend::Kwin | SessionBackend::Hyprland | SessionBackend::Cosmic => {
                        0.5 / 256.0
                    }
                    // Mutter exposes monitor scale as a single-precision float.
                    SessionBackend::Gnome => 1e-6,
                    SessionBackend::X11 | SessionBackend::I3 => 0.0,
                }
    }
    pub fn validate(self) -> Result<()> {
        runtime::validate_selection(self)?;
        if !self.scale.is_finite() || self.scale <= 0.0 {
            bail!("session scale must be finite and positive");
        }
        if matches!(self.backend, SessionBackend::X11 | SessionBackend::I3) && self.scale != 1.0 {
            bail!("X11 sessions use scale 1; choose a native Wayland backend for output scaling");
        }
        Ok(())
    }

    pub fn blockers(self) -> Vec<String> {
        if self.version.is_some() && !runtime::inside(self) {
            return runtime::blockers(self);
        }
        match self.backend {
            SessionBackend::X11 => crate::workspace::doctor_report().blockers,
            SessionBackend::Kwin => kwin::blockers(),
            SessionBackend::Gnome => gnome::blockers_for(self.version),
            SessionBackend::Hyprland => hyprland::blockers(),
            SessionBackend::I3 => i3::blockers(),
            SessionBackend::Cosmic => cosmic::blockers(),
        }
    }

    pub(crate) fn start(self, options: &mut DaemonOptions) -> Result<Session> {
        self.validate()?;
        if self.version.is_some() {
            let blockers = self.blockers();
            if !blockers.is_empty() {
                bail!("versioned runtime is not ready: {}", blockers.join("; "));
            }
        }
        match self.backend {
            SessionBackend::X11 => x11::X11Session::start(options).map(Session::X11),
            SessionBackend::Kwin => kwin::KwinSession::start(options).map(Session::Kwin),
            SessionBackend::Gnome => gnome::GnomeSession::start(options).map(Session::Gnome),
            SessionBackend::Hyprland => {
                hyprland::HyprlandSession::start(options).map(Session::Hyprland)
            }
            SessionBackend::I3 => x11::X11Session::start(options).map(Session::X11),
            SessionBackend::Cosmic => cosmic::CosmicSession::start(options).map(Session::Cosmic),
        }
    }

    pub(crate) fn desktop_control<'a>(
        self,
        status: &'a WorkspaceStatus,
    ) -> Box<dyn DesktopControl + 'a> {
        match self.backend {
            SessionBackend::X11 | SessionBackend::I3 => {
                Box::new(crate::desktop::x11::X11DesktopControl::new(status))
            }
            SessionBackend::Gnome => {
                Box::new(crate::desktop::gnome::GnomeDesktopControl::new(status))
            }
            SessionBackend::Kwin => Box::new(crate::desktop::kwin::KwinDesktopControl::new(status)),
            SessionBackend::Hyprland => Box::new(
                crate::desktop::hyprland::HyprlandDesktopControl::new(status),
            ),
            SessionBackend::Cosmic => {
                Box::new(crate::desktop::cosmic::CosmicDesktopControl::new(status))
            }
        }
    }

    pub(crate) fn configure_process_environment(
        self,
        command: &mut Command,
        display: &str,
        xauthority: &Path,
        runtime_dir: &Path,
    ) {
        match self.backend {
            SessionBackend::X11 | SessionBackend::I3 => {
                x11::configure_process_environment(command, display, xauthority);
            }
            SessionBackend::Gnome => {
                gnome::configure_process_environment(command, runtime_dir, display, xauthority)
            }
            SessionBackend::Hyprland => {
                hyprland::configure_process_environment(command, runtime_dir, display, xauthority)
            }
            SessionBackend::Kwin => {
                kwin::configure_process_environment(command, runtime_dir, display, xauthority)
            }
            SessionBackend::Cosmic => {
                cosmic::configure_process_environment(command, runtime_dir, display, xauthority)
            }
        }
    }

    pub(crate) fn chrome_ozone_platform(self) -> &'static str {
        match self.backend {
            SessionBackend::X11 | SessionBackend::I3 => x11::CHROME_OZONE_PLATFORM,
            SessionBackend::Kwin
            | SessionBackend::Gnome
            | SessionBackend::Hyprland
            | SessionBackend::Cosmic => "wayland",
        }
    }

    pub(crate) fn cleanup_stale_processes(
        self,
        window_manager_pid: Option<u32>,
        x_server_pid: Option<u32>,
        dry_run: bool,
        actions: &mut Vec<String>,
    ) {
        match self.backend {
            SessionBackend::X11 => {
                x11::cleanup_stale_processes(window_manager_pid, x_server_pid, dry_run, actions);
            }
            SessionBackend::Gnome => {
                gnome::cleanup_stale_processes(window_manager_pid, dry_run, actions)
            }
            SessionBackend::Hyprland => {
                hyprland::cleanup_stale_processes(window_manager_pid, dry_run, actions)
            }
            SessionBackend::I3 => {
                i3::cleanup_stale_processes(window_manager_pid, x_server_pid, dry_run, actions)
            }
            SessionBackend::Kwin => {
                kwin::cleanup_stale_processes(window_manager_pid, dry_run, actions)
            }
            SessionBackend::Cosmic => {
                cosmic::cleanup_stale_processes(window_manager_pid, dry_run, actions)
            }
        }
    }
}

impl Default for SessionSpec {
    fn default() -> Self {
        Self {
            backend: SessionBackend::X11,
            version: None,
            scale: default_scale(),
        }
    }
}

impl FromStr for SessionSpec {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        Ok(Self {
            backend: value.parse()?,
            version: None,
            scale: default_scale(),
        })
    }
}

impl fmt::Display for SessionSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.backend.as_str())?;
        if let Some(version) = self.version {
            write!(formatter, "@{version}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionBackend {
    #[default]
    X11,
    Kwin,
    Gnome,
    Hyprland,
    I3,
    Cosmic,
}

impl SessionBackend {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::X11 => "x11",
            Self::Kwin => "kwin",
            Self::Gnome => "gnome",
            Self::Hyprland => "hyprland",
            Self::I3 => "i3",
            Self::Cosmic => "cosmic",
        }
    }
}

impl FromStr for SessionBackend {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "x11" => Ok(Self::X11),
            "kwin" => Ok(Self::Kwin),
            "gnome" => Ok(Self::Gnome),
            "hyprland" => Ok(Self::Hyprland),
            "i3" => Ok(Self::I3),
            "cosmic" => Ok(Self::Cosmic),
            _ => bail!(
                "session backend must be x11 (Xvfb with Openbox), i3 (Xvfb with i3), kwin, gnome, hyprland or cosmic (native Wayland)"
            ),
        }
    }
}

fn default_scale() -> f64 {
    1.0
}

/// Most outputs a session may add beside its first one.
pub const MAX_EXTRA_OUTPUTS: usize = 3;
const MAX_OUTPUT_SIDE: u32 = 8192;

/// One more output beside the session's first one, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OutputSpec {
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_scale", skip_serializing_if = "is_default_scale")]
    pub scale: f64,
}

impl OutputSpec {
    pub fn validate(self) -> Result<()> {
        if self.width == 0 || self.height == 0 {
            bail!("output dimensions must be positive");
        }
        if self.width > MAX_OUTPUT_SIDE || self.height > MAX_OUTPUT_SIDE {
            bail!("output dimensions must be at most {MAX_OUTPUT_SIDE} pixels");
        }
        if !self.scale.is_finite() || self.scale <= 0.0 {
            bail!("output scale must be finite and positive");
        }
        Ok(())
    }
}

/// `WIDTHxHEIGHT` or `WIDTHxHEIGHT@SCALE`, as `--output` takes it.
impl FromStr for OutputSpec {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let invalid = || anyhow::anyhow!("output must be WIDTHxHEIGHT or WIDTHxHEIGHT@SCALE");
        let (size, scale) = match value.split_once('@') {
            Some((size, scale)) => (size, scale.parse::<f64>().map_err(|_| invalid())?),
            None => (value, default_scale()),
        };
        let (width, height) = size.split_once(['x', 'X']).ok_or_else(invalid)?;
        let output = Self {
            width: width.parse().map_err(|_| invalid())?,
            height: height.parse().map_err(|_| invalid())?,
            scale,
        };
        output.validate()?;
        Ok(output)
    }
}

impl fmt::Display for OutputSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}x{}@{}", self.width, self.height, self.scale)
    }
}

/// Opt-in parts of a session that only some backends have. The default is a
/// session with one output and no desktop portal.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionExtras {
    /// Outputs beside the first one, laid out left to right after it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<OutputSpec>,
    /// A private PipeWire and xdg-desktop-portal on the workspace buses.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub portal: bool,
}

/// As a message names them: "extra outputs 1280x1920@1.5 and the portal".
impl fmt::Display for SessionExtras {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.outputs.is_empty() {
            formatter.write_str("no extra outputs")?;
        } else {
            let outputs = self
                .outputs
                .iter()
                .map(OutputSpec::to_string)
                .collect::<Vec<_>>();
            write!(formatter, "extra outputs {}", outputs.join(", "))?;
        }
        formatter.write_str(if self.portal {
            " and the portal"
        } else {
            " and no portal"
        })
    }
}

impl SessionExtras {
    pub fn is_empty(&self) -> bool {
        self.outputs.is_empty() && !self.portal
    }

    pub fn validate(&self, session: SessionSpec) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        if session.backend != SessionBackend::Cosmic || session.version.is_some() {
            bail!("more outputs and the desktop portal need the host cosmic session");
        }
        if self.outputs.len() > MAX_EXTRA_OUTPUTS {
            bail!("a session takes at most {MAX_EXTRA_OUTPUTS} outputs beside its first one");
        }
        self.outputs.iter().try_for_each(|output| output.validate())
    }

    /// What this host lacks for the requested extras, beyond the session's own
    /// blockers.
    pub fn blockers(&self) -> Vec<String> {
        let mut blockers = Vec::new();
        if !self.outputs.is_empty() {
            blockers.extend(cosmic::multi_output_blockers());
        }
        if self.portal {
            blockers.extend(cosmic::portal_blockers());
        }
        blockers
    }
}

pub(crate) enum Session {
    X11(x11::X11Session),
    Kwin(kwin::KwinSession),
    Gnome(gnome::GnomeSession),
    Hyprland(hyprland::HyprlandSession),
    Cosmic(cosmic::CosmicSession),
}
impl Session {
    pub fn x_server_pid(&self) -> u32 {
        match self {
            Self::X11(s) => s.x_server_pid(),
            Self::Kwin(_) | Self::Gnome(_) | Self::Hyprland(_) | Self::Cosmic(_) => 0,
        }
    }
    pub fn window_manager_pid(&self) -> Option<u32> {
        match self {
            Self::X11(s) => s.window_manager_pid(),
            Self::Kwin(s) => s.pid(),
            Self::Gnome(s) => s.pid(),
            Self::Hyprland(s) => s.pid(),
            Self::Cosmic(s) => s.pid(),
        }
    }
    /// The session's outputs when it has more than one, left to right.
    pub fn outputs(&self) -> Vec<crate::workspace::WorkspaceOutput> {
        match self {
            Self::Cosmic(s) => s.outputs(),
            _ => Vec::new(),
        }
    }
    pub fn shutdown(&mut self) {
        match self {
            Self::X11(s) => s.shutdown(),
            Self::Kwin(s) => s.shutdown(),
            Self::Gnome(s) => s.shutdown(),
            Self::Hyprland(s) => s.shutdown(),
            Self::Cosmic(s) => s.shutdown(),
        }
    }
}

fn is_default_scale(scale: &f64) -> bool {
    *scale == 1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_scale_identity_allows_only_fixed_point_rounding() {
        let requested = SessionSpec {
            backend: SessionBackend::Kwin,
            version: None,
            scale: 1.3,
        };
        assert!(requested.matches(SessionSpec {
            scale: 1.30078125,
            ..requested
        }));
        assert!(!requested.matches(SessionSpec {
            scale: 1.5,
            ..requested
        }));
        assert!(!requested.matches(SessionSpec::default()));
        let gnome = SessionSpec {
            backend: SessionBackend::Gnome,
            version: None,
            scale: 4.0 / 3.0,
        };
        assert!(gnome.matches(SessionSpec {
            scale: 1.3333333730697632,
            ..gnome
        }));
        assert!(!gnome.matches(SessionSpec {
            scale: 1.5,
            ..gnome
        }));
    }

    #[test]
    fn scale_requires_a_positive_finite_native_output() {
        let mut session: SessionSpec = "kwin".parse().unwrap();
        session.scale = 1.5;
        assert!(session.validate().is_ok());
        for scale in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            session.scale = scale;
            assert!(session.validate().is_err());
        }
        session.backend = SessionBackend::X11;
        session.scale = 1.5;
        assert!(session.validate().is_err());
    }

    #[test]
    fn outputs_parse_as_size_with_an_optional_scale() {
        let plain: OutputSpec = "1280x1920".parse().unwrap();
        assert_eq!((plain.width, plain.height, plain.scale), (1280, 1920, 1.0));
        let scaled: OutputSpec = "1280x1920@1.5".parse().unwrap();
        assert_eq!(scaled.scale, 1.5);
        assert_eq!(scaled.to_string().parse::<OutputSpec>().unwrap(), scaled);
        for invalid in [
            "",
            "1280",
            "1280x",
            "x1920",
            "0x1920",
            "1280x1920@",
            "1280x1920@0",
            "1280x1920@nan",
            "9000x100",
            "1280x1920@1.5@2",
        ] {
            assert!(invalid.parse::<OutputSpec>().is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn extras_need_the_host_cosmic_session() {
        let output: OutputSpec = "800x600@2".parse().unwrap();
        let cosmic: SessionSpec = "cosmic".parse().unwrap();
        assert!(SessionExtras::default()
            .validate(SessionSpec::default())
            .is_ok());
        for extras in [
            SessionExtras {
                outputs: vec![output],
                portal: false,
            },
            SessionExtras {
                outputs: vec![],
                portal: true,
            },
        ] {
            assert!(extras.validate(cosmic).is_ok());
            for backend in ["x11", "i3", "kwin", "gnome", "hyprland"] {
                assert!(extras.validate(backend.parse().unwrap()).is_err());
            }
        }
        let many = SessionExtras {
            outputs: vec![output; MAX_EXTRA_OUTPUTS + 1],
            portal: false,
        };
        assert!(many.validate(cosmic).is_err());
        let json = serde_json::to_value(SessionExtras::default()).unwrap();
        assert_eq!(json, serde_json::json!({}));
    }

    #[test]
    fn missing_session_fields_default_to_x11() {
        let empty: SessionSpec = serde_json::from_str("{}").expect("empty session should parse");
        let missing_backend: SessionSpec =
            serde_json::from_str(r#"{"backend":"x11"}"#).expect("x11 session should parse");

        assert_eq!(empty, SessionSpec::default());
        assert_eq!(missing_backend.backend, SessionBackend::X11);
        assert_eq!(SessionSpec::resolve(None, None), SessionSpec::default());
    }

    #[test]
    fn explicit_session_precedes_profile_and_default() {
        let explicit = SessionSpec::default();
        let profile = "kwin".parse::<SessionSpec>().expect("native profile");

        assert_eq!(
            SessionSpec::resolve(Some(explicit), Some(profile)),
            explicit
        );
        assert_eq!(SessionSpec::resolve(None, Some(profile)), profile);
        assert_eq!(SessionSpec::resolve(Some(explicit), None), explicit);
    }

    #[test]
    fn unimplemented_session_backends_are_rejected() {
        assert!("kwin".parse::<SessionSpec>().is_ok());
        assert!(serde_json::from_str::<SessionSpec>(r#"{"backend":"gnome"}"#).is_ok());
        assert!(serde_json::from_str::<SessionSpec>(r#"{"backend":"unknown"}"#).is_err());
    }
}
