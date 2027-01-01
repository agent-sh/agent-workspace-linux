//! Accessibility of workspace apps through AT-SPI, on the workspace's own
//! accessibility bus (`atspi-address` in its runtime directory). Never the
//! user's desktop bus: an app outside the workspace cannot be reached here.
//!
//! Elements are found by selector (name, name_contains, role, automation_id,
//! index) inside the app that owns the target window, then read, invoked or
//! given a value without moving the pointer.
use crate::workspace::WorkspaceStatus;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    time::{Duration, Instant},
};
use zbus::{
    blocking::{proxy::Builder, Connection, Proxy},
    proxy::CacheProperties,
    zvariant::{OwnedObjectPath, OwnedValue},
};

mod changes;
pub use changes::Snapshot;

const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const WALK_BUDGET: Duration = Duration::from_secs(15);
const CALL_TIMEOUT: Duration = Duration::from_secs(3);
pub const DEFAULT_TREE_DEPTH: usize = 30;
pub const DEFAULT_TREE_NODES: usize = 400;
pub const DEFAULT_FIND_DEPTH: usize = 30;
pub const DEFAULT_FIND_NODES: usize = 4000;
const MAX_TEXT_CHARS: usize = 4000;

// AtspiStateType bit numbers from at-spi2-core atspi-constants.h.
const STATE_NAMES: &[(u32, &str)] = &[
    (1, "active"),
    (4, "checked"),
    (7, "editable"),
    (8, "enabled"),
    (10, "expanded"),
    (11, "focusable"),
    (12, "focused"),
    (17, "multi_line"),
    (20, "pressed"),
    (22, "selectable"),
    (23, "selected"),
    (25, "showing"),
    (30, "visible"),
    (32, "indeterminate"),
    (41, "checkable"),
    (43, "read_only"),
];
const STATE_EDITABLE: u32 = 7;
const STATE_ENABLED: u32 = 8;
const STATE_FOCUSABLE: u32 = 11;
const STATE_FOCUSED: u32 = 12;
const STATE_SHOWING: u32 = 25;
const STATE_VISIBLE: u32 = 30;
const STATE_CHECKABLE: u32 = 41;

/// Which app (and window) a call reaches.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    pub pid: Option<u32>,
    pub window_title: Option<String>,
    /// Workspace position of the target window, used when a toolkit reports
    /// element positions relative to its window.
    pub window_origin: Option<(i32, i32)>,
}

#[derive(Debug, Clone, Default)]
pub struct Selector {
    pub name: Option<String>,
    pub name_contains: Option<String>,
    pub role: Option<String>,
    pub automation_id: Option<String>,
    pub index: usize,
}

impl Selector {
    pub fn from_step(step: &Value) -> Self {
        let text = |key: &str| {
            step.get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .filter(|value| !value.is_empty())
        };
        Self {
            name: text("name"),
            name_contains: text("name_contains"),
            role: text("role").or_else(|| text("control_type")),
            automation_id: text("automation_id").or_else(|| text("identifier")),
            index: step
                .get("index")
                .and_then(|value| {
                    value
                        .as_u64()
                        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
                })
                .unwrap_or(0)
                .min(5000) as usize,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.name_contains.is_none()
            && self.role.is_none()
            && self.automation_id.is_none()
    }

    fn matches(&self, node: &Node) -> bool {
        let name = node.name.to_lowercase();
        if let Some(wanted) = &self.name {
            if name != wanted.to_lowercase() {
                return false;
            }
        }
        if let Some(part) = &self.name_contains {
            if !name.contains(&part.to_lowercase()) {
                return false;
            }
        }
        if let Some(role) = &self.role {
            if !role_matches(&node.role, role) {
                return false;
            }
        }
        if let Some(id) = &self.automation_id {
            if node.accessible_id.as_deref() != Some(id.as_str()) {
                return false;
            }
        }
        true
    }

    fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(name) = &self.name {
            parts.push(format!("name={name:?}"));
        }
        if let Some(part) = &self.name_contains {
            parts.push(format!("name_contains={part:?}"));
        }
        if let Some(role) = &self.role {
            parts.push(format!("role={role:?}"));
        }
        if let Some(id) = &self.automation_id {
            parts.push(format!("automation_id={id:?}"));
        }
        if self.index > 0 {
            parts.push(format!("index={}", self.index));
        }
        parts.join(", ")
    }
}

