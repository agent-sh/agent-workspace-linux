//! Native COSMIC protocol client. Called only in a deadline-bound helper process.
//! Explicit socket paths prevent fallback to any host desktop.
use anyhow::{bail, Context, Result};
use cosmic_client_toolkit::{
    screencopy::{
        CaptureCursorSession, CaptureFrame, CaptureOptions, CaptureSession, CaptureSource,
        FailureReason, Formats, Frame, ScreencopyCursorSessionData, ScreencopyFrameData,
        ScreencopyFrameDataExt, ScreencopyHandler, ScreencopySessionData, ScreencopyState,
    },
    toplevel_info::{ToplevelInfoHandler, ToplevelInfoState},
    toplevel_management::{ToplevelManagerHandler, ToplevelManagerState},
};
use cosmic_protocols::toplevel_info::v1::client::zcosmic_toplevel_handle_v1::State as WindowState;
use cosmic_protocols::toplevel_management::v1::client::zcosmic_toplevel_manager_v1::ZcosmicToplelevelManagementCapabilitiesV1;
use sctk::{
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    shm::{raw::RawPool, Shm, ShmHandler},
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    os::unix::net::UnixStream,
    path::Path,
    sync::Mutex,
};
use wayland_client::{
    delegate_noop,
    globals::registry_queue_init,
    protocol::{wl_buffer, wl_output, wl_pointer, wl_seat},
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1;
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1, zwlr_output_configuration_v1, zwlr_output_head_v1,
    zwlr_output_manager_v1, zwlr_output_mode_v1,
};

