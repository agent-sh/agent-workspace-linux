//! One step executor shared by workspace_batch, recipe_run and the
//! workspace_ui_* tools. Steps use the same JSON shape as the Windows and
//! macOS workspaces, so a recipe book moves between them. Every executed step
//! is written to the workspace event log as a "step" event; text the step
//! types, pastes or sets is stored only when the batch is recordable.
use crate::atspi::{self, Scope, Selector, SetValue, Tree};
use crate::browser;
use crate::permissions::McpPermissionState;
use crate::workspace::{
    self, EnvVar, IpcResponse, LaunchSpec, ScrollDirection, WorkspaceScreenshot, WorkspaceStatus,
    WorkspaceWindow,
};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

pub const STEP_ACTIONS: &[&str] = &[
    "click",
    "double_click",
    "right_click",
    "move",
    "drag",
    "scroll",
    "key",
    "keys",
    "type",
    "paste",
    "set_text",
    "wait",
    "wait_window",
    "wait_window_gone",
    "focus_window",
    "move_window",
    "resize_window",
    "maximize_window",
    "close_window",
    "launch",
    "ui_find",
    "ui_invoke",
    "ui_set_value",
    "ui_read",
    "ui_focus",
    "ui_wait",
    "screenshot",
    "open_browser",
    "browser_navigate",
    "browser_click",
    "browser_snapshot",
    "browser_type",
    "browser_screenshot",
];

/// What every step of one batch shares.
pub struct Env<'a> {
    pub id: &'a str,
    pub permissions: &'a McpPermissionState,
    /// Store typed, pasted and set text in the event log as given.
    pub recordable: bool,
}

#[derive(Default)]
pub struct Ctx {
    /// Window of the previous window-targeted step; keyboard and ui steps
    /// without a target go there.
    pub last_window: Option<WorkspaceWindow>,
    pub shots: Vec<WorkspaceScreenshot>,
    status: Option<WorkspaceStatus>,
    /// Windows that steps of this batch named by session ids, so a step
    /// after the window closed (wait_window_gone) is still logged with it.
    named_windows: Vec<(WorkspaceWindow, Vec<(&'static str, String)>)>,
}

impl Ctx {
    fn status(&mut self, id: &str) -> Result<&WorkspaceStatus> {
        if self.status.is_none() {
            self.status = Some(workspace::status_workspace(id)?);
        }
        Ok(self.status.as_ref().expect("status was just set"))
    }
}

fn text<'a>(step: &'a Value, key: &str) -> Option<&'a str> {
    step.get(key).and_then(Value::as_str)
}

fn int(step: &Value, key: &str) -> Option<i64> {
    step.get(key).and_then(|value| {
        value
            .as_i64()
            .or_else(|| value.as_f64().map(|number| number.round() as i64))
            .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
    })
}

fn flag(step: &Value, key: &str) -> Option<bool> {
    step.get(key).and_then(Value::as_bool)
}

fn need_int(step: &Value, key: &str, action: &str) -> Result<i32> {
    let value = int(step, key).ok_or_else(|| anyhow!("{action} needs {key}"))?;
    i32::try_from(value).map_err(|_| anyhow!("{key} is out of range"))
}

/// Turn a failed IPC response into an error.
fn checked(response: Result<IpcResponse>) -> Result<IpcResponse> {
    let response = response?;
    if !response.ok {
        bail!("{}", response.message);
    }
    Ok(response)
}

fn window_brief(window: &WorkspaceWindow) -> Value {
    json!({"id": window.id, "title": window.title, "app_id": window.app_id})
}

/// The window a step names: "window": {...} or the same keys on the step.
/// "app" is the launch name or app id.
#[derive(Debug, Clone, Default)]
pub struct Target {
    pub window_id: Option<String>,
    pub title_contains: Option<String>,
    pub class_contains: Option<String>,
    pub pid: Option<u32>,
    pub app_id: Option<String>,
}

