//! COSMIC native desktop control. Geometry and confirmations come from the compositor.
use super::{
    cosmic_layout::{Hold, Layout, LogicalRect, EDGE_TILE},
    resolve_screenshot_path, resolve_window_screenshot_path, DesktopControl,
};
use crate::{
    session::cosmic::{configure_process_environment, control, x11_keyboard_focus},
    workspace::{
        validate_click_options, validate_clipboard_text, validate_scroll_options,
        validate_window_size_for_workspace, validate_workspace_coordinates,
        workspace_screenshot_result, ScrollDirection, WorkspaceClipboard, WorkspacePointer,
        WorkspaceScreenshot, WorkspaceScreenshotSource, WorkspaceScreenshotTarget, WorkspaceStatus,
        WorkspaceWindow,
    },
};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
pub(crate) struct CosmicDesktopControl<'a> {
    status: &'a WorkspaceStatus,
}
impl<'a> CosmicDesktopControl<'a> {
    pub(crate) fn new(status: &'a WorkspaceStatus) -> Self {
        Self { status }
    }
    fn call(&self, operation: &str, args: Value) -> Result<Value> {
        control(&self.status.runtime_dir, operation, &args)
    }
    fn snapshot(&self) -> Result<Value> {
        self.call("snapshot", json!({}))
    }
    fn input(&self, actions: Vec<Value>) -> Result<()> {
        self.call("input", Value::Array(actions))?;
        Ok(())
    }
    /// The outputs as the compositor has them now, from `snapshot`: the same
    /// ones screenshots, window geometry and the pointer are built from. A
    /// session started with one output lists none and is the whole workspace
    /// at the session scale.
    fn layout_of(&self, snapshot: &Value) -> Result<Layout> {
        if self.status.outputs.is_empty() {
            return Layout::single(
                self.status.width,
                self.status.height,
                self.status.session.scale,
            );
        }
        Layout::new(
            serde_json::from_value(snapshot["outputs"].clone())
                .context("COSMIC outputs unavailable")?,
        )
    }
    fn layout(&self) -> Result<Layout> {
        if self.status.outputs.is_empty() {
            return self.layout_of(&Value::Null);
        }
        self.layout_of(&self.snapshot()?)
    }
    fn motion(&self, x: i32, y: i32) -> Result<Value> {
        let (x, y) = self.layout()?.pointer(x, y)?;
        Ok(json!({"kind":"motion","x":x,"y":y}))
    }
    /// The layout, where window `id` is in it, and the output it is on.
    fn window_in_layout(&self, id: &str) -> Result<(Layout, LogicalRect, usize)> {
        let snapshot = self.snapshot()?;
        let window = snapshot["windows"]
            .as_array()
            .context("invalid COSMIC windows")?
            .iter()
            .find(|w| w["id"] == id)
            .context("COSMIC window no longer exists")?;
        let part = |name: &str| {
            window["logical"][name]
                .as_f64()
                .context("COSMIC window position unavailable")
        };
        let rect = (part("x")?, part("y")?, part("width")?, part("height")?);
        let on = window["geometry"]["screen"]
            .as_u64()
            .context("COSMIC window output unavailable")? as usize;
        // A session started with one output has one whatever the index.
        let on = if self.status.outputs.is_empty() {
            0
        } else {
            on
        };
        Ok((self.layout_of(&snapshot)?, rect, on))
    }
    fn wait_window(
        &self,
        id: &str,
        description: &str,
        predicate: impl Fn(&Value) -> bool,
    ) -> Result<WorkspaceWindow> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snapshot = self.snapshot()?;
            let w = snapshot["windows"]
                .as_array()
                .context("invalid COSMIC windows")?
                .iter()
                .find(|w| w["id"] == id)
                .context("COSMIC window no longer exists")?;
            if predicate(w) {
                return Ok(serde_json::from_value(w.clone())?);
            }
            if Instant::now() >= deadline {
                bail!("COSMIC did not apply {description}; observed window {w}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn capture(
        &self,
        window: Option<&WorkspaceWindow>,
        path: Option<PathBuf>,
        source: WorkspaceScreenshotSource,
    ) -> Result<WorkspaceScreenshot> {
        let path = match window {
            Some(w) => resolve_window_screenshot_path(self.status, &w.id, path),
            None => resolve_screenshot_path(self.status, path),
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        self.call("capture", json!({"id":window.map(|w|&w.id),"path":path}))?;
        let (mut width, mut height) = image::image_dimensions(&path)?;
        if let Some(w) = window {
            if (width, height) != (w.geometry.width, w.geometry.height) {
                let image = image::open(&path)?.resize_exact(
                    w.geometry.width,
                    w.geometry.height,
                    image::imageops::FilterType::Triangle,
                );
                image.save(&path)?;
                width = w.geometry.width;
                height = w.geometry.height;
            }
        }
        workspace_screenshot_result(
            path,
            width,
            height,
            source,
            if window.is_some() {
                WorkspaceScreenshotTarget::Window
            } else {
                WorkspaceScreenshotTarget::Root
            },
            window.map(|w| w.id.clone()),
        )
    }
    fn command(&self, name: &str) -> Command {
        let mut command = Command::new(name);
        configure_process_environment(
            &mut command,
            &self.status.runtime_dir,
            &self.status.display,
            &self.status.xauthority_path,
        );
        command
    }
    fn gesture(&self, fx: i32, fy: i32, tx: i32, ty: i32, button: u8, logo: bool) -> Result<()> {
        validate_workspace_coordinates(self.status, fx, fy, "drag start")?;
        validate_workspace_coordinates(self.status, tx, ty, "drag end")?;
        let layout = self.layout()?;
        self.logical_gesture(
            layout.pointer(fx, fy)?,
            layout.pointer(tx, ty)?,
            button,
            logo,
        )
    }
    fn logical_gesture(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        button: u8,
        logo: bool,
    ) -> Result<()> {
        let motion = |(x, y): (f64, f64)| json!({"kind":"motion","x":x,"y":y});
        let mut actions = vec![motion(from)];
        if logo {
            actions.push(json!({"kind":"key","keysym":0xffeb,"pressed":true}));
        }
        actions.push(json!({"kind":"button","button":button_code(button)?,"pressed":true}));
        actions.push(motion(to));
        actions.push(json!({"kind":"button","button":button_code(button)?,"pressed":false}));
        if logo {
            actions.push(json!({"kind":"key","keysym":0xffeb,"pressed":false}));
        }
        self.input(actions)
    }
}
impl DesktopControl for CosmicDesktopControl<'_> {
    fn list_windows(&self, include_hidden: bool) -> Result<Vec<WorkspaceWindow>> {
        let mut windows: Vec<WorkspaceWindow> =
            serde_json::from_value(self.snapshot()?["windows"].clone())?;
        if !include_hidden {
            windows.retain(|w| w.visible);
        }
        Ok(windows)
    }
    fn search_window_ids(&self, only_visible: bool) -> Result<Vec<String>> {
        Ok(self
            .list_windows(!only_visible)?
            .into_iter()
            .map(|w| w.id)
            .collect())
    }
    fn active_window(&self) -> Result<Option<WorkspaceWindow>> {
        let snapshot = self.snapshot()?;
        snapshot["windows"]
            .as_array()
            .context("invalid COSMIC windows")?
            .iter()
            .find(|w| w["focused"] == true)
            .map(|w| serde_json::from_value(w.clone()).map_err(Into::into))
            .transpose()
    }
    fn window_info(&self, id: &str) -> Result<WorkspaceWindow> {
        super::sanitize_window_id(id)?;
        self.list_windows(true)?
            .into_iter()
            .find(|w| w.id == id)
            .context("COSMIC window no longer exists")
    }
    fn pointer(&self) -> Result<WorkspacePointer> {
        Ok(serde_json::from_value(self.call("pointer", json!({}))?)?)
    }
    fn capture_screenshot(
        &self,
        path: Option<PathBuf>,
        source: WorkspaceScreenshotSource,
    ) -> Result<WorkspaceScreenshot> {
        self.capture(None, path, source)
    }
    fn capture_window_screenshot(
        &self,
        w: &WorkspaceWindow,
        path: Option<PathBuf>,
        source: WorkspaceScreenshotSource,
    ) -> Result<WorkspaceScreenshot> {
        self.capture(Some(w), path, source)
    }
    fn focus_window(&self, id: &str) -> Result<()> {
        self.call("focus", json!({"id":id}))?;
        self.wait_window(id, "focus", |w| w["focused"] == true)?;
        Ok(())
    }
    fn close_window(&self, id: &str) -> Result<()> {
        self.call("close", json!({"id":id}))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.list_windows(true)?.iter().any(|w| w.id == id) {
            if Instant::now() >= deadline {
                bail!("COSMIC window did not close");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
    fn move_window(&self, id: &str, x: i32, y: i32) -> Result<WorkspaceWindow> {
        self.focus_window(id)?;
        let (layout, (left, top, width, height), on) = self.window_in_layout(id)?;
        // A drag moves the window by the pointer's logical distance, and a
        // pixel is a different logical distance on each output: work in
        // logical units, with the corner converted by the output it is asked
        // to be on.
        let (target, destination) = layout.corner(x, y);
        // Super+drag can grab any point of the window that its output shows.
        // COSMIC puts the dropped window on the output under the pointer and
        // draws it only there, so the pointer ends on the corner's output.
        let hold = layout
            .hold(
                (left, top),
                target,
                (width, height),
                Hold::Anywhere,
                (on, Some(destination)),
            )
            .context("COSMIC can only move a window to where part of it stays on screen")?;
        let drop = (target.0 + hold.0, target.1 + hold.1);
        // Dropped that near an edge the window would be tiled, not placed.
        if layout.edge_distance(drop, destination) < EDGE_TILE {
            bail!(
                "COSMIC tiles a window dropped with the pointer within {EDGE_TILE} logical units \
                 of an output's edge, and a window at {x},{y} can only be held that near one; \
                 leave more of it on the output"
            );
        }
        self.logical_gesture((left + hold.0, top + hold.1), drop, 1, true)?;
        self.wait_window(id, "move", |w| {
            near(&w["logical"]["x"], target.0)
                && near(&w["logical"]["y"], target.1)
                && w["geometry"]["screen"] == destination
        })
    }
    fn resize_window(&self, id: &str, width: u32, height: u32) -> Result<WorkspaceWindow> {
        validate_window_size_for_workspace(self.status, width, height)?;
        self.focus_window(id)?;
        let (layout, (left, top, from_width, from_height), on) = self.window_in_layout(id)?;
        // The size asked for is in the pixels of the window's output. The
        // drag is that distance in logical units, wherever the pointer ends.
        let scale = layout.scale(on);
        let (to_width, to_height) = (
            (f64::from(width) / scale).round(),
            (f64::from(height) / scale).round(),
        );
        let grow = (to_width - from_width, to_height - from_height);
        let hold = layout
            .hold(
                (left, top),
                (left + grow.0, top + grow.1),
                (from_width, from_height),
                Hold::BottomRight,
                (on, None),
            )
            .with_context(|| {
                format!(
                    "COSMIC resizes by dragging the window's bottom-right quarter, which would \
                     start or end off screen; move the window so a {width}x{height} window fits \
                     first"
                )
            })?;
        let from = (left + hold.0, top + hold.1);
        self.logical_gesture(from, (from.0 + grow.0, from.1 + grow.1), 3, true)?;
        self.wait_window(id, "resize", |w| {
            near(&w["logical"]["width"], to_width) && near(&w["logical"]["height"], to_height)
        })
    }
    fn raise_window(&self, id: &str) -> Result<WorkspaceWindow> {
        self.focus_window(id)?;
        self.window_info(id)
    }
    fn minimize_window(&self, id: &str) -> Result<WorkspaceWindow> {
        self.call("minimize", json!({"id":id}))?;
        self.wait_window(id, "minimize", |w| w["visible"] == false)
    }
    fn show_window(&self, id: &str) -> Result<WorkspaceWindow> {
        self.call("show", json!({"id":id}))?;
        self.wait_window(id, "show", |w| w["visible"] == true)
    }
    fn move_pointer(&self, x: i32, y: i32) -> Result<()> {
        validate_workspace_coordinates(self.status, x, y, "pointer")?;
        self.input(vec![self.motion(x, y)?])
    }
    fn click(&self, x: i32, y: i32, button: u8, count: u8) -> Result<()> {
        validate_click_options(button, count)?;
        validate_workspace_coordinates(self.status, x, y, "click")?;
        let mut actions = vec![self.motion(x, y)?];
        for _ in 0..count {
            actions.push(json!({"kind":"button","button":button_code(button)?,"pressed":true}));
            actions.push(json!({"kind":"button","button":button_code(button)?,"pressed":false}));
        }
        self.input(actions)
    }
    fn drag(&self, fx: i32, fy: i32, tx: i32, ty: i32, button: u8) -> Result<()> {
        validate_click_options(button, 1)?;
        self.gesture(fx, fy, tx, ty, button, false)
    }
    fn scroll(&self, x: i32, y: i32, direction: ScrollDirection, amount: u8) -> Result<()> {
        validate_scroll_options(direction, amount)?;
        validate_workspace_coordinates(self.status, x, y, "scroll")?;
        let (horizontal, sign) = match direction {
            ScrollDirection::Up => (false, -1),
            ScrollDirection::Down => (false, 1),
            ScrollDirection::Left => (true, -1),
            ScrollDirection::Right => (true, 1),
        };
        let distance = sign * 120 * amount as i32;
        self.input(vec![self.motion(x,y)?,json!({"kind":"scroll","x":if horizontal{distance}else{0},"y":if horizontal{0}else{distance}})])
    }
    fn key(&self, key: &str) -> Result<()> {
        let symbols = super::input_keys::keysyms(key)?;
        let mut actions: Vec<_> = symbols
            .iter()
            .map(|s| json!({"kind":"key","keysym":s,"pressed":true}))
            .collect();
        actions.extend(
            symbols
                .iter()
                .rev()
                .map(|s| json!({"kind":"key","keysym":s,"pressed":false})),
        );
        self.input(actions)
    }
    fn type_text(&self, text: &str) -> Result<()> {
        // Newlines become Return key actions; everything else must be text COSMIC delivers.
        super::cosmic_input::check_text_deliverable(&text.replace('\n', ""))?;
        if x11_keyboard_focus(
            &self.status.runtime_dir,
            &self.status.display,
            &self.status.xauthority_path,
        )? {
            // X11 clients have no text-input. COSMIC's fallback binds the text to
            // keycodes in a temporary keymap, which XWayland applies too late,
            // so X11 clients see the seat layout's keys for those keycodes.
            // Type with the seat layout's own keys; the helper refuses before
            // sending anything if a character has no key in that layout.
            let mut actions = Vec::new();
            for character in text.chars() {
                let keysym = if character == '\n' {
                    0xff0d
                } else {
                    xkbcommon::xkb::utf32_to_keysym(character as u32).raw()
                };
                actions.push(json!({"kind":"key","keysym":keysym,"pressed":true}));
                actions.push(json!({"kind":"key","keysym":keysym,"pressed":false}));
            }
            return self.input(actions);
        }
        let mut actions = Vec::new();
        for (line, segment) in text.split('\n').enumerate() {
            if line > 0 {
                actions.push(json!({"kind":"key","keysym":0xff0d,"pressed":true}));
                actions.push(json!({"kind":"key","keysym":0xff0d,"pressed":false}));
            }
            if !segment.is_empty() {
                actions.push(json!({"kind":"text","text":segment}));
            }
        }
        self.input(actions)
    }
    fn set_clipboard(&self, text: &str) -> Result<WorkspaceClipboard> {
        validate_clipboard_text(text)?;
        let mut child = self
            .command("timeout")
            .args(["5s", "wl-copy", "--type", "text/plain;charset=utf-8"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        child
            .stdin
            .take()
            .context("wl-copy stdin missing")?
            .write_all(text.as_bytes())?;
        if !child.wait()?.success() {
            bail!("COSMIC clipboard write failed");
        }
        Ok(WorkspaceClipboard {
            selection: "clipboard".into(),
            content: Some(text.into()),
            bytes: text.len() as u64,
        })
    }
    fn get_clipboard(&self) -> Result<WorkspaceClipboard> {
        let output = self
            .command("timeout")
            .args(["5s", "wl-paste", "--no-newline", "--type", "text"])
            .output()?;
        if !output.status.success() {
            bail!(
                "COSMIC clipboard read failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let text = String::from_utf8(output.stdout)?;
        Ok(WorkspaceClipboard {
            selection: "clipboard".into(),
            bytes: text.len() as u64,
            content: Some(text),
        })
    }
}
/// Runs in a helper process whose DISPLAY and XAUTHORITY name the workspace's
/// XWayland. COSMIC's X11 window manager releases X input focus whenever
/// keyboard focus moves to a Wayland surface.
pub(crate) fn x11_focus_probe() -> Result<Value> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::ConnectionExt as _;
    let (connection, screen) = x11rb::connect(None).context("connect COSMIC XWayland")?;
    let root = connection.setup().roots[screen].root;
    let focus = connection.get_input_focus()?.reply()?.focus;
    Ok(json!({"x11": focus > 1 && focus != root, "window": focus}))
}
/// Whether a logical coordinate COSMIC reports is the one a drag aimed for.
fn near(reported: &Value, target: f64) -> bool {
    reported
        .as_f64()
        .is_some_and(|value| (value - target).abs() <= 0.75)
}

fn button_code(button: u8) -> Result<u32> {
    match button {
        1 => Ok(272),
        2 => Ok(274),
        3 => Ok(273),
        _ => bail!("COSMIC pointer button must be 1, 2 or 3"),
    }
}