fn normalize_role(role: &str) -> String {
    let lower = role.trim().to_lowercase().replace(['_', '-'], " ");
    let lower = lower
        .strip_prefix("ax")
        .map(str::to_string)
        .unwrap_or(lower);
    lower.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Role names differ per toolkit (GTK 4 says "text box" where GTK 3 says
/// "text"), so a few common names match their family.
fn role_matches(actual: &str, wanted: &str) -> bool {
    let actual = normalize_role(actual);
    let wanted = normalize_role(wanted);
    if actual == wanted {
        return true;
    }
    if wanted == "button" && actual == "toggle button" {
        return true;
    }
    const FAMILIES: &[&[&str]] = &[
        &["button", "push button"],
        &[
            "text",
            "entry",
            "text box",
            "textbox",
            "text field",
            "textfield",
            "edit",
            "textarea",
            "text area",
        ],
        &["checkbox", "check box"],
        &["radio", "radio button", "radiobutton"],
        &["combobox", "combo box"],
        &["menuitem", "menu item"],
        &["tab", "page tab"],
        &["window", "frame", "dialog"],
    ];
    FAMILIES
        .iter()
        .any(|family| family.contains(&wanted.as_str()) && family.contains(&actual.as_str()))
}

#[derive(Debug, Clone)]
struct Node {
    bus: String,
    path: String,
    name: String,
    role: String,
    description: String,
    accessible_id: Option<String>,
    child_count: Result<i32, Box<zbus::Error>>,
    states: [u32; 2],
    depth: usize,
}

impl Node {
    fn has_state(&self, bit: u32) -> bool {
        let word = (bit / 32) as usize;
        word < 2 && self.states[word] & (1 << (bit % 32)) != 0
    }

    /// What the element is and which state it is in, without its position.
    fn facts(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("role".into(), json!(self.role));
        out.insert("name".into(), json!(self.name));
        if let Some(id) = &self.accessible_id {
            out.insert("automation_id".into(), json!(id));
        }
        if !self.description.is_empty() && self.description != self.name {
            out.insert("description".into(), json!(self.description));
        }
        let states: Vec<&str> = STATE_NAMES
            .iter()
            .filter(|(bit, _)| self.has_state(*bit))
            .filter(|(bit, _)| ![STATE_ENABLED, STATE_SHOWING, STATE_VISIBLE].contains(bit))
            .map(|(_, name)| *name)
            .collect();
        if !states.is_empty() {
            out.insert("states".into(), json!(states));
        }
        // GTK 4 reports sensitive (24) where other toolkits report enabled.
        if !self.has_state(STATE_ENABLED) && !self.has_state(24) {
            out.insert("enabled".into(), json!(false));
        }
        out
    }
}

pub struct Tree {
    connection: Connection,
    scope: Scope,
    deadline: Instant,
    toolkit: Option<String>,
    roots: Vec<(String, String)>,
}

fn proxy<'a>(
    connection: &'a Connection,
    bus: &'a str,
    path: &'a str,
    interface: &'a str,
) -> Result<Proxy<'a>> {
    Ok(Builder::<Proxy>::new(connection)
        .destination(bus)?
        .path(path)?
        .interface(interface)?
        .cache_properties(CacheProperties::No)
        .build()?)
}

/// Whether a call failed because the app did not answer in time.
fn timed_out(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<zbus::Error>(),
        Some(zbus::Error::InputOutput(error)) if error.kind() == std::io::ErrorKind::TimedOut
    )
}

fn value_string(map: &HashMap<String, OwnedValue>, key: &str) -> String {
    map.get(key)
        .and_then(|value| String::try_from(value.clone()).ok())
        .unwrap_or_default()
}

