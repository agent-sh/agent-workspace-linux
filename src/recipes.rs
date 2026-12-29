//! Batches and the recipe book.
//!
//! A batch is a list of steps run in one call, with one screenshot at the end.
//! A recipe is a batch that worked, saved with parameters, so the next time the
//! same job is one call. The book uses the same JSON file format as the
//! Windows and macOS workspaces.
use crate::actions::{self, Ctx, Env};
use crate::atspi::Snapshot;
use crate::workspace::{self, WorkspaceScreenshot};
use anyhow::{anyhow, bail, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const MAX_BATCH_STEPS: usize = 200;
pub const RECIPES_ENV: &str = "AGENT_WORKSPACE_RECIPES";

pub struct BatchOut {
    pub report: Value,
    pub shots: Vec<WorkspaceScreenshot>,
    pub ok: bool,
}

/// Run steps in order. `allowed` is checked before every step so a pause or
/// read-only switch from the viewer stops the batch between steps.
pub fn batch(
    env: &Env<'_>,
    steps: &[Value],
    stop_on_error: bool,
    screenshot_at_end: bool,
    ui_changes: bool,
    allowed: impl Fn() -> Result<()>,
) -> Result<BatchOut> {
    if steps.is_empty() {
        bail!("steps is empty");
    }
    if steps.len() > MAX_BATCH_STEPS {
        bail!("at most {MAX_BATCH_STEPS} steps per batch");
    }
    let status = workspace::status_workspace(env.id)
        .with_context(|| format!("workspace {} is not running", env.id))?;
    let events_since = status.last_event_sequence;
    let ui_before = ui_changes.then(|| Snapshot::take(&status));
    let mut ctx = Ctx::default();
    let mut results = Vec::new();
    let mut all_ok = true;
    let started = Instant::now();
    for (index, step) in steps.iter().enumerate() {
        if let Err(error) = allowed() {
            all_ok = false;
            results.push(json!({"index": index, "ok": false, "error": format!("stopped before this step: {error:#}")}));
            break;
        }
        let step_started = Instant::now();
        let result = actions::run_logged(env, index, step, &mut ctx);
        let ms = step_started.elapsed().as_millis() as u64;
        match result {
            Ok(detail) => {
                results.push(json!({"index": index, "ok": true, "ms": ms, "detail": detail}))
            }
            Err(error) => {
                all_ok = false;
                results.push(json!({"index": index, "ok": false, "ms": ms, "error": format!("{error:#}"), "step": step}));
                if stop_on_error {
                    break;
                }
            }
        }
    }
    let steps_run = results.len();
    let mut report = json!({
        "ok": all_ok,
        "steps_total": steps.len(),
        "steps_run": steps_run,
        "ms": started.elapsed().as_millis() as u64,
        "results": results,
        "events_since": events_since,
        "text_recorded": env.recordable,
    });
    // Let the last input settle before the result is read. GTK runs an
    // activated button's click 250 ms later.
    if ui_changes {
        std::thread::sleep(Duration::from_millis(300));
    } else if screenshot_at_end {
        std::thread::sleep(Duration::from_millis(200));
    }
    if let Some(before) = ui_before {
        match before.and_then(|before| Ok(Snapshot::take(&status)?.changes_since(&before))) {
            Ok(changes) => report["ui_changes"] = changes,
            Err(error) => report["ui_changes_error"] = json!(format!("{error:#}")),
        }
    }
    if screenshot_at_end {
        match workspace::screenshot(env.id, None) {
            Ok(response) if response.ok => {
                if let Some(shot) = response.screenshot {
                    report["screenshot"] =
                        json!({"path": shot.path, "width": shot.width, "height": shot.height});
                    ctx.shots.push(shot);
                }
            }
            Ok(response) => report["screenshot_error"] = json!(response.message),
            Err(error) => report["screenshot_error"] = json!(format!("{error:#}")),
        }
    }
    if all_ok {
        report["save_hint"] = json!(format!(
            "If the user may ask for this again, save it: recipe_save with from_events_since={events_since} and {{{{params}}}} for the values that change.{}",
            if env.recordable {
                ""
            } else {
                " Text this batch typed was not logged; from_events_since turns it into required params."
            }
        ));
    }
    Ok(BatchOut {
        ok: all_ok,
        report,
        shots: ctx.shots,
    })
}

// ---------------------------------------------------------------- recipe book

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Recipe {
    pub name: String,
    /// When to use it, in the words a user would say (any language).
    #[serde(default)]
    pub use_when: String,
    /// What must be true before running (app open, view, no dialog).
    #[serde(default)]
    pub before: String,
    /// What to look for afterwards to know it worked.
    #[serde(default)]
    pub check: String,
    /// Parameter names with default values; steps use {{name}}. null means
    /// the value must be given to recipe_run.
    #[serde(default)]
    pub params: Map<String, Value>,
    pub steps: Vec<Value>,
    /// Window size the coordinates were recorded at, when steps use coordinates.
    #[serde(default)]
    pub window_size: Option<[i32; 2]>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub runs: u32,
    #[serde(default)]
    pub fails: u32,
    #[serde(default)]
    pub fails_in_a_row: u32,
    #[serde(default)]
    pub last_ok: Option<u64>,
    #[serde(default)]
    pub created: u64,
    #[serde(default)]
    pub updated: u64,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// The recipe folder: an explicit dir, else AGENT_WORKSPACE_RECIPES, else
/// $XDG_DATA_HOME/agent-workspace-linux/recipes (~/.local/share by default).
pub fn book_dir(explicit: Option<&str>) -> PathBuf {
    if let Some(dir) = explicit.filter(|dir| !dir.trim().is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os(RECIPES_ENV).filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir);
    }
    std::env::var_os("XDG_DATA_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("agent-workspace-linux")
        .join("recipes")
}

fn slug(name: &str) -> Result<String> {
    let slug: String = name
        .trim()
        .to_lowercase()
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() || slug.chars().count() > 80 {
        bail!("recipe name must have 1-80 letters, digits, '-' or '_'");
    }
    Ok(slug)
}

fn path_of(dir: &Path, name: &str) -> Result<PathBuf> {
    Ok(dir.join(format!("{}.json", slug(name)?)))
}

pub fn list(dir: &Path) -> Vec<Value> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                if let Some(recipe) = fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| serde_json::from_str::<Recipe>(&text).ok())
                {
                    out.push(json!({
                        "name": recipe.name,
                        "use_when": recipe.use_when,
                        "params": recipe.params,
                        "steps": recipe.steps.len(),
                        "runs": recipe.runs,
                        "fails": recipe.fails,
                        "broken": recipe.fails_in_a_row >= 2,
                        "last_ok": recipe.last_ok,
                    }));
                }
            }
        }
    }
    out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    out
}