impl Target {
    pub fn of(step: &Value) -> Self {
        let window = step.get("window").filter(|value| value.is_object());
        let get = |key: &str| -> Option<Value> {
            window
                .and_then(|window| window.get(key))
                .or_else(|| step.get(key))
                .filter(|value| !value.is_null())
                .cloned()
        };
        let string = |key: &str| {
            get(key).and_then(|value| match value {
                Value::String(text) if !text.is_empty() => Some(text),
                Value::Number(number) => Some(number.to_string()),
                _ => None,
            })
        };
        Self {
            window_id: string("window_id"),
            title_contains: string("title_contains"),
            class_contains: string("class_contains"),
            pid: get("pid")
                .and_then(|value| value.as_u64())
                .and_then(|pid| u32::try_from(pid).ok()),
            app_id: string("app_id").or_else(|| string("app")),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.window_id.is_none()
            && self.title_contains.is_none()
            && self.class_contains.is_none()
            && self.pid.is_none()
            && self.app_id.is_none()
    }

    fn last(ctx: &Ctx) -> Self {
        Self {
            window_id: ctx.last_window.as_ref().map(|window| window.id.clone()),
            ..Self::default()
        }
    }

    /// The step's own target, else the previous step's window.
    fn or_last(step: &Value, ctx: &Ctx) -> Self {
        let target = Self::of(step);
        if target.is_empty() {
            Self::last(ctx)
        } else {
            target
        }
    }
}

fn remember(ctx: &mut Ctx, response: &IpcResponse) -> Option<Value> {
    let window = response
        .windows
        .as_ref()
        .and_then(|windows| windows.first())
        .or(response.active_window.as_ref())?
        .clone();
    let brief = window_brief(&window);
    ctx.last_window = Some(window);
    Some(brief)
}

fn summary(ctx: &mut Ctx, response: &IpcResponse, mut detail: Map<String, Value>) -> Value {
    if let Some(window) = remember(ctx, response) {
        detail.insert("window".into(), window);
    }
    Value::Object(detail)
}

/// Resolve the step's window (or the previous one, or the active one).
fn resolve_window(env: &Env<'_>, step: &Value, ctx: &mut Ctx) -> Result<Option<WorkspaceWindow>> {
    let target = Target::or_last(step, ctx);
    if target.is_empty() {
        let response = checked(workspace::active_window(env.id))?;
        return Ok(response.active_window);
    }
    let response = checked(workspace::list_windows(
        env.id,
        false,
        target.title_contains.clone(),
        target.class_contains.clone(),
        target.pid,
        target.app_id.clone(),
    ))?;
    let windows = response.windows.unwrap_or_default();
    let window = match &target.window_id {
        Some(id) => windows.into_iter().find(|window| &window.id == id),
        None => windows.into_iter().next(),
    };
    match window {
        Some(window) => {
            ctx.last_window = Some(window.clone());
            Ok(Some(window))
        }
        None => bail!(
            "no visible workspace window matches {}",
            describe_target(&target)
        ),
    }
}

fn describe_target(target: &Target) -> String {
    let mut parts = Vec::new();
    if let Some(id) = &target.window_id {
        parts.push(format!("window_id={id}"));
    }
    if let Some(title) = &target.title_contains {
        parts.push(format!("title_contains={title:?}"));
    }
    if let Some(class) = &target.class_contains {
        parts.push(format!("class_contains={class:?}"));
    }
    if let Some(pid) = target.pid {
        parts.push(format!("pid={pid}"));
    }
    if let Some(app) = &target.app_id {
        parts.push(format!("app={app:?}"));
    }
    parts.join(", ")
}

/// The window id a step names, checked against its other selectors: a
/// step that gives both acts on that window only, and fails when it does not
/// match them.
fn checked_window_id(env: &Env<'_>, target: &Target) -> Result<Option<String>> {
    let Some(window_id) = target.window_id.clone() else {
        return Ok(None);
    };
    if target.title_contains.is_none()
        && target.class_contains.is_none()
        && target.pid.is_none()
        && target.app_id.is_none()
    {
        return Ok(Some(window_id));
    }
    let response = checked(workspace::list_windows(
        env.id,
        true,
        target.title_contains.clone(),
        target.class_contains.clone(),
        target.pid,
        target.app_id.clone(),
    ))?;
    if response
        .windows
        .unwrap_or_default()
        .iter()
        .any(|window| window.id == window_id)
    {
        Ok(Some(window_id))
    } else {
        bail!(
            "window {window_id} does not match {}",
            describe_target(target)
        )
    }
}

/// The accessibility tree of the step's window app.
fn tree(env: &Env<'_>, step: &Value, ctx: &mut Ctx) -> Result<Tree> {
    let window = resolve_window(env, step, ctx)?;
    let scope = Scope {
        pid: window.as_ref().and_then(|window| window.pid),
        window_title: window.as_ref().map(|window| window.title.clone()),
        window_origin: window
            .as_ref()
            .map(|window| (window.geometry.x, window.geometry.y)),
    };
    let status = ctx.status(env.id)?.clone();
    Tree::open(&status, scope)
}

fn modifier(name: &str) -> Result<&'static str> {
    Ok(match name.trim().to_lowercase().as_str() {
        "ctrl" | "control" => "ctrl",
        "shift" => "shift",
        "alt" | "option" | "opt" => "alt",
        "super" | "cmd" | "command" | "win" | "windows" | "meta" | "logo" => "super",
        other => bail!("unknown modifier {other:?}; use ctrl, shift, alt or super"),
    })
}

/// xdotool key names for the key words the sibling workspaces use.
fn key_name(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    let mapped = match lower.as_str() {
        "enter" | "return" => "Return",
        "esc" | "escape" => "Escape",
        "tab" => "Tab",
        "backspace" | "back" => "BackSpace",
        "delete" | "del" => "Delete",
        "insert" | "ins" => "Insert",
        "space" | " " => "space",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        "home" => "Home",
        "end" => "End",
        "pageup" | "page_up" | "pgup" | "prior" => "Prior",
        "pagedown" | "page_down" | "pgdn" | "next" => "Next",
        "menu" | "apps" => "Menu",
        "ctrl" | "control" => "ctrl",
        "shift" => "shift",
        "alt" => "alt",
        "super" | "cmd" | "command" | "win" => "super",
        _ => {
            if let Some(number) = lower
                .strip_prefix('f')
                .and_then(|rest| rest.parse::<u8>().ok())
            {
                if (1..=24).contains(&number) {
                    return format!("F{number}");
                }
            }
            return name.trim().to_string();
        }
    };
    mapped.to_string()
}

/// "key" plus "modifiers" ("ctrl+shift", "ctrl,shift" or ["ctrl","shift"])
/// as one xdotool chord.
pub fn key_chord(step: &Value) -> Result<String> {
    let key = text(step, "key")
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| anyhow!("key needs \"key\""))?;
    let mut parts: Vec<String> = Vec::new();
    match step.get("modifiers") {
        Some(Value::String(mods)) => {
            for part in mods
                .split(['+', ','])
                .filter(|part| !part.trim().is_empty())
            {
                parts.push(modifier(part)?.to_string());
            }
        }
        Some(Value::Array(mods)) => {
            for part in mods.iter().filter_map(Value::as_str) {
                parts.push(modifier(part)?.to_string());
            }
        }
        _ => {}
    }
    if key.len() > 1 && key.contains('+') {
        parts.extend(key.split('+').map(key_name));
    } else {
        parts.push(key_name(key));
    }
    Ok(parts.join("+"))
}

fn send_key(env: &Env<'_>, target: &Target, chord: String) -> Result<IpcResponse> {
    if target.is_empty() {
        checked(workspace::key(env.id, chord))
    } else {
        checked(workspace::key_window(
            env.id,
            target.window_id.clone(),
            target.title_contains.clone(),
            target.class_contains.clone(),
            target.pid,
            target.app_id.clone(),
            chord,
            None,
        ))
    }
}

fn send_text(env: &Env<'_>, target: &Target, value: String) -> Result<IpcResponse> {
    if target.is_empty() {
        checked(workspace::type_text(env.id, value))
    } else {
        checked(workspace::type_window(
            env.id,
            target.window_id.clone(),
            target.title_contains.clone(),
            target.class_contains.clone(),
            target.pid,
            target.app_id.clone(),
            value,
            None,
        ))
    }
}