/// The workspace's accessibility bus address.
pub fn bus_address(status: &WorkspaceStatus) -> Result<String> {
    if let Some(warning) = &status.accessibility_warning {
        bail!(
            "workspace {} has no accessibility bus: {warning}",
            status.id
        );
    }
    let path = status.runtime_dir.join("atspi-address");
    let address = fs::read_to_string(&path).with_context(|| {
        format!(
            "workspace {} has no accessibility bus ({} is missing). Install at-spi2-core and restart the workspace with this version.",
            status.id,
            path.display()
        )
    })?;
    Ok(address.trim().to_string())
}

impl Tree {
    pub fn open(status: &WorkspaceStatus, scope: Scope) -> Result<Self> {
        let mut tree = Self::connect(status, scope)?;
        tree.find_roots()?;
        Ok(tree)
    }

    fn connect(status: &WorkspaceStatus, scope: Scope) -> Result<Self> {
        let address = bus_address(status)?;
        let connection = zbus::blocking::connection::Builder::address(address.as_str())?
            .method_timeout(CALL_TIMEOUT)
            .build()
            .context("connect to the workspace accessibility bus")?;
        Ok(Self {
            connection,
            scope,
            deadline: Instant::now() + WALK_BUDGET,
            toolkit: None,
            roots: Vec::new(),
        })
    }

    fn apps(&self) -> Result<Vec<(String, OwnedObjectPath)>> {
        let registry = proxy(&self.connection, REGISTRY, ROOT_PATH, ACCESSIBLE)?;
        registry
            .call("GetChildren", &())
            .context("list accessible apps in the workspace")
    }

    fn find_roots(&mut self) -> Result<()> {
        let apps = self.apps()?;
        let dbus = zbus::blocking::fdo::DBusProxy::new(&self.connection)?;
        let mut matched = Vec::new();
        for (bus, path) in apps {
            if let Some(pid) = self.scope.pid {
                let Ok(name) = zbus::names::BusName::try_from(bus.as_str()) else {
                    continue;
                };
                if dbus.get_connection_unix_process_id(name).ok() != Some(pid) {
                    continue;
                }
            }
            matched.push((bus, path.as_str().to_string()));
        }
        if matched.is_empty() {
            match self.scope.pid {
                Some(pid) => bail!(
                    "the app of this window (pid {pid}) has no accessibility tree on the workspace bus. GTK and Qt apps register when they start; an app started before its workspace had an accessibility bus, or a toolkit without AT-SPI (xterm, plain X11), cannot be reached: use clicks and keys instead."
                ),
                None => bail!("no app in this workspace exposes an accessibility tree yet"),
            }
        }
        if matched.len() == 1 {
            let (bus, path) = &matched[0];
            if let Ok(app) = proxy(&self.connection, bus, path, "org.a11y.atspi.Application") {
                let name: Option<String> = app.get_property("ToolkitName").ok();
                let version: Option<String> = app.get_property("Version").ok();
                self.toolkit = name.map(|name| match version {
                    Some(version) if !version.is_empty() => format!("{name} {version}"),
                    _ => name,
                });
            }
        }
        // Prefer the frame whose name is the window title, so a call targets
        // the window it names when an app has several.
        if let Some(title) = self.scope.window_title.clone() {
            let mut frames = Vec::new();
            for (bus, path) in &matched {
                if let Ok(children) = self.children(bus, path) {
                    for (child_bus, child_path) in children {
                        if let Ok(name) = self.frame_name(&child_bus, &child_path) {
                            if name == title {
                                frames.push((child_bus, child_path));
                            }
                        }
                    }
                }
            }
            if !frames.is_empty() {
                self.roots = frames;
                return Ok(());
            }
        }
        self.roots = matched;
        Ok(())
    }

    fn check_deadline(&self) -> Result<()> {
        if Instant::now() >= self.deadline {
            bail!("the accessibility walk took longer than {} s; narrow it with max_depth or a window target", WALK_BUDGET.as_secs());
        }
        Ok(())
    }