#[derive(Default)]
struct Head {
    name: String,
    enabled: bool,
    scale: f64,
    position: (i32, i32),
    mode: Option<zwlr_output_mode_v1::ZwlrOutputModeV1>,
}
/// One enabled output. Workspace coordinates put outputs side by side at
/// their physical size, in name order; `origin` is this output's left edge.
struct Screen {
    name: String,
    output: wl_output::WlOutput,
    head: zwlr_output_head_v1::ZwlrOutputHeadV1,
    mode: (i32, i32),
    scale: f64,
    position: (i32, i32),
    origin: i32,
}
/// WINIT-2 before WINIT-10: shorter names first, then by name.
fn output_order(a: &str, b: &str) -> std::cmp::Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}
/// Size of an output in the compositor's logical layout, rounded as COSMIC does.
pub(crate) fn logical_size(mode: (i32, i32), scale: f64) -> (i32, i32) {
    (
        (f64::from(mode.0) / scale).round() as i32,
        (f64::from(mode.1) / scale).round() as i32,
    )
}
/// The output a window is on: the one holding its centre, else the first one
/// that reports it. `geometries` has one entry per output, in output order.
fn window_screen(
    geometries: &[Option<(i32, i32, i32, i32)>],
    sizes: &[(i32, i32)],
) -> Option<usize> {
    let reported = |index: &usize| geometries[*index].is_some();
    (0..geometries.len())
        .filter(reported)
        .find(|index| {
            let (x, y, width, height) = geometries[*index].unwrap();
            let (cx, cy) = (x + width / 2, y + height / 2);
            (0..sizes[*index].0).contains(&cx) && (0..sizes[*index].1).contains(&cy)
        })
        .or_else(|| (0..geometries.len()).find(reported))
}
struct State {
    registry: RegistryState,
    output: OutputState,
    windows: ToplevelInfoState,
    manager: ToplevelManagerState,
    capture: ScreencopyState,
    shm: Shm,
    seat: wl_seat::WlSeat,
    output_manager: zwlr_output_manager_v1::ZwlrOutputManagerV1,
    heads: HashMap<zwlr_output_head_v1::ZwlrOutputHeadV1, Head>,
    modes: HashMap<zwlr_output_mode_v1::ZwlrOutputModeV1, (i32, i32)>,
    serial: Option<u32>,
    pending_windows: HashSet<wayland_client::backend::ObjectId>,
    capabilities: Vec<u32>,
    pixels: Option<(u32, u32, Vec<u8>, WEnum<wl_output::Transform>)>,
    failure: Option<String>,
    configured: Option<bool>,
    pointer: Option<(i32, i32)>,
}
impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    sctk::registry_handlers!(OutputState);
}
impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}
impl ToplevelInfoHandler for State {
    fn toplevel_info_state(&mut self) -> &mut ToplevelInfoState {
        &mut self.windows
    }
    fn new_toplevel(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ExtForeignToplevelHandleV1,
    ) {
    }
    fn update_toplevel(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ExtForeignToplevelHandleV1,
    ) {
    }
    fn toplevel_closed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ExtForeignToplevelHandleV1,
    ) {
    }
}
impl ToplevelManagerHandler for State {
    fn toplevel_manager_state(&mut self) -> &mut ToplevelManagerState {
        &mut self.manager
    }
    fn capabilities(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        v: Vec<WEnum<ZcosmicToplelevelManagementCapabilitiesV1>>,
    ) {
        self.capabilities = v.into_iter().map(u32::from).collect();
    }
}
impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}
struct Buffer {
    data: ScreencopyFrameData,
    pool: Mutex<RawPool>,
    width: u32,
    height: u32,
}
impl ScreencopyFrameDataExt for Buffer {
    fn screencopy_frame_data(&self) -> &ScreencopyFrameData {
        &self.data
    }
}
impl ScreencopyHandler for State {
    fn screencopy_state(&mut self) -> &mut ScreencopyState {
        &mut self.capture
    }
    fn init_done(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        session: &CaptureSession,
        formats: &Formats,
    ) {
        let (w, h) = formats.buffer_size;
        if w == 0
            || h == 0
            || w > 32768
            || h > 32768
            || !formats
                .shm_formats
                .contains(&wayland_client::protocol::wl_shm::Format::Abgr8888)
        {
            self.failure = Some("unsupported or invalid COSMIC SHM capture format".into());
            return;
        }
        let result = (|| -> Result<()> {
            let mut pool = RawPool::new(w as usize * h as usize * 4, &self.shm)?;
            let buffer = pool.create_buffer(
                0,
                w as i32,
                h as i32,
                w as i32 * 4,
                wayland_client::protocol::wl_shm::Format::Abgr8888,
                (),
                qh,
            );
            session.capture(
                &buffer,
                &[],
                qh,
                Buffer {
                    data: ScreencopyFrameData::default(),
                    pool: Mutex::new(pool),
                    width: w,
                    height: h,
                },
            );
            Ok(())
        })();
        if let Err(e) = result {
            self.failure = Some(e.to_string());
        }
    }
    fn stopped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &CaptureSession) {
        self.failure = Some("COSMIC capture session stopped".into());
    }
    fn ready(&mut self, _: &Connection, _: &QueueHandle<Self>, frame: &CaptureFrame, info: Frame) {
        let data = frame.data::<Buffer>().expect("owned capture buffer");
        let mut pool = data.pool.lock().unwrap();
        self.pixels = Some((
            data.width,
            data.height,
            pool.mmap().to_vec(),
            info.transform,
        ));
    }
    fn failed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &CaptureFrame,
        why: WEnum<FailureReason>,
    ) {
        self.failure = Some(format!("COSMIC capture failed: {why:?}"));
    }
    fn cursor_position(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &CaptureCursorSession,
        x: i32,
        y: i32,
    ) {
        self.pointer = Some((x, y));
    }
}
impl Dispatch<zwlr_output_manager_v1::ZwlrOutputManagerV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &zwlr_output_manager_v1::ZwlrOutputManagerV1,
        e: zwlr_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            zwlr_output_manager_v1::Event::Head { head } => {
                s.heads.insert(head, Head::default());
            }
            zwlr_output_manager_v1::Event::Done { serial } => s.serial = Some(serial),
            _ => {}
        }
    }
    wayland_client::event_created_child!(State,zwlr_output_manager_v1::ZwlrOutputManagerV1,[0 => (zwlr_output_head_v1::ZwlrOutputHeadV1,())]);
}
impl Dispatch<zwlr_output_head_v1::ZwlrOutputHeadV1, ()> for State {
    fn event(
        s: &mut Self,
        p: &zwlr_output_head_v1::ZwlrOutputHeadV1,
        e: zwlr_output_head_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let h = s.heads.entry(p.clone()).or_default();
        match e {
            zwlr_output_head_v1::Event::Name { name } => h.name = name,
            zwlr_output_head_v1::Event::Position { x, y } => h.position = (x, y),
            zwlr_output_head_v1::Event::Enabled { enabled } => h.enabled = enabled != 0,
            zwlr_output_head_v1::Event::Scale { scale } => h.scale = scale,
            zwlr_output_head_v1::Event::CurrentMode { mode } => h.mode = Some(mode),
            _ => {}
        }
    }
    wayland_client::event_created_child!(State,zwlr_output_head_v1::ZwlrOutputHeadV1,[3 => (zwlr_output_mode_v1::ZwlrOutputModeV1,())]);
}
impl Dispatch<zwlr_output_mode_v1::ZwlrOutputModeV1, ()> for State {
    fn event(
        s: &mut Self,
        p: &zwlr_output_mode_v1::ZwlrOutputModeV1,
        e: zwlr_output_mode_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_output_mode_v1::Event::Size { width, height } = e {
            s.modes.insert(p.clone(), (width, height));
        }
    }
}
impl Dispatch<zwlr_output_configuration_v1::ZwlrOutputConfigurationV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &zwlr_output_configuration_v1::ZwlrOutputConfigurationV1,
        e: zwlr_output_configuration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            zwlr_output_configuration_v1::Event::Succeeded => s.configured = Some(true),
            zwlr_output_configuration_v1::Event::Failed
            | zwlr_output_configuration_v1::Event::Cancelled => s.configured = Some(false),
            _ => {}
        }
    }
}
sctk::delegate_output!(State);
sctk::delegate_registry!(State);
sctk::delegate_shm!(State);
use cosmic_client_toolkit::{toplevel_info::ToplevelUserData, GlobalData};
use cosmic_protocols::toplevel_info::v1::client::{
    zcosmic_toplevel_handle_v1::ZcosmicToplevelHandleV1,
    zcosmic_toplevel_info_v1::ZcosmicToplevelInfoV1,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1, ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1,
};
wayland_client::delegate_dispatch!(State:[ZcosmicToplevelInfoV1:GlobalData]=>ToplevelInfoState);
wayland_client::delegate_dispatch!(State:[ZcosmicToplevelHandleV1:GlobalData]=>ToplevelInfoState);
wayland_client::delegate_dispatch!(State:[ExtForeignToplevelListV1:GlobalData]=>ToplevelInfoState);
impl Dispatch<ExtForeignToplevelHandleV1, ToplevelUserData> for State {
    fn event(
        s: &mut Self,
        p: &ExtForeignToplevelHandleV1,
        e: ext_foreign_toplevel_handle_v1::Event,
        d: &ToplevelUserData,
        c: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if matches!(e, ext_foreign_toplevel_handle_v1::Event::Closed) {
            s.pending_windows.remove(&p.id());
        } else {
            s.pending_windows.insert(p.id());
        }
        <ToplevelInfoState as Dispatch<ExtForeignToplevelHandleV1, ToplevelUserData, Self>>::event(
            s, p, e, d, c, q,
        );
    }
}
cosmic_client_toolkit::delegate_toplevel_manager!(State);
cosmic_client_toolkit::delegate_screencopy!(State);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ignore wl_pointer::WlPointer);
delegate_noop!(State: ignore zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1);