pub fn get(dir: &Path, name: &str) -> Result<Recipe> {
    let path = path_of(dir, name)?;
    let text = fs::read_to_string(&path)
        .with_context(|| format!("no recipe {name:?} in {}", dir.display()))?;
    serde_json::from_str(&text)
        .with_context(|| format!("recipe file {} is not valid", path.display()))
}

pub fn put(dir: &Path, recipe: &Recipe) -> Result<PathBuf> {
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let path = path_of(dir, &recipe.name)?;
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, serde_json::to_vec_pretty(recipe)?)
        .with_context(|| format!("write {}", temp.display()))?;
    fs::rename(&temp, &path).with_context(|| format!("move recipe into {}", path.display()))?;
    Ok(path)
}

pub fn delete(dir: &Path, name: &str) -> Result<bool> {
    let path = path_of(dir, name)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("delete {}", path.display())),
    }
}

/// Is this a placeholder name: a letter or _, then letters, digits, _ or -.
fn placeholder_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        })
}

/// The {{name}} placeholders in a string: (byte range, name).
fn placeholders(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(open) = text[from..].find("{{").map(|offset| from + offset) {
        let Some(close) = text[open + 2..].find("}}").map(|offset| open + 2 + offset) else {
            break;
        };
        let name = text[open + 2..close].trim();
        if placeholder_name(name) {
            found.push((open..close + 2, name.to_string()));
            from = close + 2;
        } else {
            from = open + 2;
        }
    }
    found
}