    fn children(&self, bus: &str, path: &str) -> Result<Vec<(String, String)>> {
        let accessible = proxy(&self.connection, bus, path, ACCESSIBLE)?;
        let children: Vec<(String, OwnedObjectPath)> = accessible.call("GetChildren", &())?;
        Ok(children
            .into_iter()
            .filter(|(child_bus, path)| child_bus == bus && path.as_str() != "/org/a11y/atspi/null")
            .map(|(child_bus, path)| (child_bus, path.as_str().to_string()))
            .collect())
    }

    fn frame_name(&self, bus: &str, path: &str) -> Result<String> {
        // A failed ChildCount read must not widen a window match to the whole app.
        Ok(proxy(&self.connection, bus, path, ACCESSIBLE)?.get_property("Name")?)
    }

    fn node(&self, bus: &str, path: &str, depth: usize) -> Result<Node> {
        let properties = proxy(
            &self.connection,
            bus,
            path,
            "org.freedesktop.DBus.Properties",
        )?;
        // Qt answers Get but not GetAll for its accessibles.
        let all = properties
            .call("GetAll", &(ACCESSIBLE,))
            .map_err(anyhow::Error::from);
        let values: HashMap<String, OwnedValue> = match all {
            Ok(values) => values,
            // A busy app would let each of the calls below time out too.
            Err(error) if timed_out(&error) => return Err(error),
            Err(_) => ["Name", "Description", "AccessibleId"]
                .into_iter()
                .filter_map(|key| {
                    let value = properties
                        .call::<_, _, OwnedValue>("Get", &(ACCESSIBLE, key))
                        .map_err(anyhow::Error::from);
                    match value {
                        Ok(value) => Some(Ok((key.to_string(), value))),
                        Err(error) if timed_out(&error) => Some(Err(error)),
                        Err(_) => None,
                    }
                })
                .collect::<Result<_>>()?,
        };
        // GetAll can omit a failed property. Treating a missing ChildCount
        // as zero would report every descendant as gone.
        let child_count = match values.get("ChildCount") {
            Some(value) => Ok(value.clone()),
            None => properties.call::<_, _, OwnedValue>("Get", &(ACCESSIBLE, "ChildCount")),
        }
        .and_then(|value| i32::try_from(value).map_err(Into::into))
        .map_err(Box::new);
        let accessible = proxy(&self.connection, bus, path, ACCESSIBLE)?;
        let role: String = accessible.call("GetRoleName", &())?;
        let states: Vec<u32> = accessible.call("GetState", &())?;
        let accessible_id = Some(value_string(&values, "AccessibleId")).filter(|id| !id.is_empty());
        Ok(Node {
            bus: bus.to_string(),
            path: path.to_string(),
            name: value_string(&values, "Name"),
            role,
            description: value_string(&values, "Description"),
            accessible_id,
            child_count,
            states: [
                states.first().copied().unwrap_or(0),
                states.get(1).copied().unwrap_or(0),
            ],
            depth,
        })
    }

    fn interfaces(&self, node: &Node) -> Vec<String> {
        proxy(&self.connection, &node.bus, &node.path, ACCESSIBLE)
            .and_then(|accessible| Ok(accessible.call::<_, _, Vec<String>>("GetInterfaces", &())?))
            .unwrap_or_default()
    }

    /// Breadth-first walk from the scope roots. `visit` returns false to stop.
    fn walk(
        &self,
        max_depth: usize,
        max_nodes: usize,
        mut visit: impl FnMut(&Node) -> bool,
    ) -> Result<usize> {
        let mut queue: VecDeque<(String, String, usize)> = self
            .roots
            .iter()
            .map(|(bus, path)| (bus.clone(), path.clone(), 0))
            .collect();
        let mut seen = HashSet::new();
        let mut visited = 0;
        while let Some((bus, path, depth)) = queue.pop_front() {
            self.check_deadline()?;
            if !seen.insert((bus.clone(), path.clone())) {
                continue;
            }
            let Ok(node) = self.node(&bus, &path, depth) else {
                continue;
            };
            visited += 1;
            if !visit(&node) || visited >= max_nodes {
                break;
            }
            // A control can still be matched and its children enumerated
            // when the toolkit cannot supply a count.
            if depth < max_depth && !matches!(node.child_count, Ok(0)) {
                if let Ok(children) = self.children(&bus, &path) {
                    for (child_bus, child_path) in children {
                        queue.push_back((child_bus, child_path, depth + 1));
                    }
                }
            }
        }
        Ok(visited)
    }