/// Every invocation must run under a process deadline, including registry setup.
pub(crate) fn run(socket: &Path, operation: &str, args: &Value) -> Result<Value> {
    let connection = Connection::from_socket(
        UnixStream::connect(socket).context("connect private COSMIC display")?,
    )?;
    let (globals, mut queue) = registry_queue_init(&connection)?;
    let qh = queue.handle();
    let registry = RegistryState::new(&globals);
    let windows = ToplevelInfoState::try_new(&registry, &qh)
        .context("COSMIC toplevel protocol unavailable")?;
    if windows.cosmic_toplevel_info.is_none() {
        bail!("COSMIC geometry protocol unavailable");
    }
    let manager = ToplevelManagerState::try_new(&registry, &qh)
        .context("COSMIC management protocol unavailable")?;
    let mut state = State {
        output: OutputState::new(&globals, &qh),
        shm: Shm::bind(&globals, &qh)?,
        capture: ScreencopyState::new(&globals, &qh),
        seat: globals.bind(&qh, 1..=9, ())?,
        output_manager: globals.bind(&qh, 4..=4, ())?,
        registry,
        windows,
        manager,
        heads: HashMap::new(),
        modes: HashMap::new(),
        serial: None,
        pending_windows: HashSet::new(),
        capabilities: vec![],
        pixels: None,
        failure: None,
        configured: None,
        pointer: None,
    };
    queue.roundtrip(&mut state)?;
    while state.serial.is_none() || state.windows.toplevels().count() < state.pending_windows.len()
    {
        queue.blocking_dispatch(&mut state)?;
    }
    let screens = screens(&state)?;
    let output = screens[0].output.clone();
    let scale = screens[0].scale;
    let canvas = (
        screens.iter().map(|s| s.mode.0).sum::<i32>(),
        screens.iter().map(|s| s.mode.1).max().unwrap_or(0),
    );
    if operation == "scale" {
        let requested = match args["scales"].as_array() {
            Some(scales) => scales
                .iter()
                .map(|s| s.as_f64().context("scale missing"))
                .collect::<Result<Vec<_>>>()?,
            None => vec![args["scale"].as_f64().context("scale missing")?],
        };
        if requested.len() != screens.len() {
            bail!(
                "COSMIC has {} outputs, not the {} requested",
                screens.len(),
                requested.len()
            );
        }
        if requested.iter().any(|s| !s.is_finite() || *s <= 0.) {
            bail!("scale must be positive");
        }
        let config = state
            .output_manager
            .create_configuration(state.serial.unwrap(), &qh, ());
        let mut left = 0;
        for (screen, requested) in screens.iter().zip(&requested) {
            let change = config.enable_head(&screen.head, &qh, ());
            change.set_scale(*requested);
            if screens.len() > 1 {
                // Left to right in logical space, with no gap or overlap.
                change.set_position(left, 0);
                left += logical_size(screen.mode, *requested).0;
            }
        }
        config.apply();
        while state.configured.is_none() {
            queue.blocking_dispatch(&mut state)?;
        }
        if state.configured != Some(true) {
            bail!("COSMIC rejected requested output scale");
        }
        return Ok(json!({"applied":true}));
    }
    if operation == "snapshot" {
        let sizes = screens
            .iter()
            .map(|s| logical_size(s.mode, s.scale))
            .collect::<Vec<_>>();
        let windows=state.windows.toplevels().map(|w|->Result<Value>{
            let geometries = screens
                .iter()
                .map(|s| w.geometry.get(&s.output).map(|g| (g.x, g.y, g.width, g.height)))
                .collect::<Vec<_>>();
            let index = window_screen(&geometries, &sizes).context("COSMIC window geometry not ready")?;
            let (screen, g) = (&screens[index], geometries[index].unwrap());
            let scale = screen.scale;
            Ok(json!({"id":w.identifier,"title":w.title,"app_id":null,"pid":null,"wm_class":w.app_id,"wm_instance":w.app_id,"visible":!w.state.contains(&WindowState::Minimized),"focused":w.state.contains(&WindowState::Activated),"geometry":{"x":screen.origin+(f64::from(g.0)*scale).round() as i32,"y":(f64::from(g.1)*scale).round() as i32,"width":(f64::from(g.2)*scale).round() as u32,"height":(f64::from(g.3)*scale).round() as u32,"screen":index}}))
        }).collect::<Result<Vec<_>>>()?;
        let outputs = screens
            .iter()
            .map(|s| json!({"name":s.name,"x":s.origin,"y":0,"width":s.mode.0,"height":s.mode.1,"scale":s.scale,"logical_x":s.position.0,"logical_y":s.position.1}))
            .collect::<Vec<_>>();
        return Ok(
            json!({"width":canvas.0,"height":canvas.1,"scale":scale,"outputs":outputs,"windows":windows,"capabilities":state.capabilities}),
        );
    }
    let id = args["id"].as_str();
    let target = id
        .map(|id| {
            state
                .windows
                .toplevels()
                .find(|w| w.identifier == id)
                .cloned()
                .context("COSMIC window no longer exists")
        })
        .transpose()?;
    match operation {
        "capture" => {
            let image = match target.as_ref() {
                Some(w) => capture(
                    &mut state,
                    &mut queue,
                    &qh,
                    &CaptureSource::Toplevel(w.foreign_toplevel.clone()),
                )?,
                None if screens.len() == 1 => {
                    capture(&mut state, &mut queue, &qh, &CaptureSource::Output(output))?
                }
                None => {
                    // Outputs side by side at their own pixel size. The area
                    // below a shorter output belongs to no output and is black.
                    let mut all = image::RgbaImage::from_pixel(
                        canvas.0 as u32,
                        canvas.1 as u32,
                        image::Rgba([0, 0, 0, 255]),
                    );
                    for screen in &screens {
                        let part = capture(
                            &mut state,
                            &mut queue,
                            &qh,
                            &CaptureSource::Output(screen.output.clone()),
                        )?;
                        image::imageops::replace(&mut all, &part, i64::from(screen.origin), 0);
                    }
                    all
                }
            };
            let path = args["path"].as_str().context("capture path missing")?;
            image.save(path)?;
            Ok(json!({"width":image.width(),"height":image.height()}))
        }
        "pointer" => {
            let pointer = state.seat.get_pointer(&qh, ());
            // COSMIC reports a position only on the output the pointer is on.
            let mut found = None;
            let mut attempts = 0;
            while found.is_none() && attempts < 40 {
                attempts += 1;
                for (index, screen) in screens.iter().enumerate() {
                    state.pointer = None;
                    let _cursor = state.capture.capturer().create_cursor_session(
                        &CaptureSource::Output(screen.output.clone()),
                        &pointer,
                        &qh,
                        ScreencopyCursorSessionData::default(),
                    )?;
                    if screens.len() == 1 {
                        while state.pointer.is_none() {
                            queue.blocking_dispatch(&mut state)?;
                        }
                    } else {
                        queue.roundtrip(&mut state)?;
                        queue.roundtrip(&mut state)?;
                    }
                    if let Some(position) = state.pointer {
                        found = Some((index, position));
                        break;
                    }
                }
            }
            let (index, (x, y)) = found.context("COSMIC pointer is on no output")?;
            let screen = &screens[index];
            let info = state
                .output
                .info(&screen.output)
                .context("COSMIC output info missing")?;
            let (x, y) = match info.transform {
                wl_output::Transform::Normal => (x, y),
                wl_output::Transform::Flipped180 => (x, screen.mode.1 - y),
                _ => bail!("unsupported COSMIC pointer transform"),
            };
            Ok(json!({"x":screen.origin + x,"y":y,"screen":index}))
        }
        "focus" | "close" | "minimize" | "show" => {
            let target = target.context("window id missing")?;
            let handle = target.cosmic_toplevel.context("COSMIC handle missing")?;
            match operation {
                "focus" => state.manager.manager.activate(&handle, &state.seat),
                "close" => state.manager.manager.close(&handle),
                "minimize" => state.manager.manager.set_minimized(&handle),
                "show" => state.manager.manager.unset_minimized(&handle),
                _ => unreachable!(),
            }
            queue.roundtrip(&mut state)?;
            Ok(json!({"sent":true}))
        }
        _ => bail!("unknown COSMIC operation {operation}"),
    }
}