/// Replace {{name}} with params in one pass: substituted values are not
/// scanned again. A string that is exactly one placeholder takes the
/// parameter's own type (a number stays a number).
pub fn fill(value: &Value, params: &Map<String, Value>) -> Value {
    match value {
        Value::String(text) => {
            let found = placeholders(text);
            if let [(range, name)] = found.as_slice() {
                if range.start == 0 && range.end == text.len() {
                    if let Some(param) = params.get(name) {
                        return param.clone();
                    }
                }
            }
            let mut out = String::with_capacity(text.len());
            let mut last = 0;
            for (range, name) in found {
                out.push_str(&text[last..range.start]);
                match params.get(&name) {
                    Some(Value::String(param)) => out.push_str(param),
                    Some(param) => out.push_str(&param.to_string()),
                    None => out.push_str(&text[range.clone()]),
                }
                last = range.end;
            }
            out.push_str(&text[last..]);
            Value::String(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(|item| fill(item, params)).collect()),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, item)| (key.clone(), fill(item, params)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn unfilled(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.extend(placeholders(text).into_iter().map(|(_, name)| name)),
        Value::Array(items) => items.iter().for_each(|item| unfilled(item, out)),
        Value::Object(object) => object.values().for_each(|item| unfilled(item, out)),
        _ => {}
    }
}

fn session_app_id(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        let id = text.strip_prefix("app-").unwrap_or(text);
        !id.is_empty() && id.chars().all(|character| character.is_ascii_digit())
    })
}

const POINTER_ACTIONS: &[&str] = &[
    "click",
    "double_click",
    "right_click",
    "move",
    "drag",
    "scroll",
];

fn stable_name(value: Option<&Value>) -> bool {
    value.is_some_and(|value| {
        value.as_str().is_some_and(|text| !text.is_empty()) && !session_app_id(value)
    })
}

/// Does the step name a window, but only by ids that belong to one session
/// (window_id, pid, generated app id)? Such a target is gone after saving.
pub fn session_only_target(step: &Value) -> bool {
    let window = step.get("window").filter(|window| window.is_object());
    let get = |key: &str| {
        window
            .and_then(|window| window.get(key))
            .or_else(|| step.get(key))
    };
    let named = |key: &str| get(key).is_some_and(|value| !value.is_null());
    let stable = ["title_contains", "class_contains", "app_id", "app"]
        .iter()
        .any(|key| stable_name(get(key)));
    let any = [
        "window_id",
        "pid",
        "title_contains",
        "class_contains",
        "app_id",
        "app",
    ]
    .iter()
    .any(|key| named(key));
    any && !stable
}

/// A step that names its window only by window_id, pid or a generated app id
/// would lose its target when saved: a pointer step would then use workspace
/// coordinates, and any other step would act on the previous step's window.
/// Such a step must name its window in a lasting way.
fn check_lasting_targets(steps: &[Value]) -> Result<()> {
    for (index, step) in steps.iter().enumerate() {
        if !session_only_target(step) {
            continue;
        }
        // The executor matches actions case-insensitively; so does this check.
        let action = step
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if POINTER_ACTIONS.contains(&action.as_str()) {
            bail!(
                "step {index} ({action}) uses coordinates relative to a window named only by window_id, pid or app id, which a new workspace will not have; add title_contains, class_contains or app (the launch name) to that step so the recipe clicks the same place"
            );
        }
        bail!(
            "step {index} ({action}) names its window only by window_id, pid or app id, which a new workspace will not have, so the recipe would act on another window; add title_contains, class_contains or app (the launch name) to that step"
        );
    }
    Ok(())
}

/// Window ids, pids and generated app ids belong to one session; a recipe
/// finds windows by title, class or launch name instead.
pub fn portable(step: &Value) -> (Value, bool) {
    let Value::Object(object) = step else {
        return (step.clone(), false);
    };
    let mut object = object.clone();
    let mut stripped = false;
    let mut strip = |map: &mut Map<String, Value>| {
        // A browser page's target_id lives as long as the page.
        for key in ["window_id", "pid", "target_id"] {
            stripped |= map.remove(key).is_some();
        }
        for key in ["app_id", "app"] {
            if map.get(key).is_some_and(session_app_id) {
                map.remove(key);
                stripped = true;
            }
        }
    };
    strip(&mut object);
    if let Some(Value::Object(window)) = object.get_mut("window") {
        strip(window);
    }
    if object
        .get("window")
        .is_some_and(|window| window.as_object().is_some_and(Map::is_empty))
    {
        object.remove("window");
    }
    (Value::Object(object), stripped)
}

pub struct StepsFromEvents {
    pub steps: Vec<Value>,
    /// Params made for text the event log did not keep.
    pub text_params: Vec<String>,
}