    fn extents(&self, node: &Node) -> Option<(i32, i32, i32, i32)> {
        let component = proxy(
            &self.connection,
            &node.bus,
            &node.path,
            "org.a11y.atspi.Component",
        )
        .ok()?;
        let screen: (i32, i32, i32, i32) = component.call("GetExtents", &(0u32,)).ok()?;
        // GTK 4 knows positions only relative to its window; place them in
        // the workspace with the window's own position.
        if self
            .toolkit
            .as_deref()
            .is_some_and(|toolkit| toolkit.starts_with("GTK 4"))
        {
            if let (Some((x, y)), Ok(window)) = (
                self.scope.window_origin,
                component.call::<_, _, (i32, i32, i32, i32)>("GetExtents", &(1u32,)),
            ) {
                return Some((x + window.0, y + window.1, window.2, window.3));
            }
        }
        Some(screen)
    }

    fn describe(&self, node: &Node, detail: bool) -> Value {
        let mut out = node.facts();
        out.insert("depth".into(), json!(node.depth));
        if let Some((x, y, width, height)) = self.extents(node) {
            // Elements that are not on screen (closed menus) report
            // i32::MIN positions or a 1x1 size; leave their position out.
            if width > 1
                && height > 1
                && width < 100_000
                && height < 100_000
                && x > i32::MIN / 2
                && y > i32::MIN / 2
            {
                out.insert("x".into(), json!(x));
                out.insert("y".into(), json!(y));
                out.insert("width".into(), json!(width));
                out.insert("height".into(), json!(height));
                out.insert("center".into(), json!([x + width / 2, y + height / 2]));
            }
        }
        if detail {
            let interfaces = self.interfaces(node);
            if let Some(text) = self.text(node, &interfaces) {
                out.insert("text".into(), json!(text));
            }
            if interfaces.iter().any(|name| name == "org.a11y.atspi.Value") {
                if let Ok(value) = proxy(
                    &self.connection,
                    &node.bus,
                    &node.path,
                    "org.a11y.atspi.Value",
                ) {
                    if let Ok(current) = value.get_property::<f64>("CurrentValue") {
                        out.insert("value".into(), json!(current));
                    }
                    if let Ok(min) = value.get_property::<f64>("MinimumValue") {
                        out.insert("minimum".into(), json!(min));
                    }
                    if let Ok(max) = value.get_property::<f64>("MaximumValue") {
                        out.insert("maximum".into(), json!(max));
                    }
                }
            }
            let actions = self.actions(node);
            if !actions.is_empty() {
                out.insert("actions".into(), json!(actions));
            }
        }
        Value::Object(out)
    }

    fn text(&self, node: &Node, interfaces: &[String]) -> Option<String> {
        self.full_text(node, interfaces)
            .map(|content| content.chars().take(MAX_TEXT_CHARS).collect())
    }

    /// The element's whole text, for checking a value that was just set.
    fn full_text(&self, node: &Node, interfaces: &[String]) -> Option<String> {
        if !interfaces.iter().any(|name| name == "org.a11y.atspi.Text") {
            return None;
        }
        let text = proxy(
            &self.connection,
            &node.bus,
            &node.path,
            "org.a11y.atspi.Text",
        )
        .ok()?;
        let count: i32 = text.get_property("CharacterCount").ok()?;
        text.call("GetText", &(0i32, count)).ok()
    }