/// Enabled outputs in name order, each with its Wayland output object.
fn screens(state: &State) -> Result<Vec<Screen>> {
    let mut heads = state
        .heads
        .iter()
        .filter(|(_, h)| h.enabled)
        .collect::<Vec<_>>();
    heads.sort_by(|a, b| output_order(&a.1.name, &b.1.name));
    let outputs = state.output.outputs().collect::<Vec<_>>();
    let mut screens = Vec::new();
    let mut origin = 0;
    for (head, head_state) in &heads {
        let output = if heads.len() == 1 && outputs.len() == 1 {
            outputs[0].clone()
        } else {
            outputs
                .iter()
                .find(|o| {
                    state
                        .output
                        .info(o)
                        .is_some_and(|info| info.name.as_deref() == Some(&head_state.name))
                })
                .with_context(|| format!("COSMIC output {} is not ready", head_state.name))?
                .clone()
        };
        let mode = *head_state
            .mode
            .as_ref()
            .and_then(|m| state.modes.get(m))
            .context("COSMIC output mode missing")?;
        if !head_state.scale.is_finite() || head_state.scale <= 0. {
            bail!("invalid COSMIC output scale");
        }
        screens.push(Screen {
            name: head_state.name.clone(),
            output,
            head: (*head).clone(),
            mode,
            scale: head_state.scale,
            position: head_state.position,
            origin,
        });
        origin += mode.0;
    }
    if screens.is_empty() {
        bail!("COSMIC has no enabled output");
    }
    Ok(screens)
}