/// Steps that succeeded in a workspace after an event sequence number. Text
/// the log omitted becomes a required parameter, {{text_1}}, {{text_2}}, ...
pub fn steps_from_events(id: &str, since: u64) -> Result<StepsFromEvents> {
    let response = workspace::read_events(id, None, Some(since))?;
    if !response.ok {
        bail!("{}", response.message);
    }
    let mut steps = Vec::new();
    let mut text_params = Vec::new();
    for event in response.events.unwrap_or_default() {
        if event.kind != "step" || event.detail.get("ok") != Some(&Value::Bool(true)) {
            continue;
        }
        let Some(mut step) = event.detail.get("step").cloned() else {
            continue;
        };
        if let Some(Value::Array(omitted)) = event.detail.get("omitted_fields") {
            for field in omitted.iter().filter_map(Value::as_str) {
                let name = format!("text_{}", text_params.len() + 1);
                step[field] = Value::String(format!("{{{{{name}}}}}"));
                text_params.push(name);
            }
        }
        steps.push(step);
    }
    Ok(StepsFromEvents { steps, text_params })
}

pub struct RunOut {
    pub batch: BatchOut,
}

pub fn run(
    env: &Env<'_>,
    dir: &Path,
    name: &str,
    args: Map<String, Value>,
    allowed: impl Fn() -> Result<()>,
) -> Result<RunOut> {
    let mut recipe = get(dir, name)?;
    let mut params = recipe.params.clone();
    for (key, value) in args {
        params.insert(key, value);
    }
    let missing: Vec<&String> = params
        .iter()
        .filter(|(_, value)| value.is_null())
        .map(|(key, _)| key)
        .collect();
    if !missing.is_empty() {
        bail!("recipe {name:?} needs values for {missing:?}");
    }
    let steps: Vec<Value> = recipe
        .steps
        .iter()
        .map(|step| fill(step, &params))
        .collect();
    let mut left = Vec::new();
    for step in &recipe.steps {
        let mut names = Vec::new();
        unfilled(step, &mut names);
        left.extend(names.into_iter().filter(|name| !params.contains_key(name)));
    }
    left.sort();
    left.dedup();
    if !left.is_empty() {
        bail!("recipe {name:?} has placeholders with no value: {left:?}; pass them in params");
    }
    let mut out = batch(env, &steps, true, true, false, allowed)?;
    let now = now();
    if out.ok {
        recipe.runs += 1;
        recipe.fails_in_a_row = 0;
        recipe.last_ok = Some(now);
    } else {
        recipe.fails += 1;
        recipe.fails_in_a_row += 1;
    }
    recipe.updated = now;
    put(dir, &recipe)?;
    if let Value::Object(report) = &mut out.report {
        report.insert(
            "recipe".into(),
            json!({
                "name": recipe.name,
                "check": recipe.check,
                "runs": recipe.runs,
                "fails": recipe.fails,
                "fails_in_a_row": recipe.fails_in_a_row,
                "last_ok": recipe.last_ok,
                "broken": recipe.fails_in_a_row >= 2,
            }),
        );
        report.remove("save_hint");
        if !out.ok {
            let events_since = report.get("events_since").cloned().unwrap_or(json!(0));
            report.insert(
                "next".into(),
                json!(format!(
                    "The recipe failed at the step shown. Look at the screenshot, finish the job step by step with workspace_batch, then repair this recipe: recipe_save name={:?} replace=true with the steps that worked (from_events_since={} takes every successful step logged since this run started).",
                    recipe.name, events_since
                )),
            );
        }
    }
    Ok(RunOut { batch: out })
}

pub struct SaveOut {
    pub path: PathBuf,
    pub recipe: Recipe,
    pub replaced: bool,
    pub stripped_session_ids: bool,
    pub text_params: Vec<String>,
}