    fn actions(&self, node: &Node) -> Vec<String> {
        let Ok(action) = proxy(
            &self.connection,
            &node.bus,
            &node.path,
            "org.a11y.atspi.Action",
        ) else {
            return Vec::new();
        };
        let count: i32 = action.get_property("NActions").unwrap_or(0);
        (0..count.clamp(0, 32))
            .filter_map(|index| action.call::<_, _, String>("GetName", &(index,)).ok())
            .collect()
    }

    fn interactive(&self, node: &Node) -> bool {
        if node.has_state(STATE_FOCUSABLE) {
            return true;
        }
        let interfaces = self.interfaces(node);
        interfaces.iter().any(|name| {
            name == "org.a11y.atspi.Action"
                || name == "org.a11y.atspi.EditableText"
                || name == "org.a11y.atspi.Value"
        }) && !self.actions(node).is_empty()
            || interfaces
                .iter()
                .any(|name| name == "org.a11y.atspi.EditableText")
    }

    fn header(&self) -> Map<String, Value> {
        let mut out = Map::new();
        if let Some(toolkit) = &self.toolkit {
            out.insert("toolkit".into(), json!(toolkit));
        }
        out
    }

    pub fn tree(
        &self,
        max_depth: usize,
        max_nodes: usize,
        interactive_only: bool,
    ) -> Result<Value> {
        let mut nodes = Vec::new();
        let visited = self.walk(max_depth, max_nodes, |node| {
            if !interactive_only || self.interactive(node) {
                nodes.push(self.describe(node, false));
            }
            true
        })?;
        let mut out = self.header();
        out.insert("visited".into(), json!(visited));
        out.insert("truncated".into(), json!(visited >= max_nodes));
        out.insert("nodes".into(), Value::Array(nodes));
        Ok(Value::Object(out))
    }

    fn find_nodes(
        &self,
        selector: &Selector,
        max_depth: usize,
        max_nodes: usize,
        limit: usize,
    ) -> Result<Vec<Node>> {
        let mut found = Vec::new();
        self.walk(max_depth, max_nodes, |node| {
            if selector.matches(node) {
                found.push(node.clone());
            }
            found.len() < limit
        })?;
        Ok(found)
    }

    pub fn find(&self, selector: &Selector, max_depth: usize, max_nodes: usize) -> Result<Value> {
        if selector.is_empty() {
            bail!("give name, name_contains, role or automation_id");
        }
        let found = self.find_nodes(selector, max_depth, max_nodes, selector.index + 25)?;
        let mut out = self.header();
        out.insert(
            "matches".into(),
            Value::Array(
                found
                    .iter()
                    .map(|node| self.describe(node, false))
                    .collect(),
            ),
        );
        Ok(Value::Object(out))
    }

    fn pick(&self, selector: &Selector, max_depth: usize) -> Result<Node> {
        if selector.is_empty() {
            bail!("give name, name_contains, role or automation_id");
        }
        let found = self.find_nodes(selector, max_depth, DEFAULT_FIND_NODES, selector.index + 1)?;
        found.into_iter().nth(selector.index).ok_or_else(|| {
            anyhow!(
                "no accessible element matches {}; read workspace_ui_tree for names and roles",
                selector.describe()
            )
        })
    }

    pub fn read(&self, selector: &Selector, max_depth: usize) -> Result<Value> {
        let node = self.pick(selector, max_depth)?;
        let mut out = self.header();
        out.insert("element".into(), self.describe(&node, true));
        Ok(Value::Object(out))
    }