/// One frame of `source`, turned upright.
fn capture(
    state: &mut State,
    queue: &mut wayland_client::EventQueue<State>,
    qh: &QueueHandle<State>,
    source: &CaptureSource,
) -> Result<image::RgbaImage> {
    state.pixels = None;
    let _session = state.capture.capturer().create_session(
        source,
        CaptureOptions::empty(),
        qh,
        ScreencopySessionData::default(),
    )?;
    while state.pixels.is_none() && state.failure.is_none() {
        queue.blocking_dispatch(state)?;
    }
    if let Some(f) = state.failure.take() {
        bail!(f);
    }
    let (w, h, pixels, transform) = state.pixels.take().context("capture returned no image")?;
    let raw = image::RgbaImage::from_raw(w, h, pixels).context("invalid image dimensions")?;
    use image::imageops as op;
    Ok(match transform {
        WEnum::Value(wl_output::Transform::Normal) => raw,
        WEnum::Value(wl_output::Transform::_90) => op::rotate270(&raw),
        WEnum::Value(wl_output::Transform::_180) => op::rotate180(&raw),
        WEnum::Value(wl_output::Transform::_270) => op::rotate90(&raw),
        WEnum::Value(wl_output::Transform::Flipped) => op::flip_horizontal(&raw),
        WEnum::Value(wl_output::Transform::Flipped180) => op::flip_vertical(&raw),
        _ => bail!("unsupported COSMIC capture transform {transform:?}"),
    })
}