pub fn save(
    id: Option<&str>,
    dir: &Path,
    mut recipe: Recipe,
    from_events_since: Option<u64>,
    replace: bool,
) -> Result<SaveOut> {
    slug(&recipe.name)?;
    if recipe.steps.iter().any(|step| {
        step.get("action")
            .and_then(Value::as_str)
            .is_none_or(|action| action.trim().is_empty())
    }) {
        bail!("every step must be an object with an \"action\"");
    }
    let mut text_params = Vec::new();
    if recipe.steps.is_empty() {
        let since = from_events_since
            .ok_or_else(|| anyhow!("give steps, or from_events_since with the workspace id"))?;
        let id = id.ok_or_else(|| anyhow!("from_events_since needs the workspace id"))?;
        let found = steps_from_events(id, since)?;
        if found.steps.is_empty() {
            bail!("no successful steps in workspace {id} after event {since}");
        }
        recipe.steps = found.steps;
        for name in &found.text_params {
            recipe.params.entry(name.clone()).or_insert(Value::Null);
        }
        text_params = found.text_params;
    }
    check_lasting_targets(&recipe.steps)?;
    let mut stripped_session_ids = false;
    recipe.steps = recipe
        .steps
        .iter()
        .map(|step| {
            let (step, stripped) = portable(step);
            stripped_session_ids |= stripped;
            step
        })
        .collect();
    let existing = get(dir, &recipe.name).ok();
    if existing.is_some() && !replace {
        bail!(
            "recipe {:?} exists; pass replace=true to update it (its run counts are kept)",
            recipe.name
        );
    }
    let now = now();
    if let Some(old) = &existing {
        recipe.runs = old.runs;
        recipe.fails = old.fails;
        recipe.last_ok = old.last_ok;
        recipe.created = old.created;
    } else {
        recipe.runs = 0;
        recipe.fails = 0;
        recipe.last_ok = None;
        recipe.created = now;
    }
    recipe.fails_in_a_row = 0;
    recipe.updated = now;
    let path = put(dir, &recipe)?;
    Ok(SaveOut {
        path,
        recipe,
        replaced: existing.is_some(),
        stripped_session_ids,
        text_params,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn fill_replaces_placeholders_in_one_pass() {
        let p = params(json!({"name": "{{other}}", "other": "x", "count": 3}));
        assert_eq!(
            fill(&json!("Hello {{name}}!"), &p),
            json!("Hello {{other}}!")
        );
        assert_eq!(fill(&json!("{{count}}"), &p), json!(3));
        assert_eq!(fill(&json!("{{ count }} items"), &p), json!("3 items"));
        assert_eq!(
            fill(&json!("{{missing}} {{other}}"), &p),
            json!("{{missing}} x")
        );
        assert_eq!(fill(&json!("{{not a name}}"), &p), json!("{{not a name}}"));
        assert_eq!(
            fill(
                &json!({"action": "type", "text": "{{name}}", "list": ["{{other}}"]}),
                &p
            ),
            json!({"action": "type", "text": "{{other}}", "list": ["x"]})
        );
    }

    #[test]
    fn portable_steps_lose_session_ids_only() {
        let (step, stripped) = portable(&json!({
            "action": "click", "x": 1, "y": 2, "window_id": "0x400003", "pid": 42,
            "window": {"window_id": 7, "title_contains": "Editor"}, "app": "editor"
        }));
        assert!(stripped);
        assert_eq!(
            step,
            json!({"action": "click", "x": 1, "y": 2, "window": {"title_contains": "Editor"}, "app": "editor"})
        );
        let (step, stripped) = portable(
            &json!({"action": "key", "key": "Return", "app_id": "app-4242", "window": {"pid": 1}}),
        );
        assert!(stripped);
        assert_eq!(step, json!({"action": "key", "key": "Return"}));
        let (step, stripped) = portable(
            &json!({"action": "browser_type", "target_id": "ABC", "selector": "#q", "text": "{{query}}"}),
        );
        assert!(stripped);
        assert_eq!(
            step,
            json!({"action": "browser_type", "selector": "#q", "text": "{{query}}"})
        );
        let (_, stripped) = portable(&json!({"action": "wait", "ms": 5}));
        assert!(!stripped);
    }

    #[test]
    fn window_relative_steps_keep_a_lasting_target() {
        assert!(session_only_target(
            &json!({"action": "click", "x": 1, "y": 2, "window_id": "7"})
        ));
        assert!(session_only_target(
            &json!({"action": "click", "window": {"pid": 9}, "app": "app-9"})
        ));
        assert!(!session_only_target(
            &json!({"action": "click", "window_id": "7", "class_contains": "Gedit"})
        ));
        assert!(!session_only_target(
            &json!({"action": "click", "app_id": "app-9", "app": "editor"})
        ));
        assert!(!session_only_target(
            &json!({"action": "click", "x": 1, "y": 2})
        ));
        let error = check_lasting_targets(&[
            json!({"action": "key", "key": "a", "title_contains": "Editor"}),
            json!({"action": "Drag", "x": 1, "y": 2, "to_x": 3, "to_y": 4, "window_id": "7"}),
        ])
        .unwrap_err()
        .to_string();
        assert!(
            error.starts_with("step 1 (drag) uses coordinates"),
            "{error}"
        );
        let error =
            check_lasting_targets(&[json!({"action": "CLICK", "x": 1, "y": 2, "window_id": "7"})])
                .unwrap_err()
                .to_string();
        assert!(
            error.starts_with("step 0 (click) uses coordinates"),
            "{error}"
        );
        for action in [
            "close_window",
            "focus_window",
            "wait_window_gone",
            "key",
            "type",
            "ui_invoke",
        ] {
            let error = check_lasting_targets(&[json!({"action": action, "window_id": "7"})])
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("would act on another window"),
                "{action}: {error}"
            );
        }
        assert!(
            check_lasting_targets(&[json!({"action": "close_window", "app": "app-42"})]).is_err()
        );
        assert!(check_lasting_targets(&[
            json!({"action": "close_window", "window_id": "7", "class_contains": "Gedit"})
        ])
        .is_ok());
        assert!(check_lasting_targets(&[json!({"action": "key", "key": "Return"})]).is_ok());
        assert!(check_lasting_targets(&[
            json!({"action": "click", "x": 1, "y": 2, "window_id": "7", "title_contains": "Editor"})
        ])
        .is_ok());
    }

    #[test]
    fn recipe_files_match_the_sibling_format() {
        let text = r#"{"name":"Export PDF","use_when":"export","params":{"file":null},"steps":[{"action":"key","key":"p","modifiers":"ctrl"}],"runs":2,"fails":1,"fails_in_a_row":0,"last_ok":1700000000,"created":1,"updated":2,"before":"","check":"","notes":"","window_size":null}"#;
        let recipe: Recipe = serde_json::from_str(text).unwrap();
        assert_eq!(recipe.runs, 2);
        let value = serde_json::to_value(&recipe).unwrap();
        for key in [
            "name",
            "use_when",
            "before",
            "check",
            "params",
            "steps",
            "window_size",
            "notes",
            "runs",
            "fails",
            "fails_in_a_row",
            "last_ok",
            "created",
            "updated",
        ] {
            assert!(value.get(key).is_some(), "missing {key}");
        }
        let minimal: Recipe = serde_json::from_str(r#"{"name":"a","steps":[]}"#).unwrap();
        assert_eq!(minimal.fails_in_a_row, 0);
    }

    #[test]
    fn book_saves_lists_runs_counters_and_deletes() {
        let dir = std::env::temp_dir().join(format!("aw-recipes-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let recipe = Recipe {
            name: "Say Hello".into(),
            use_when: "greet".into(),
            before: String::new(),
            check: String::new(),
            params: params(json!({"who": null})),
            steps: vec![
                json!({"action": "type", "text": "hi {{who}}", "window_id": "9", "title_contains": "Editor"}),
            ],
            window_size: None,
            notes: String::new(),
            runs: 9,
            fails: 9,
            fails_in_a_row: 9,
            last_ok: Some(1),
            created: 0,
            updated: 0,
        };
        let saved = save(None, &dir, recipe.clone(), None, false).unwrap();
        assert!(saved.path.ends_with("say-hello.json"));
        assert!(saved.stripped_session_ids);
        assert_eq!(saved.recipe.runs, 0);
        assert!(saved.recipe.steps[0].get("window_id").is_none());
        assert!(save(None, &dir, recipe.clone(), None, false).is_err());
        let mut old = get(&dir, "say hello").unwrap();
        old.runs = 4;
        old.fails_in_a_row = 3;
        put(&dir, &old).unwrap();
        let replaced = save(None, &dir, recipe, None, true).unwrap();
        assert!(replaced.replaced);
        assert_eq!(replaced.recipe.runs, 4);
        assert_eq!(replaced.recipe.fails_in_a_row, 0);
        let listed = list(&dir);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["name"], "Say Hello");
        assert!(delete(&dir, "Say Hello").unwrap());
        assert!(!delete(&dir, "Say Hello").unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recipe_names_are_slugged() {
        assert_eq!(slug("  Export PDF/report ").unwrap(), "export-pdf-report");
        assert!(slug("///").is_err());
        assert!(slug(&"x".repeat(81)).is_err());
    }
}
