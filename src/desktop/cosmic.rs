//! COSMIC native desktop control. Geometry and confirmations come from the compositor.
use super::{resolve_screenshot_path, resolve_window_screenshot_path, DesktopControl};
use crate::{
    session::cosmic::{configure_process_environment, control, x11_keyboard_focus},
    workspace::{
        validate_click_options, validate_clipboard_text, validate_scroll_options,
        validate_window_size_for_workspace, validate_workspace_coordinates,
        workspace_screenshot_result, ScrollDirection, WorkspaceClipboard, WorkspaceOutput,
        WorkspacePointer, WorkspaceScreenshot, WorkspaceScreenshotSource,
        WorkspaceScreenshotTarget, WorkspaceStatus, WorkspaceWindow,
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
    /// The compositor's logical position of a workspace pixel.
    fn logical(&self, x: i32, y: i32) -> Result<(f64, f64)> {
        logical_point(&self.status.outputs, self.status.session.scale, x, y)
    }
    fn motion(&self, x: i32, y: i32) -> Result<Value> {
        let (x, y) = self.logical(x, y)?;
        Ok(json!({"kind":"motion","x":x,"y":y}))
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
        self.logical_gesture(self.logical(fx, fy)?, self.logical(tx, ty)?, button, logo)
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
        let g = self.window_info(id)?.geometry;
        // Super+drag can grab any point of the window; pick one whose start
        // and end both stay on screen, so every reachable target is accepted.
        let ox = grab_offset(g.x, x, g.width, self.status.width)
            .context("COSMIC can only move a window to where part of it stays on screen")?;
        let oy = grab_offset(g.y, y, g.height, self.status.height)
            .context("COSMIC can only move a window to where part of it stays on screen")?;
        if self.status.outputs.is_empty() {
            self.gesture(g.x + ox, g.y + oy, x + ox, y + oy, 1, true)?;
        } else {
            // A drag moves the window by the pointer's logical distance, and
            // a pixel is a different logical distance on each output. Aim the
            // pointer so the window's corner lands on the requested pixel.
            let (from, to) = cross_output_drag(&self.status.outputs, (g.x, g.y), (x, y), (ox, oy))?;
            self.logical_gesture(from, to, 1, true)?;
        }
        self.wait_window(id, "move", |w| {
            (w["geometry"]["x"].as_i64().unwrap_or(i64::MAX) - x as i64).abs() <= 1
                && (w["geometry"]["y"].as_i64().unwrap_or(i64::MAX) - y as i64).abs() <= 1
        })
    }
    fn resize_window(&self, id: &str, width: u32, height: u32) -> Result<WorkspaceWindow> {
        validate_window_size_for_workspace(self.status, width, height)?;
        self.focus_window(id)?;
        let g = self.window_info(id)?.geometry;
        let scale = self
            .status
            .outputs
            .iter()
            .map(|o| o.scale)
            .fold(self.status.session.scale, f64::max);
        let inset = scale.ceil() as i32 + 1;
        let fx = g.x + g.width as i32 - inset;
        let fy = g.y + g.height as i32 - inset;
        let (tx, ty) = (
            fx + width as i32 - g.width as i32,
            fy + height as i32 - g.height as i32,
        );
        if tx < 0 || ty < 0 || tx as u32 >= self.status.width || ty as u32 >= self.status.height {
            bail!(
                "COSMIC resizes by dragging the bottom-right corner, which would end off screen \
                 at {tx},{ty}; move the window so a {width}x{height} window fits first"
            );
        }
        self.gesture(
            fx,
            fy,
            fx + width as i32 - g.width as i32,
            fy + height as i32 - g.height as i32,
            3,
            true,
        )?;
        self.wait_window(id, "resize", |w| {
            w["geometry"]["width"]
                .as_u64()
                .unwrap_or(0)
                .abs_diff(width as u64)
                <= 1
                && w["geometry"]["height"]
                    .as_u64()
                    .unwrap_or(0)
                    .abs_diff(height as u64)
                    <= 1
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
/// The output holding a workspace pixel.
fn output_at(outputs: &[WorkspaceOutput], x: i32, y: i32) -> Result<&WorkspaceOutput> {
    outputs
        .iter()
        .find(|o| {
            (o.x..o.x + o.width as i32).contains(&x) && (o.y..o.y + o.height as i32).contains(&y)
        })
        .with_context(|| format!("workspace point {x},{y} is on no output"))
}

/// Where a workspace pixel is in the compositor's logical layout. A session
/// with one output lists none and uses the session scale.
fn logical_point(outputs: &[WorkspaceOutput], scale: f64, x: i32, y: i32) -> Result<(f64, f64)> {
    if outputs.is_empty() {
        return Ok((f64::from(x) / scale, f64::from(y) / scale));
    }
    let output = output_at(outputs, x, y)?;
    Ok((
        f64::from(output.logical_x) + f64::from(x - output.x) / output.scale,
        f64::from(output.logical_y) + f64::from(y - output.y) / output.scale,
    ))
}

/// Logical pointer positions that drag a window from `window` to `target`
/// (workspace pixels of its top-left corner), holding it `grab` pixels in.
fn cross_output_drag(
    outputs: &[WorkspaceOutput],
    window: (i32, i32),
    target: (i32, i32),
    grab: (i32, i32),
) -> Result<((f64, f64), (f64, f64))> {
    let source = output_at(outputs, window.0 + grab.0, window.1 + grab.1)?;
    let from = logical_point(outputs, 1.0, window.0 + grab.0, window.1 + grab.1)?;
    let destination = output_at(outputs, target.0 + grab.0, target.1 + grab.1)?;
    // The grab stays the same logical distance into the window on any output.
    let hold = (
        f64::from(grab.0) / source.scale,
        f64::from(grab.1) / source.scale,
    );
    let corner = (
        f64::from(destination.logical_x) + f64::from(target.0 - destination.x) / destination.scale,
        f64::from(destination.logical_y) + f64::from(target.1 - destination.y) / destination.scale,
    );
    Ok((from, (corner.0 + hold.0, corner.1 + hold.1)))
}

fn button_code(button: u8) -> Result<u32> {
    match button {
        1 => Ok(272),
        2 => Ok(274),
        3 => Ok(273),
        _ => bail!("COSMIC pointer button must be 1, 2 or 3"),
    }
}

/// An offset into a window of `size` pixels such that the window's point at
/// that offset is on a screen of `screen` pixels both at `from` and at `to`.
fn grab_offset(from: i32, to: i32, size: u32, screen: u32) -> Option<i32> {
    let low = 0.max(-from).max(-to);
    let high = (size as i32)
        .min(screen as i32 - from)
        .min(screen as i32 - to);
    (low < high).then(|| low + (high - low) / 2)
}

#[cfg(test)]
mod tests {
    use super::{cross_output_drag, logical_point};
    use crate::workspace::WorkspaceOutput;

    /// Issue 545's layout: 3840x2160 at scale 2 beside 1280x1920 at scale 1.5.
    fn outputs() -> Vec<WorkspaceOutput> {
        vec![
            WorkspaceOutput {
                name: "WINIT-0".into(),
                x: 0,
                y: 0,
                width: 3840,
                height: 2160,
                scale: 2.0,
                logical_x: 0,
                logical_y: 0,
            },
            WorkspaceOutput {
                name: "WINIT-1".into(),
                x: 3840,
                y: 0,
                width: 1280,
                height: 1920,
                scale: 1.5,
                logical_x: 1920,
                logical_y: 0,
            },
        ]
    }

    #[test]
    fn one_output_divides_by_the_session_scale() {
        assert_eq!(logical_point(&[], 1.5, 600, 450).unwrap(), (400.0, 300.0));
    }

    #[test]
    fn each_output_converts_pixels_with_its_own_scale() {
        let outputs = outputs();
        assert_eq!(
            logical_point(&outputs, 2.0, 3838, 2158).unwrap(),
            (1919.0, 1079.0)
        );
        // The first pixel of the second output is its logical origin.
        assert_eq!(
            logical_point(&outputs, 2.0, 3840, 0).unwrap(),
            (1920.0, 0.0)
        );
        assert_eq!(
            logical_point(&outputs, 2.0, 3840 + 300, 150).unwrap(),
            (2120.0, 100.0)
        );
        // Below the shorter output there is no screen.
        assert!(logical_point(&outputs, 2.0, 4000, 2000).is_err());
        assert!(logical_point(&outputs, 2.0, 5120, 0).is_err());
    }

    #[test]
    fn a_drag_across_outputs_lands_the_window_corner_on_the_target_pixel() {
        let outputs = outputs();
        // Window at 200,100 on the first output, held 100,40 pixels in, moved
        // so its corner is 300,150 pixels into the second output.
        let (from, to) =
            cross_output_drag(&outputs, (200, 100), (3840 + 300, 150), (100, 40)).unwrap();
        assert_eq!(from, (150.0, 70.0));
        // The hold is 50,20 logical; the corner is at logical 2120,100.
        assert_eq!(to, (2170.0, 120.0));
        // Within one output this is the plain pixel drag.
        let (from, to) = cross_output_drag(&outputs, (200, 100), (600, 300), (100, 40)).unwrap();
        assert_eq!((from, to), ((150.0, 70.0), (350.0, 170.0)));
    }

    #[test]
    fn grab_offsets_keep_both_drag_ends_on_screen() {
        // A wide window moved right: its centre would leave the screen.
        let ox = super::grab_offset(100, 900, 600, 1200).expect("reachable");
        assert!((0..600).contains(&ox) && 100 + ox < 1200 && 900 + ox < 1200);
        // Moving partly above the screen still works from a lower point.
        let oy = super::grab_offset(50, -100, 400, 900).expect("reachable");
        assert!(-100 + oy >= 0 && 50 + oy < 900);
        // No point of the window would stay on screen.
        assert_eq!(super::grab_offset(0, 1300, 100, 1200), None);
    }
}