#[cfg(test)]
mod tests {
    use super::{logical_size, output_order, window_screen};

    #[test]
    fn outputs_order_by_number_not_by_text() {
        let mut names = vec!["WINIT-10", "WINIT-2", "WINIT-0", "WINIT-1"];
        names.sort_by(|a, b| output_order(a, b));
        assert_eq!(names, ["WINIT-0", "WINIT-1", "WINIT-2", "WINIT-10"]);
    }

    #[test]
    fn logical_sizes_round_like_the_compositor() {
        assert_eq!(logical_size((3840, 2160), 2.0), (1920, 1080));
        assert_eq!(logical_size((1280, 1920), 1.5), (853, 1280));
        assert_eq!(logical_size((1600, 1000), 1.5), (1067, 667));
    }

    #[test]
    fn a_window_belongs_to_the_output_holding_its_centre() {
        let sizes = [(1920, 1080), (853, 1280)];
        // Reported by one output only.
        assert_eq!(
            window_screen(&[None, Some((10, 10, 300, 200))], &sizes),
            Some(1)
        );
        // Reported relative to both: it lies right of the first output.
        assert_eq!(
            window_screen(
                &[Some((2000, 50, 300, 200)), Some((80, 50, 300, 200))],
                &sizes
            ),
            Some(1)
        );
        // Mostly off every output: the first that reports it.
        assert_eq!(
            window_screen(&[Some((-400, 50, 300, 200)), None], &sizes),
            Some(0)
        );
        assert_eq!(window_screen(&[None, None], &sizes), None);
    }
}