    pub fn invoke(
        &self,
        selector: &Selector,
        max_depth: usize,
        action_name: Option<&str>,
    ) -> Result<Value> {
        let node = self.pick(selector, max_depth)?;
        let actions = self.actions(&node);
        const PREFERRED: &[&str] = &[
            "click", "press", "activate", "toggle", "jump", "open", "select",
        ];
        let index = match action_name {
            Some(wanted) => Some(
                actions
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(wanted))
                    .ok_or_else(|| {
                        anyhow!(
                            "{} {:?} has no action {wanted:?}; it has {actions:?}",
                            node.role,
                            node.name
                        )
                    })?,
            ),
            None => PREFERRED
                .iter()
                .find_map(|wanted| {
                    actions
                        .iter()
                        .position(|name| name.eq_ignore_ascii_case(wanted))
                })
                // A lone action is the default one; with several and none
                // of the usual names, guessing could do the wrong thing.
                .or(if actions.len() == 1 { Some(0) } else { None }),
        };
        let Some(index) = index else {
            let element = self.describe(&node, false);
            if !actions.is_empty() {
                bail!(
                    "{} {:?} has several actions and no default one: {actions:?}; pass action_name, or click its center {}",
                    node.role,
                    node.name,
                    element
                        .get("center")
                        .map(Value::to_string)
                        .unwrap_or_else(|| "(position unknown)".into())
                );
            }
            bail!(
                "{} {:?} has no accessible action; click its center {} instead",
                node.role,
                node.name,
                element
                    .get("center")
                    .map(Value::to_string)
                    .unwrap_or_else(|| "(position unknown)".into())
            );
        };
        let action = proxy(
            &self.connection,
            &node.bus,
            &node.path,
            "org.a11y.atspi.Action",
        )?;
        let done: bool = action
            .call("DoAction", &(index as i32,))
            .with_context(|| format!("{} action failed", actions[index]))?;
        if !done {
            bail!("{} refused its {} action", node.role, actions[index]);
        }
        let mut out = self.header();
        out.insert("done".into(), json!(actions[index]));
        out.insert("element".into(), self.describe(&node, false));
        Ok(Value::Object(out))
    }

    pub fn focus(&self, selector: &Selector, max_depth: usize) -> Result<Value> {
        let node = self.pick(selector, max_depth)?;
        self.grab_focus(&node)?;
        let mut out = self.header();
        out.insert("focused".into(), self.describe(&node, false));
        Ok(Value::Object(out))
    }

    fn grab_focus(&self, node: &Node) -> Result<()> {
        let component = proxy(
            &self.connection,
            &node.bus,
            &node.path,
            "org.a11y.atspi.Component",
        )?;
        let ok: bool = component.call("GrabFocus", &()).context("GrabFocus")?;
        if !ok {
            bail!("{} {:?} did not take focus", node.role, node.name);
        }
        Ok(())
    }

    /// Set an element's text (EditableText) or number (Value). Returns
    /// Ok(None) when the element has text that its toolkit does not let
    /// AT-SPI replace; the caller then types instead.
    pub fn set_value(
        &self,
        selector: &Selector,
        max_depth: usize,
        value: &str,
    ) -> Result<SetValue<'_>> {
        let node = self.pick(selector, max_depth)?;
        self.set_node_value(node, value)
    }

    /// Set the text of the focused editable element of the scope.
    pub fn set_focused_text(&self, value: &str) -> Result<SetValue<'_>> {
        let mut focused = None;
        self.walk(DEFAULT_FIND_DEPTH, DEFAULT_FIND_NODES, |node| {
            if node.has_state(STATE_FOCUSED) && matches!(node.child_count, Ok(0))
                || node.has_state(STATE_FOCUSED)
                    && self
                        .interfaces(node)
                        .iter()
                        .any(|name| name == "org.a11y.atspi.Text")
            {
                focused = Some(node.clone());
                return false;
            }
            true
        })?;
        let node = focused.ok_or_else(|| {
            anyhow!("nothing in this window has keyboard focus; click the field first")
        })?;
        self.set_node_value(node, value)
    }

    fn set_node_value(&self, node: Node, value: &str) -> Result<SetValue<'_>> {
        let interfaces = self.interfaces(&node);
        let has = |interface: &str| interfaces.iter().any(|name| name == interface);
        // A number for an element with a value (spin button, slider) sets the
        // value itself: GTK spin buttons take typed text only on activation.
        if has("org.a11y.atspi.Value") {
            if let Ok(number) = value.trim().parse::<f64>() {
                let proxy = proxy(
                    &self.connection,
                    &node.bus,
                    &node.path,
                    "org.a11y.atspi.Value",
                )?;
                proxy
                    .set_property("CurrentValue", number)
                    .map_err(|error| anyhow!("{error}"))?;
                let now: f64 = proxy.get_property("CurrentValue").unwrap_or(f64::NAN);
                if (now - number).abs() > 1e-9 {
                    // Name the range, never the value: errors reach the event log.
                    let min: f64 = proxy.get_property("MinimumValue").unwrap_or(f64::NAN);
                    let max: f64 = proxy.get_property("MaximumValue").unwrap_or(f64::NAN);
                    bail!(
                        "{} {:?} did not take the value; its range is {min} to {max}",
                        node.role,
                        node.name
                    );
                }
                return Ok(SetValue::Done(self.result_after_set(&node, "value")));
            }
        }
        if has("org.a11y.atspi.Value") && value.trim().parse::<f64>().is_err() {
            bail!(
                "{} {:?} takes a number; the value given ({} characters) is not one",
                node.role,
                node.name,
                value.chars().count()
            );
        }
        if has("org.a11y.atspi.EditableText") {
            let editable = proxy(
                &self.connection,
                &node.bus,
                &node.path,
                "org.a11y.atspi.EditableText",
            )?;
            let accepted: zbus::Result<bool> = editable.call("SetTextContents", &(value,));
            if matches!(accepted, Ok(true)) {
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    let now = self.full_text(&node, &interfaces).unwrap_or_default();
                    if now == value {
                        return Ok(SetValue::Done(self.result_after_set(&node, "text")));
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(30));
                }
            }
        }
        if has("org.a11y.atspi.Text") || node.has_state(STATE_EDITABLE) {
            return Ok(SetValue::NeedsTyping(TypingTarget { tree: self, node }));
        }
        bail!(
            "{} {:?} has no editable text or value",
            node.role,
            node.name
        )
    }

    fn result_after_set(&self, node: &Node, how: &str) -> Value {
        let mut out = self.header();
        out.insert("done".into(), json!(how));
        out.insert("element".into(), self.describe(node, true));
        Value::Object(out)
    }
}