/// Finish a set_value that the toolkit refused over AT-SPI: focus the field,
/// select its text and type the new text, then read it back.
fn type_into(
    env: &Env<'_>,
    step: &Value,
    ctx: &mut Ctx,
    target: atspi::TypingTarget<'_>,
    value: &str,
) -> Result<Value> {
    target.focus()?;
    let keys = Target::or_last(step, ctx);
    send_key(env, &keys, "ctrl+a".to_string())?;
    if value.is_empty() {
        send_key(env, &keys, "BackSpace".to_string())?;
    } else {
        send_text(env, &keys, value.to_string())?;
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let now = target.text().unwrap_or_default();
        if now == value {
            return Ok(target.result("typed"));
        }
        if Instant::now() >= deadline {
            bail!("typed the value but the field reads back {} characters, not the {} given; check the field", now.chars().count(), value.chars().count());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn depth(step: &Value, default: usize) -> usize {
    int(step, "max_depth")
        .map(|depth| depth.clamp(1, 60) as usize)
        .unwrap_or(default)
}

fn scroll_direction(step: &Value) -> Result<(ScrollDirection, u8)> {
    let amount = int(step, "amount");
    let clicks = int(step, "clicks");
    let direction = match text(step, "direction").map(str::to_lowercase).as_deref() {
        Some("up") => ScrollDirection::Up,
        Some("down") => ScrollDirection::Down,
        Some("left") => ScrollDirection::Left,
        Some("right") => ScrollDirection::Right,
        Some(other) => bail!("unknown scroll direction {other:?}"),
        // Wheel clicks as the sibling workspaces count them: negative is down.
        None if clicks.unwrap_or(-3) < 0 => ScrollDirection::Down,
        None => ScrollDirection::Up,
    };
    let ticks = amount.or(clicks.map(i64::abs)).unwrap_or(3).clamp(1, 100) as u8;
    Ok((direction, ticks))
}

fn launch_spec(step: &Value) -> Result<LaunchSpec> {
    let mut command: Vec<String> = match step.get("command") {
        Some(Value::String(program)) if !program.trim().is_empty() => vec![program.clone()],
        Some(Value::Array(argv)) => argv
            .iter()
            .filter_map(|part| part.as_str().map(str::to_string))
            .collect(),
        _ => bail!("launch needs \"command\""),
    };
    if let Some(Value::Array(args)) = step.get("args") {
        command.extend(
            args.iter()
                .filter_map(|arg| arg.as_str().map(str::to_string)),
        );
    }
    if command.is_empty() {
        bail!("launch needs \"command\"");
    }
    Ok(LaunchSpec {
        command,
        name: text(step, "name").map(str::to_string),
        profile_id: None,
        cwd: text(step, "cwd").map(PathBuf::from),
        env: match step.get("env") {
            Some(Value::Object(vars)) => vars
                .iter()
                .map(|(name, value)| EnvVar {
                    name: name.clone(),
                    value: value
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| value.to_string()),
                })
                .collect(),
            _ => Vec::new(),
        },
    })
}

/// The browser and page a browser step names. Without one, the page the
/// workspace used or opened last.
struct BrowserPick {
    app_id: Option<String>,
    user_data_dir: Option<PathBuf>,
    target_id: Option<String>,
    title_contains: Option<String>,
    url_contains: Option<String>,
    timeout_ms: Option<u64>,
}

fn browser_pick(step: &Value) -> BrowserPick {
    let string = |key: &str| {
        text(step, key)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    BrowserPick {
        app_id: string("app_id").or_else(|| string("app")),
        user_data_dir: string("user_data_dir").map(PathBuf::from),
        target_id: string("target_id"),
        title_contains: string("title_contains"),
        url_contains: string("url_contains"),
        timeout_ms: int(step, "timeout_ms").map(|ms| ms.clamp(0, 120_000) as u64),
    }
}

/// A browser tool response without the fields meant for a whole MCP reply.
fn browser_detail(value: impl serde::Serialize) -> Result<Value> {
    let mut value = serde_json::to_value(value)?;
    if let Some(object) = value.as_object_mut() {
        for key in [
            "agent_mode",
            "target_handles",
            "recovery_hints",
            "ok",
            "message",
            "id",
        ] {
            object.remove(key);
        }
    }
    Ok(value)
}

fn run_browser_step(env: &Env<'_>, action: &str, step: &Value, ctx: &mut Ctx) -> Result<Value> {
    let id = env.id;
    let pick = browser_pick(step);
    let max_text_chars = int(step, "max_text_chars").map(|chars| chars.clamp(0, 200_000) as usize);
    let wait_ms = int(step, "wait_ms").map(|ms| ms.clamp(0, 30_000) as u64);
    match action {
        "open_browser" => {
            let plan = browser::workspace_browser_open_plan(
                id,
                text(step, "browser_path").map(PathBuf::from),
                pick.user_data_dir,
                text(step, "url").map(str::to_string),
            )?;
            env.permissions.validate_launch_spec(&plan.spec)?;
            let opened = browser::workspace_open_browser(
                id,
                plan,
                flag(step, "wait_window").unwrap_or(true),
                None,
                pick.timeout_ms,
            )?;
            Ok(json!({
                "app_id": opened.app_id,
                "url": opened.url,
                "user_data_dir": opened.user_data_dir,
                "browser_target_ids": opened.targets.as_ref().map(|targets| targets.browser_target_ids.clone()),
            }))
        }
        "browser_navigate" => {
            let url = text(step, "url").ok_or_else(|| anyhow!("browser_navigate needs \"url\""))?;
            browser_detail(browser::workspace_browser_navigate(
                id,
                pick.app_id,
                pick.user_data_dir,
                pick.target_id,
                pick.title_contains,
                pick.url_contains,
                url.to_string(),
                wait_ms,
                flag(step, "snapshot").unwrap_or(false),
                max_text_chars,
                pick.timeout_ms,
            )?)
        }
        "browser_click" => browser_detail(browser::workspace_browser_click(
            id,
            pick.app_id,
            pick.user_data_dir,
            pick.target_id,
            pick.title_contains,
            pick.url_contains,
            text(step, "selector").map(str::to_string),
            text(step, "text").map(str::to_string),
            int(step, "viewport_x").map(|x| x as i32),
            int(step, "viewport_y").map(|y| y as i32),
            wait_ms,
            flag(step, "snapshot").unwrap_or(false),
            max_text_chars,
            pick.timeout_ms,
        )?),
        "browser_snapshot" => browser_detail(browser::workspace_browser_snapshot(
            id,
            pick.app_id,
            pick.user_data_dir,
            pick.target_id,
            pick.title_contains,
            pick.url_contains,
            max_text_chars,
            pick.timeout_ms,
        )?),
        "browser_type" => {
            let request = browser::BrowserTypeRequest {
                selector: text(step, "selector").map(str::to_string),
                viewport_x: int(step, "viewport_x").map(|x| x as i32),
                viewport_y: int(step, "viewport_y").map(|y| y as i32),
                text: text(step, "text").unwrap_or("").to_string(),
                clear: flag(step, "clear").unwrap_or(false),
                submit: flag(step, "submit").unwrap_or(false),
                wait_ms,
                snapshot: flag(step, "snapshot"),
                max_text_chars,
                form_submit_fallback: flag(step, "form_submit_fallback").unwrap_or(false),
            };
            browser_detail(browser::workspace_browser_type(
                id,
                pick.app_id,
                pick.user_data_dir,
                pick.target_id,
                pick.title_contains,
                pick.url_contains,
                request,
                pick.timeout_ms,
            )?)
        }
        "browser_screenshot" => {
            let shot = browser::workspace_browser_screenshot(
                id,
                pick.app_id,
                pick.user_data_dir,
                pick.target_id,
                pick.title_contains,
                pick.url_contains,
                flag(step, "full_page").unwrap_or(false),
                int(step, "max_width").map(|width| width.clamp(64, 20_000) as u32),
                pick.timeout_ms,
            )?;
            let bytes = std::fs::metadata(&shot.path)
                .map(|meta| meta.len())
                .unwrap_or(0);
            ctx.shots.push(WorkspaceScreenshot {
                path: shot.path.clone(),
                width: shot.width,
                height: shot.height,
                format: "png".to_string(),
                bytes,
                captured_at_unix: crate::recipes::now(),
                source: Default::default(),
                target: Default::default(),
                window_id: None,
            });
            browser_detail(shot)
        }
        other => bail!("unknown browser action {other:?}"),
    }
}

/// Execute one step. Returns a small JSON detail on success.
pub fn run(env: &Env<'_>, step: &Value, ctx: &mut Ctx) -> Result<Value> {
    if !step.is_object() {
        bail!("a step is an object with an \"action\"");
    }
    let action = text(step, "action")
        .ok_or_else(|| anyhow!("step needs an \"action\""))?
        .to_ascii_lowercase();
    let id = env.id;
    let out = match action.as_str() {
        "click" | "double_click" | "right_click" | "move" => {
            let x = need_int(step, "x", &action)?;
            let y = need_int(step, "y", &action)?;
            let target = Target::of(step);
            let button = match (action.as_str(), text(step, "button")) {
                ("right_click", _) | (_, Some("right")) => 3,
                (_, Some("middle")) => 2,
                _ => 1,
            };
            let count = if action == "double_click" || flag(step, "double") == Some(true) {
                2
            } else {
                int(step, "count").unwrap_or(1).clamp(1, 3) as u8
            };
            let response = match (action.as_str(), target.is_empty()) {
                ("move", true) => checked(workspace::move_pointer(id, x, y))?,
                ("move", false) => checked(workspace::move_pointer_window(
                    id,
                    target.window_id,
                    target.title_contains,
                    target.class_contains,
                    target.pid,
                    target.app_id,
                    x,
                    y,
                    None,
                ))?,
                (_, true) => checked(workspace::click(id, x, y, Some(button), Some(count)))?,
                (_, false) => checked(workspace::click_window(
                    id,
                    target.window_id,
                    target.title_contains,
                    target.class_contains,
                    target.pid,
                    target.app_id,
                    x,
                    y,
                    Some(button),
                    Some(count),
                    None,
                ))?,
            };
            let key = if action == "move" { "moved" } else { "clicked" };
            let mut detail = Map::new();
            detail.insert(key.into(), json!([x, y]));
            summary(ctx, &response, detail)
        }
        "drag" => {
            let from_x = int(step, "x")
                .or_else(|| int(step, "from_x"))
                .ok_or_else(|| anyhow!("drag needs x"))? as i32;
            let from_y = int(step, "y")
                .or_else(|| int(step, "from_y"))
                .ok_or_else(|| anyhow!("drag needs y"))? as i32;
            let to_x = need_int(step, "to_x", "drag")?;
            let to_y = need_int(step, "to_y", "drag")?;
            let target = Target::of(step);
            let response = if target.is_empty() {
                checked(workspace::drag(id, from_x, from_y, to_x, to_y, None))?
            } else {
                checked(workspace::drag_window(
                    id,
                    target.window_id,
                    target.title_contains,
                    target.class_contains,
                    target.pid,
                    target.app_id,
                    from_x,
                    from_y,
                    to_x,
                    to_y,
                    None,
                    None,
                ))?
            };
            let mut detail = Map::new();
            detail.insert("dragged".into(), json!([[from_x, from_y], [to_x, to_y]]));
            summary(ctx, &response, detail)
        }
        "scroll" => {
            let (direction, amount) = scroll_direction(step)?;
            let target = Target::of(step);
            let response = if target.is_empty() {
                let (x, y) = match (int(step, "x"), int(step, "y")) {
                    (Some(x), Some(y)) => (x as i32, y as i32),
                    _ => {
                        let status = ctx.status(id)?;
                        (status.width as i32 / 2, status.height as i32 / 2)
                    }
                };
                checked(workspace::scroll(id, x, y, direction, Some(amount)))?
            } else {
                let (x, y) = match (int(step, "x"), int(step, "y")) {
                    (Some(x), Some(y)) => (x as i32, y as i32),
                    _ => {
                        let window = resolve_window(env, step, ctx)?
                            .ok_or_else(|| anyhow!("scroll needs x and y"))?;
                        (
                            window.geometry.width as i32 / 2,
                            window.geometry.height as i32 / 2,
                        )
                    }
                };
                checked(workspace::scroll_window(
                    id,
                    target.window_id,
                    target.title_contains,
                    target.class_contains,
                    target.pid,
                    target.app_id,
                    x,
                    y,
                    direction,
                    Some(amount),
                    None,
                ))?
            };
            let mut detail = Map::new();
            detail.insert(
                "scrolled".into(),
                json!({"amount": amount, "direction": format!("{direction:?}").to_lowercase()}),
            );
            summary(ctx, &response, detail)
        }
        "key" => {
            let chord = key_chord(step)?;
            let target = Target::or_last(step, ctx);
            let repeat = int(step, "repeat").unwrap_or(1).clamp(1, 100);
            let mut response = None;
            for _ in 0..repeat {
                response = Some(send_key(env, &target, chord.clone())?);
            }
            let mut detail = Map::new();
            detail.insert("key".into(), json!(chord));
            if repeat > 1 {
                detail.insert("repeat".into(), json!(repeat));
            }
            summary(ctx, &response.expect("at least one key"), detail)
        }
        "keys" => {
            // A run of plain keys, such as an app's single-letter shortcuts.
            let sequence = text(step, "keys")
                .filter(|keys| !keys.is_empty())
                .ok_or_else(|| anyhow!("keys needs \"keys\""))?;
            let target = Target::or_last(step, ctx);
            let mut response = None;
            for character in sequence.chars() {
                let name = if character == ' ' {
                    "space".to_string()
                } else {
                    character.to_string()
                };
                response = Some(send_key(env, &target, name)?);
                std::thread::sleep(Duration::from_millis(30));
            }
            let mut detail = Map::new();
            detail.insert("key_count".into(), json!(sequence.chars().count()));
            summary(ctx, &response.expect("at least one key"), detail)
        }
        "type" | "type_text" => {
            let value = text(step, "text")
                .filter(|value| !value.is_empty())
                .ok_or_else(|| anyhow!("type needs \"text\""))?;
            let target = Target::or_last(step, ctx);
            let response = send_text(env, &target, value.to_string())?;
            let mut detail = Map::new();
            detail.insert("typed_chars".into(), json!(value.chars().count()));
            summary(ctx, &response, detail)
        }
        "paste" | "paste_text" => {
            let value = text(step, "text")
                .ok_or_else(|| anyhow!("paste needs \"text\""))?
                .to_string();
            let key = text(step, "paste_key").map(str::to_string);
            let target = Target::or_last(step, ctx);
            let chars = value.chars().count();
            let response = if target.is_empty() {
                checked(workspace::paste_text(id, value, key))?
            } else {
                checked(workspace::paste_window(
                    id,
                    target.window_id,
                    target.title_contains,
                    target.class_contains,
                    target.pid,
                    target.app_id,
                    value,
                    key,
                    None,
                ))?
            };
            let mut detail = Map::new();
            detail.insert("pasted_chars".into(), json!(chars));
            summary(ctx, &response, detail)
        }
        "set_text" => {
            let value = text(step, "text")
                .ok_or_else(|| anyhow!("set_text needs \"text\""))?
                .to_string();
            let tree = tree(env, step, ctx)?;
            match tree.set_focused_text(&value)? {
                SetValue::Done(detail) => detail,
                SetValue::NeedsTyping(target) => type_into(env, step, ctx, target, &value)?,
            }
        }
        "wait" => {
            let ms = int(step, "ms").unwrap_or(500).clamp(0, 60_000) as u64;
            std::thread::sleep(Duration::from_millis(ms));
            json!({"waited_ms": ms})
        }
        "wait_window" if Target::of(step).window_id.is_some() => {
            // The daemon's wait matches by filters only; wait for this id.
            let target = Target::of(step);
            let wanted = target.window_id.clone().expect("guarded by the match arm");
            let timeout = Duration::from_millis(
                int(step, "timeout_ms").unwrap_or(10_000).clamp(0, 120_000) as u64,
            );
            let started = Instant::now();
            loop {
                let response = checked(workspace::list_windows(
                    id,
                    false,
                    target.title_contains.clone(),
                    target.class_contains.clone(),
                    target.pid,
                    target.app_id.clone(),
                ))?;
                if let Some(window) = response
                    .windows
                    .unwrap_or_default()
                    .into_iter()
                    .find(|window| window.id == wanted)
                {
                    let brief = window_brief(&window);
                    ctx.last_window = Some(window);
                    break json!({"window": brief, "ms": started.elapsed().as_millis() as u64});
                }
                if started.elapsed() > timeout {
                    bail!(
                        "no visible window matches {} after {} ms",
                        describe_target(&target),
                        timeout.as_millis()
                    );
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        "wait_window" => {
            let target = Target::of(step);
            let timeout = int(step, "timeout_ms").unwrap_or(10_000).clamp(0, 120_000) as u64;
            let response = checked(workspace::wait_window(
                id,
                target.title_contains,
                target.class_contains,
                target.pid,
                target.app_id,
                Some(timeout),
            ))?;
            summary(ctx, &response, Map::new())
        }
        "wait_window_gone" => {
            let target = Target::of(step);
            if target.is_empty() {
                bail!("wait_window_gone needs title_contains, class_contains, app or pid");
            }
            let timeout = Duration::from_millis(
                int(step, "timeout_ms").unwrap_or(10_000).clamp(0, 120_000) as u64,
            );
            let started = Instant::now();
            loop {
                let response = checked(workspace::list_windows(
                    id,
                    false,
                    target.title_contains.clone(),
                    target.class_contains.clone(),
                    target.pid,
                    target.app_id.clone(),
                ))?;
                let windows = response.windows.unwrap_or_default();
                let left = windows
                    .iter()
                    .filter(|window| {
                        target
                            .window_id
                            .as_ref()
                            .is_none_or(|wanted| &window.id == wanted)
                    })
                    .count();
                if left == 0 {
                    break json!({"gone": true, "ms": started.elapsed().as_millis() as u64});
                }
                if started.elapsed() > timeout {
                    bail!("window still there after {} ms", timeout.as_millis());
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        "focus_window" => {
            let target = Target::or_last(step, ctx);
            let response = match checked_window_id(env, &target)? {
                Some(window_id) => checked(workspace::focus_window(id, window_id))?,
                None if target.is_empty() => bail!("focus_window needs a window"),
                None => checked(workspace::focus_matching_window(
                    id,
                    target.title_contains,
                    target.class_contains,
                    target.pid,
                    target.app_id,
                    None,
                ))?,
            };
            let mut detail = Map::new();
            detail.insert("focused".into(), json!(true));
            summary(ctx, &response, detail)
        }
        "move_window" | "resize_window" | "maximize_window" => {
            let target = Target::or_last(step, ctx);
            if target.is_empty() {
                bail!("{action} needs a window");
            }
            let (position, size) = if action == "maximize_window" {
                let status = ctx.status(id)?;
                (Some((0, 0)), Some((status.width, status.height)))
            } else {
                let position = match (int(step, "x"), int(step, "y")) {
                    (Some(x), Some(y)) => Some((x as i32, y as i32)),
                    _ => None,
                };
                let size = match (int(step, "width"), int(step, "height")) {
                    (Some(width), Some(height)) if width > 0 && height > 0 => {
                        Some((width as u32, height as u32))
                    }
                    _ => None,
                };
                (position, size)
            };
            if position.is_none() && size.is_none() {
                bail!("{action} needs x and y, or width and height");
            }
            let mut last = None;
            if let Some((x, y)) = position {
                last = Some(checked(workspace::move_window(
                    id,
                    target.window_id.clone(),
                    target.title_contains.clone(),
                    target.class_contains.clone(),
                    target.pid,
                    target.app_id.clone(),
                    x,
                    y,
                    None,
                ))?);
            }
            if let Some((width, height)) = size {
                last = Some(checked(workspace::resize_window(
                    id,
                    target.window_id,
                    target.title_contains,
                    target.class_contains,
                    target.pid,
                    target.app_id,
                    width,
                    height,
                    None,
                ))?);
            }
            let mut detail = Map::new();
            if let Some((x, y)) = position {
                detail.insert("moved".into(), json!([x, y]));
            }
            if let Some((width, height)) = size {
                detail.insert("resized".into(), json!([width, height]));
            }
            summary(ctx, &last.expect("moved or resized"), detail)
        }
        "close_window" => {
            let target = Target::or_last(step, ctx);
            let response = match checked_window_id(env, &target)? {
                Some(window_id) => checked(workspace::close_window(id, window_id, false))?,
                None if target.is_empty() => bail!("close_window needs a window"),
                None => checked(workspace::close_matching_window(
                    id,
                    target.title_contains,
                    target.class_contains,
                    target.pid,
                    target.app_id,
                    None,
                    false,
                ))?,
            };
            ctx.last_window = None;
            json!({"close_requested": true, "message": response.message})
        }
        "launch" => {
            let spec = launch_spec(step)?;
            env.permissions.validate_launch_spec(&spec)?;
            let wait = flag(step, "wait_window").unwrap_or(false);
            let timeout = int(step, "timeout_ms").map(|ms| ms.clamp(0, 120_000) as u64);
            let response = checked(workspace::launch_app_with_options(
                id, spec, wait, timeout, false,
            ))?;
            let app = response.apps.as_ref().and_then(|apps| apps.first());
            let mut detail = Map::new();
            if let Some(app) = app {
                detail.insert(
                    "app".into(),
                    json!({"id": app.id, "name": app.name, "pid": app.pid}),
                );
            }
            if wait {
                summary(ctx, &response, detail)
            } else {
                Value::Object(detail)
            }
        }
        "ui_find" => {
            let tree = tree(env, step, ctx)?;
            let max_nodes = int(step, "max_nodes")
                .map(|nodes| nodes.clamp(1, 20_000) as usize)
                .unwrap_or(atspi::DEFAULT_FIND_NODES);
            tree.find(
                &Selector::from_step(step),
                depth(step, atspi::DEFAULT_FIND_DEPTH),
                max_nodes,
            )?
        }
        "ui_invoke" | "ui_press" => tree(env, step, ctx)?.invoke(
            &Selector::from_step(step),
            depth(step, atspi::DEFAULT_FIND_DEPTH),
            text(step, "action_name"),
        )?,
        "ui_read" => tree(env, step, ctx)?.read(
            &Selector::from_step(step),
            depth(step, atspi::DEFAULT_FIND_DEPTH),
        )?,
        "ui_focus" => tree(env, step, ctx)?.focus(
            &Selector::from_step(step),
            depth(step, atspi::DEFAULT_FIND_DEPTH),
        )?,
        "ui_set_value" => {
            let value = match step.get("value") {
                Some(Value::String(value)) => value.clone(),
                Some(Value::Number(number)) => number.to_string(),
                Some(Value::Bool(value)) => value.to_string(),
                _ => bail!("ui_set_value needs \"value\""),
            };
            let tree = tree(env, step, ctx)?;
            match tree.set_value(
                &Selector::from_step(step),
                depth(step, atspi::DEFAULT_FIND_DEPTH),
                &value,
            )? {
                SetValue::Done(detail) => detail,
                SetValue::NeedsTyping(target) => type_into(env, step, ctx, target, &value)?,
            }
        }
        "ui_wait" => {
            let timeout = Duration::from_millis(
                int(step, "timeout_ms").unwrap_or(10_000).clamp(0, 120_000) as u64,
            );
            let started = Instant::now();
            let selector = Selector::from_step(step);
            if selector.is_empty() {
                bail!("ui_wait needs name, name_contains, role or automation_id");
            }
            loop {
                if let Ok(tree) = tree(env, step, ctx) {
                    if let Ok(found) = tree.find(
                        &selector,
                        depth(step, atspi::DEFAULT_FIND_DEPTH),
                        atspi::DEFAULT_FIND_NODES,
                    ) {
                        if found["matches"]
                            .as_array()
                            .is_some_and(|matches| matches.len() > selector.index)
                        {
                            break json!({"appeared": true, "ms": started.elapsed().as_millis() as u64});
                        }
                    }
                }
                if started.elapsed() > timeout {
                    bail!("element did not appear within {} ms", timeout.as_millis());
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        "screenshot" => {
            let target = Target::of(step);
            let response = if target.is_empty() {
                checked(workspace::screenshot(id, None))?
            } else {
                checked(workspace::screenshot_window(
                    id,
                    target.window_id,
                    target.title_contains,
                    target.class_contains,
                    target.pid,
                    target.app_id,
                    None,
                    None,
                ))?
            };
            let shot = response
                .screenshot
                .ok_or_else(|| anyhow!("the workspace returned no screenshot"))?;
            let detail = json!({"path": shot.path, "width": shot.width, "height": shot.height});
            ctx.shots.push(shot);
            detail
        }
        "open_browser" | "browser_navigate" | "browser_click" | "browser_snapshot"
        | "browser_type" | "browser_screenshot" => run_browser_step(env, &action, step, ctx)?,
        other => bail!(
            "unknown action {other:?}; actions: {}",
            STEP_ACTIONS.join(", ")
        ),
    };
    Ok(out)
}

/// The accessibility tree of the step's window, for workspace_ui_tree.
pub fn ui_tree(
    env: &Env<'_>,
    step: &Value,
    max_depth: usize,
    max_nodes: usize,
    interactive_only: bool,
) -> Result<Value> {
    let mut ctx = Ctx::default();
    tree(env, step, &mut ctx)?.tree(max_depth, max_nodes, interactive_only)
}

/// Title text that lasts: the parts of a window title split at " - ", " | "
/// and similar, with unsaved markers (*, •, ●), trailing counters ("(2)",
/// " 3"), state words such as "(Draft)" and parenthesized paths trimmed
/// from their ends. Path parts are dropped. Each part stays a substring of
/// the title, so title_contains still matches it. Longest first.
pub(crate) fn stable_title_parts(title: &str) -> Vec<String> {
    const SEPARATORS: &[&str] = &[" - ", " — ", " – ", " | ", " · ", " : "];
    const MARKERS: &[char] = &['*', '•', '●', '◦', '○', '✱', '+'];
    const STATE_WORDS: &[&str] = &[
        "draft",
        "modified",
        "unsaved",
        "read-only",
        "read only",
        "not responding",
        "edited",
    ];
    let mut parts = vec![title.to_string()];
    for separator in SEPARATORS {
        parts = parts
            .iter()
            .flat_map(|part| {
                part.split(separator)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    let looks_like_path = |text: &str| {
        let text = text.trim();
        text.starts_with('/')
            || text.starts_with('~')
            || text.contains(":\\")
            || text.matches('/').count() >= 2
    };
    let volatile_group = |inner: &str| {
        let inner = inner.trim();
        inner.is_empty()
            || inner.chars().all(|character| character.is_ascii_digit())
            || inner.contains('/')
            || inner.contains('\\')
            || inner.starts_with('~')
            || STATE_WORDS.contains(&inner.to_lowercase().as_str())
    };
    let mut out: Vec<String> = Vec::new();
    for part in parts {
        let mut text = part.trim().to_string();
        loop {
            let before = text.clone();
            text = text
                .trim_matches(|character: char| {
                    character.is_whitespace() || MARKERS.contains(&character)
                })
                .to_string();
            for (open, close) in [('(', ')'), ('[', ']')] {
                if text.ends_with(close) {
                    if let Some(start) = text.rfind(open) {
                        if volatile_group(&text[start + 1..text.len() - 1]) {
                            text.truncate(start);
                        }
                    }
                }
            }
            // A trailing counter: "Untitled Document 2".
            if let Some((head, tail)) = text.rsplit_once(' ') {
                if !tail.is_empty() && tail.chars().all(|character| character.is_ascii_digit()) {
                    text = head.to_string();
                }
            }
            if text == before {
                break;
            }
        }
        if text.chars().count() >= 3
            && text.chars().any(char::is_alphabetic)
            && !looks_like_path(&text)
            && title.contains(&text)
            && !out.contains(&text)
        {
            out.push(text);
        }
    }
    out.sort_by_key(|part| std::cmp::Reverse(part.chars().count()));
    out
}

fn contains_folded(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// The lasting target for a window named by session ids: its class, plus
/// the stable part of its title when class and that part pick out this one
/// window among the workspace's windows. Class only when no stable part
/// does; title only when the window has no class.
fn lasting_target_fields(
    window: &WorkspaceWindow,
    all: &[WorkspaceWindow],
) -> Vec<(&'static str, String)> {
    let class = window
        .wm_class
        .clone()
        .or_else(|| window.wm_instance.clone())
        .filter(|class| !class.is_empty());
    let same_class = |other: &WorkspaceWindow| match &class {
        Some(class) => [&other.wm_class, &other.wm_instance].iter().any(|value| {
            value
                .as_deref()
                .is_some_and(|value| contains_folded(value, class))
        }),
        None => true,
    };
    let unique_title = stable_title_parts(&window.title).into_iter().find(|part| {
        let matching: Vec<&WorkspaceWindow> = all
            .iter()
            .filter(|other| same_class(other) && contains_folded(&other.title, part))
            .collect();
        matching.len() == 1 && matching[0].id == window.id
    });
    match (class, unique_title) {
        (Some(class), Some(title)) => vec![("class_contains", class), ("title_contains", title)],
        (Some(class), None) => vec![("class_contains", class)],
        (None, Some(title)) => vec![("title_contains", title)],
        (None, None) if !window.title.is_empty() => vec![("title_contains", window.title.clone())],
        (None, None) => Vec::new(),
    }
}

/// A step that named its window only by session ids (window_id, pid,
/// generated app id) is logged with a lasting target too (class, and a
/// stable title part when that tells the window apart), so a recipe saved
/// from the log still targets that window, and its coordinates stay
/// window-relative, in a new workspace.
fn add_lasting_target(step: &mut Value, fields: &[(&'static str, String)]) {
    for (key, value) in fields {
        match step.get_mut("window").and_then(Value::as_object_mut) {
            Some(object) => {
                object.insert((*key).to_string(), json!(value));
            }
            None => step[*key] = json!(value),
        }
    }
}

/// The window a step names only by session ids, found by those ids in this
/// workspace, hidden windows included, with its lasting target worked out
/// while the window still exists. Not the previous step's window.
fn session_named_window(
    env: &Env<'_>,
    step: &Value,
    ctx: &mut Ctx,
) -> Option<Vec<(&'static str, String)>> {
    if !crate::recipes::session_only_target(step) {
        return None;
    }
    let target = Target::of(step);
    let matches = |window: &WorkspaceWindow| {
        target.window_id.as_ref().is_none_or(|id| &window.id == id)
            && target.pid.is_none_or(|pid| window.pid == Some(pid))
            && target
                .app_id
                .as_ref()
                .is_none_or(|app| window.app_id.as_ref() == Some(app))
    };
    let all = checked(workspace::list_windows(
        env.id, true, None, None, None, None,
    ))
    .ok()
    .and_then(|response| response.windows)
    .unwrap_or_default();
    let live = checked(workspace::list_windows(
        env.id,
        true,
        None,
        None,
        target.pid,
        target.app_id.clone(),
    ))
    .ok()
    .and_then(|response| {
        response
            .windows
            .unwrap_or_default()
            .into_iter()
            .find(|window| target.window_id.as_ref().is_none_or(|id| &window.id == id))
    });
    if let Some(window) = live {
        let fields = lasting_target_fields(&window, &all);
        ctx.named_windows.retain(|(seen, _)| seen.id != window.id);
        ctx.named_windows.push((window, fields.clone()));
        return Some(fields);
    }
    ctx.named_windows
        .iter()
        .rev()
        .find(|(window, _)| matches(window))
        .map(|(_, fields)| fields.clone())
}

/// Run a step and log it to the workspace event log as a "step" event, so a
/// run that worked can be saved as a recipe. Screenshots are not logged.
pub fn run_logged(env: &Env<'_>, index: usize, step: &Value, ctx: &mut Ctx) -> Result<Value> {
    let started = Instant::now();
    // Resolve a session-only target before the step runs: close_window and
    // wait_window_gone remove the very window they name.
    let named_before = session_named_window(env, step, ctx);
    let result = run(env, step, ctx);
    let action = text(step, "action").unwrap_or("").to_ascii_lowercase();
    if action != "screenshot" && step.is_object() && text(step, "action").is_some() {
        let mut logged = step.clone();
        if result.is_ok() {
            // A window that appears during the step (wait_window) is found after it.
            let named = named_before.or_else(|| session_named_window(env, step, ctx));
            add_lasting_target(&mut logged, &named.unwrap_or_default());
        }
        let mut detail = json!({
            "ok": result.is_ok(),
            "ms": started.elapsed().as_millis() as u64,
            "index": index,
            "step": logged,
        });
        if env.recordable {
            detail["recordable"] = json!(true);
        }
        if let Err(error) = &result {
            detail["error"] = json!(format!("{error:#}"));
        }
        let _ = workspace::record_workspace_event(env.id, "step", detail);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_title_parts_drop_volatile_bits() {
        assert_eq!(
            stable_title_parts("*report.txt (~/docs) - Writer"),
            vec!["report.txt", "Writer"]
        );
        assert_eq!(
            stable_title_parts("New Document (Draft) - Text Editor"),
            vec!["New Document", "Text Editor"]
        );
        assert_eq!(stable_title_parts("● budget.ods [2]"), vec!["budget.ods"]);
        assert_eq!(
            stable_title_parts("Untitled Document 3"),
            vec!["Untitled Document"]
        );
        assert!(stable_title_parts("/home/me/projects/x").is_empty());
        assert!(stable_title_parts("42").is_empty());
        for title in ["*report.txt (~/docs) - Writer", "● budget.ods [2]"] {
            for part in stable_title_parts(title) {
                assert!(title.contains(&part), "{part:?} is not in {title:?}");
            }
        }
    }

    fn window(id: &str, title: &str, class: Option<&str>) -> WorkspaceWindow {
        WorkspaceWindow {
            id: id.to_string(),
            title: title.to_string(),
            wm_class: class.map(str::to_string),
            wm_instance: None,
            pid: None,
            app_id: None,
            visible: true,
            geometry: workspace::WindowGeometry {
                x: 0,
                y: 0,
                width: 10,
                height: 10,
                screen: None,
            },
        }
    }

    #[test]
    fn lasting_targets_tell_same_class_windows_apart() {
        let a = window("1", "*report.txt (~/docs) - Writer", Some("Writer"));
        let b = window("2", "budget.txt (~/docs) - Writer", Some("Writer"));
        let other = window("3", "budget.txt - Viewer", Some("Viewer"));
        let all = vec![a.clone(), b.clone(), other];
        assert_eq!(
            lasting_target_fields(&b, &all),
            vec![
                ("class_contains", "Writer".to_string()),
                ("title_contains", "budget.txt".to_string())
            ]
        );
        assert_eq!(
            lasting_target_fields(&a, &all)[1],
            ("title_contains", "report.txt".to_string())
        );
        // Same stable title in both windows: the class alone.
        let c = window("4", "report.txt (~/old) - Writer", Some("Writer"));
        let all = vec![a.clone(), c];
        assert_eq!(
            lasting_target_fields(&a, &all),
            vec![("class_contains", "Writer".to_string())]
        );
    }

    #[test]
    fn key_chords_use_xdotool_names() {
        assert_eq!(
            key_chord(&json!({"key": "s", "modifiers": "ctrl"})).unwrap(),
            "ctrl+s"
        );
        assert_eq!(key_chord(&json!({"key": "enter"})).unwrap(), "Return");
        assert_eq!(
            key_chord(&json!({"key": "T", "modifiers": ["Control", "shift"]})).unwrap(),
            "ctrl+shift+T"
        );
        assert_eq!(key_chord(&json!({"key": "ctrl+l"})).unwrap(), "ctrl+l");
        assert_eq!(
            key_chord(&json!({"key": "f5", "modifiers": "cmd"})).unwrap(),
            "super+F5"
        );
        assert_eq!(key_chord(&json!({"key": "pagedown"})).unwrap(), "Next");
        assert!(key_chord(&json!({"key": "a", "modifiers": "hyper"})).is_err());
        assert!(key_chord(&json!({})).is_err());
    }

    #[test]
    fn targets_read_window_objects_and_step_keys() {
        let target = Target::of(&json!({"window": {"title_contains": "Editor"}, "app": "notes"}));
        assert_eq!(target.title_contains.as_deref(), Some("Editor"));
        assert_eq!(target.app_id.as_deref(), Some("notes"));
        let target = Target::of(&json!({"window_id": 4194307}));
        assert_eq!(target.window_id.as_deref(), Some("4194307"));
        assert!(Target::of(&json!({"title_contains": ""})).is_empty());
    }

    #[test]
    fn scroll_reads_direction_or_wheel_clicks() {
        let (direction, amount) = scroll_direction(&json!({"clicks": -5})).unwrap();
        assert!(matches!(direction, ScrollDirection::Down));
        assert_eq!(amount, 5);
        let (direction, amount) =
            scroll_direction(&json!({"direction": "up", "amount": 2})).unwrap();
        assert!(matches!(direction, ScrollDirection::Up));
        assert_eq!(amount, 2);
    }

    #[test]
    fn launch_steps_accept_program_and_args() {
        let spec = launch_spec(
            &json!({"command": "gnome-text-editor", "args": ["--new-window"], "name": "editor"}),
        )
        .unwrap();
        assert_eq!(spec.command, vec!["gnome-text-editor", "--new-window"]);
        assert_eq!(spec.name.as_deref(), Some("editor"));
        let spec = launch_spec(&json!({"command": ["xterm", "-e", "true"]})).unwrap();
        assert_eq!(spec.command.len(), 3);
        assert!(launch_spec(&json!({"command": ""})).is_err());
    }
}