pub enum SetValue<'a> {
    Done(Value),
    /// The toolkit does not let AT-SPI replace this text: focus it, then type.
    NeedsTyping(TypingTarget<'a>),
}

pub struct TypingTarget<'a> {
    tree: &'a Tree,
    node: Node,
}

impl TypingTarget<'_> {
    pub fn focus(&self) -> Result<()> {
        self.tree.grab_focus(&self.node)
    }

    /// The whole text of the field, untruncated.
    pub fn text(&self) -> Option<String> {
        let interfaces = self.tree.interfaces(&self.node);
        self.tree.full_text(&self.node, &interfaces)
    }

    pub fn result(&self, how: &str) -> Value {
        self.tree.result_after_set(&self.node, how)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_families_match_toolkit_names() {
        assert!(role_matches("push button", "button"));
        assert!(role_matches("toggle button", "button"));
        assert!(role_matches("push button", "Button"));
        assert!(role_matches("push button", "AXButton"));
        assert!(!role_matches("toggle button", "push button"));
        assert!(role_matches("text", "entry"));
        assert!(role_matches("text box", "textfield"));
        assert!(role_matches("check box", "checkbox"));
        assert!(!role_matches("label", "button"));
    }

    #[test]
    fn selector_reads_sibling_field_names() {
        let selector = Selector::from_step(&json!({
            "name_contains": "save",
            "control_type": "button",
            "automation_id": "save-button",
            "index": "2"
        }));
        assert_eq!(selector.name_contains.as_deref(), Some("save"));
        assert_eq!(selector.role.as_deref(), Some("button"));
        assert_eq!(selector.automation_id.as_deref(), Some("save-button"));
        assert_eq!(selector.index, 2);
        assert!(Selector::from_step(&json!({"name": ""})).is_empty());
    }
}
