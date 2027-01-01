//! What a batch changed on screen: every element that shows before the first
//! step and after the last one, and the difference between the two.
use super::{proxy, Node, Scope, Tree, ACCESSIBLE};
use super::{timed_out, CALL_TIMEOUT, DEFAULT_FIND_NODES, WALK_BUDGET};
use super::{STATE_CHECKABLE, STATE_FOCUSABLE, STATE_SHOWING};
use crate::workspace::WorkspaceStatus;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};

/// Elements listed per window and kind of change; the rest are counted.
const MAX_LISTED: usize = 100;
/// Characters of text read per snapshot; more is too much to hold and compare.
const MAX_READ_TEXT: usize = 1_000_000;
/// Longer text is cut down to the part that changed.
const MAX_LISTED_TEXT: usize = 200;
/// How much unchanged text is kept around a changed part.
const TEXT_CONTEXT: usize = 20;

/// ATSPI_ROLE_PASSWORD_TEXT from at-spi2-core atspi-constants.h.
const ROLE_PASSWORD_TEXT: u32 = 40;

/// D-Bus name and object path, which stay the same while an element lives.
type Key = (String, String);

#[derive(Debug, Default)]
pub struct Snapshot {
    windows: Vec<(Key, String)>,
    elements: Vec<Element>,
}

#[derive(Debug)]
struct Element {
    key: Key,
    window: usize,
    facts: Map<String, Value>,
    /// GTK 4 also lists the label inside a button, which says nothing that
    /// the button's own name doesn't.
    repeats_parent: bool,
}

impl Snapshot {
    /// Read the windows of every app in the workspace. A workspace without
    /// accessible apps gives an empty snapshot.
    pub fn take(status: &WorkspaceStatus) -> Result<Self> {
        let tree = Tree::connect(status, Scope::default())?;
        let windows = tree.apps()?.into_iter().map(|(bus, path)| {
            Ok(present(tree.children(&bus, path.as_str()))?.unwrap_or_default())
        });
        Self::from_windows(&tree, windows)
    }

    fn from_windows(tree: &Tree, apps: impl IntoIterator<Item = Result<Vec<Key>>>) -> Result<Self> {
        let mut snapshot = Self::default();
        // GTK 3 lists an open drop-down both in its window and on its own.
        let mut seen = HashSet::new();
        let mut text_left = MAX_READ_TEXT;
        for windows in apps {
            for window in windows? {
                if seen.contains(&window) {
                    continue;
                }
                let Some(node) = present(tree.node(&window.0, &window.1, 0))? else {
                    continue;
                };
                let index = snapshot.windows.len();
                snapshot.windows.push((window.clone(), node.name));
                // Each with the name of its parent.
                let mut queue = VecDeque::from([(window.clone(), String::new())]);
                while let Some((key, parent)) = queue.pop_front() {
                    tree.check_deadline().map_err(|_| anyhow!("reading the windows took longer than {} s: they have too many elements, or an app is slow; use a screenshot instead", WALK_BUDGET.as_secs()))?;
                    if !seen.insert(key.clone()) {
                        continue;
                    }
                    if seen.len() > DEFAULT_FIND_NODES {
                        // The rest would look as if it had appeared or gone.
                        bail!("the windows have more than {DEFAULT_FIND_NODES} elements, too many to compare; read workspace_ui_tree instead");
                    }
                    let Some(node) = present(tree.node(&key.0, &key.1, 0))? else {
                        continue;
                    };
                    let count = node.child_count.as_ref().map_err(|error| {
                        anyhow!("cannot compare descendants without ChildCount: {error}")
                    })?;
                    if *count != 0 {
                        let children = present(tree.children(&key.0, &key.1))?.unwrap_or_default();
                        queue.extend(children.into_iter().map(|key| (key, node.name.clone())));
                    }
                    if let Some(facts) = tree.content(&node, &mut text_left)? {
                        snapshot.elements.push(Element {
                            key,
                            window: index,
                            repeats_parent: repeats_parent(&facts, &parent),
                            facts,
                        });
                    }
                }
                // Only a part may have been read of a window that just closed.
                if present(tree.node(&window.0, &window.1, 0))?.is_none() {
                    snapshot.windows.truncate(index);
                    snapshot.elements.retain(|element| element.window != index);
                }
            }
        }
        Ok(snapshot)
    }

    /// The changes from `before` to this snapshot, one entry per window.
    pub fn changes_since(&self, before: &Self) -> Value {
        let old: HashMap<&Key, &Element> = before.elements.iter().map(|e| (&e.key, e)).collect();
        let kept: HashSet<&Key> = self.elements.iter().map(|e| &e.key).collect();
        let mut gone: Vec<&Element> = before
            .elements
            .iter()
            .filter(|element| !kept.contains(&element.key))
            .collect();
        let mut entries = Vec::new();
        for (index, (key, title)) in self.windows.iter().enumerate() {
            let mut appeared = Vec::new();
            let mut changed = Vec::new();
            for element in self.elements.iter().filter(|e| e.window == index) {
                match old.get(&element.key) {
                    Some(old) if old.repeats_parent && element.repeats_parent => {}
                    Some(old) => changed.extend(difference(&old.facts, &element.facts)),
                    // Toolkits rebuild list rows; one that says the same as
                    // before is not news.
                    None => match gone.iter().position(|old| {
                        before.windows[old.window].0 == *key
                            && old.repeats_parent == element.repeats_parent
                            && old.facts == element.facts
                    }) {
                        Some(same) => {
                            gone.swap_remove(same);
                        }
                        None if element.repeats_parent => {}
                        None => appeared.push(shortened(&element.facts)),
                    },
                }
            }
            let old_window = before.windows.iter().position(|(old, _)| old == key);
            let removed = gone
                .iter()
                .filter(|old| Some(old.window) == old_window && !old.repeats_parent)
                .map(|old| {
                    let facts = shortened(&old.facts);
                    json!({"role": facts["role"], "name": facts["name"]})
                })
                .collect();
            let mut entry = Map::new();
            entry.insert("window".into(), json!(title));
            if old_window.is_none() {
                entry.insert("opened".into(), json!(true));
            }
            list(&mut entry, "appeared", appeared);
            list(&mut entry, "gone", removed);
            list(&mut entry, "changed", changed);
            if entry.len() > 1 {
                entries.push(Value::Object(entry));
            }
        }
        for (key, title) in &before.windows {
            if !self.windows.iter().any(|(open, _)| open == key) {
                entries.push(json!({"window": title, "closed": true}));
            }
        }
        Value::Array(entries)
    }
}

/// What was read, or None if the element or its app has gone since it was
/// listed, or doesn't have it: some toolkits list an interface that they don't
/// answer. Any other failure is an error: what could not be read would look as
/// if it had gone.
fn present<T>(read: Result<T>) -> Result<Option<T>> {
    let error = match read {
        Ok(value) => return Ok(Some(value)),
        Err(error) => error,
    };
    if timed_out(&error) {
        bail!(
            "an app did not answer within {} s, so its changes are unknown; wait until it is done",
            CALL_TIMEOUT.as_secs()
        );
    }
    let is_gone = |name: &str| {
        [
            "org.freedesktop.DBus.Error.UnknownObject",
            // GLib's answer for an object that is no longer there.
            "org.freedesktop.DBus.Error.UnknownMethod",
            "org.freedesktop.DBus.Error.UnknownInterface",
            "org.freedesktop.DBus.Error.UnknownProperty",
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "org.freedesktop.DBus.Error.NameHasNoOwner",
            // The bus sends this when the app quits before it answers.
            "org.freedesktop.DBus.Error.NoReply",
        ]
        .contains(&name)
    };
    let gone = match error.downcast_ref::<zbus::Error>() {
        Some(zbus::Error::MethodError(name, _, _)) => is_gone(name.as_str()),
        // Properties.Get converts standard D-Bus errors into typed FDO errors.
        Some(zbus::Error::FDO(err)) => is_gone(zbus::DBusError::name(err.as_ref()).as_str()),
        _ => false,
    };
    if gone {
        return Ok(None);
    }
    Err(error.context("an app's elements could not be read, so its changes are unknown"))
}

impl Tree {
    /// What a user can see of an element, or None if there is nothing to see.
    fn content(&self, node: &Node, text_left: &mut usize) -> Result<Option<Map<String, Value>>> {
        let (mut text, mut value) = (None, None);
        if node.has_state(STATE_SHOWING) {
            let accessible = proxy(&self.connection, &node.bus, &node.path, ACCESSIBLE)?;
            let interfaces: Vec<String> =
                match present(accessible.call("GetInterfaces", &()).map_err(Into::into))? {
                    Some(interfaces) => interfaces,
                    None => return Ok(None),
                };
            let has = |interface: &str| interfaces.iter().any(|name| name == interface);
            // GTK 4.14 calls a password field a text box; only the number of
            // its role tells them apart.
            if has("org.a11y.atspi.Text")
                && present(accessible.call("GetRole", &()).map_err(Into::into))?
                    .is_some_and(|role: u32| role != ROLE_PASSWORD_TEXT)
            {
                let of = proxy(
                    &self.connection,
                    &node.bus,
                    &node.path,
                    "org.a11y.atspi.Text",
                )?;
                let count: i32 =
                    present(of.get_property("CharacterCount").map_err(Into::into))?.unwrap_or(0);
                *text_left = text_left
                    .checked_sub(count.max(0) as usize)
                    .ok_or_else(|| anyhow!("the windows have more than {MAX_READ_TEXT} characters of text, too much to compare; use workspace_ui_read or a screenshot instead"))?;
                text = present(of.call("GetText", &(0i32, count)).map_err(Into::into))?;
            }
            if has("org.a11y.atspi.Value") {
                let of = proxy(
                    &self.connection,
                    &node.bus,
                    &node.path,
                    "org.a11y.atspi.Value",
                )?;
                value = present(of.get_property("CurrentValue").map_err(Into::into))?;
            }
        }
        Ok(visible_facts(node, text, value))
    }
}

fn visible_facts(
    node: &Node,
    text: Option<String>,
    value: Option<f64>,
) -> Option<Map<String, Value>> {
    // Where a scroll bar is says less than what it scrolls. GTK 4 gives it a
    // nameless part with the same value.
    let unnamed_part = node.role == "generic" && node.name.is_empty() && text.is_none();
    if !node.has_state(STATE_SHOWING) || node.role == "scroll bar" || unnamed_part {
        return None;
    }
    let mut facts = node.facts();
    // Focus moves with every click; it is not a change in content.
    if let Some(states) = facts.get_mut("states").and_then(Value::as_array_mut) {
        states.retain(|state| state != "focused" && state != "active");
        if states.is_empty() {
            facts.remove("states");
        }
    }
    if let Some(text) = text {
        // U+FFFC stands for a child, which is listed on its own.
        let only_children =
            text.contains('\u{fffc}') && text.chars().all(|c| c == '\u{fffc}' || c.is_whitespace());
        if !text.is_empty() && !only_children && node.role != "password text" {
            facts.insert("text".into(), json!(text));
        }
    }
    if let Some(value) = value {
        facts.insert("value".into(), json!(value));
    }
    // Not every toolkit sets the checkable state.
    let checkable = node.has_state(STATE_CHECKABLE)
        || ["check", "radio", "toggle", "switch"]
            .iter()
            .any(|kind| node.role.contains(kind));
    let has_content = !node.name.is_empty()
        || checkable
        || node.has_state(STATE_FOCUSABLE)
        || facts.contains_key("text")
        || facts.contains_key("value");
    has_content.then_some(facts)
}

fn list(entry: &mut Map<String, Value>, kind: &str, mut items: Vec<Value>) {
    if items.is_empty() {
        return;
    }
    if items.len() > MAX_LISTED {
        entry.insert(format!("{kind}_omitted"), json!(items.len() - MAX_LISTED));
        items.truncate(MAX_LISTED);
    }
    entry.insert(kind.into(), Value::Array(items));
}

/// Whether the text only repeats the name, as a label's does. An editable
/// field's name is not its content.
fn repeats_name(facts: &Map<String, Value>) -> bool {
    let editable = facts
        .get("states")
        .and_then(Value::as_array)
        .is_some_and(|states| states.iter().any(|state| state == "editable"));
    !editable && facts.get("text") == facts.get("name")
}

/// Whether an element is a label that shows nothing but its parent's name.
fn repeats_parent(facts: &Map<String, Value>, parent: &str) -> bool {
    facts["role"] == "label"
        && !parent.is_empty()
        && facts["name"] == parent
        && (!facts.contains_key("text") || repeats_name(facts))
}

/// The facts that differ, each as [before, after], after the role and name.
fn difference(old: &Map<String, Value>, new: &Map<String, Value>) -> Option<Value> {
    if old == new {
        return None;
    }
    let mut out = Map::new();
    out.insert("role".into(), new["role"].clone());
    out.insert("name".into(), shortened(new)["name"].clone());
    let only_name = repeats_name(old) && repeats_name(new);
    for key in new.keys().chain(old.keys()) {
        if only_name && key == "text" {
            continue;
        }
        // What it means when a fact is left out.
        let missing = match key.as_str() {
            "enabled" => json!(true),
            "states" => json!([]),
            "value" => Value::Null,
            _ => json!(""),
        };
        let before = old.get(key).unwrap_or(&missing);
        let after = new.get(key).unwrap_or(&missing);
        if before != after {
            let pair = match (before.as_str(), after.as_str()) {
                (Some(before), Some(after)) => json!(changed_part(before, after)),
                _ => json!([before, after]),
            };
            out.insert(key.clone(), pair);
        }
    }
    Some(Value::Object(out))
}

fn shortened(facts: &Map<String, Value>) -> Value {
    let mut out = facts.clone();
    if repeats_name(facts) {
        out.remove("text");
    }
    for value in out.values_mut() {
        if let Some(text) = value.as_str() {
            *value = json!(cut(text.chars(), 0, 0));
        }
    }
    Value::Object(out)
}

/// Both texts, or only the part around the change when they are long.
fn changed_part(old: &str, new: &str) -> [String; 2] {
    let old: Vec<char> = old.chars().collect();
    let new: Vec<char> = new.chars().collect();
    if old.len().max(new.len()) <= MAX_LISTED_TEXT {
        return [old.iter().collect(), new.iter().collect()];
    }
    let same = |pairs: &mut dyn Iterator<Item = (&char, &char)>| {
        pairs.take_while(|(old, new)| old == new).count()
    };
    let start = same(&mut old.iter().zip(&new));
    let shorter = old.len().min(new.len());
    let end = same(&mut old.iter().rev().zip(new.iter().rev())).min(shorter - start);
    [old, new].map(|text| {
        cut(
            text.iter().copied(),
            start.saturating_sub(TEXT_CONTEXT),
            end.saturating_sub(TEXT_CONTEXT),
        )
    })
}

/// The text without `start` characters in front and `end` at the end, at most
/// MAX_LISTED_TEXT long; "…" marks what is left out.
fn cut(text: impl Iterator<Item = char> + Clone, start: usize, end: usize) -> String {
    let length = text.clone().count() - start - end;
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(text.skip(start).take(length.min(MAX_LISTED_TEXT)));
    if end > 0 || length > MAX_LISTED_TEXT {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::{STATE_EDITABLE, STATE_ENABLED, STATE_FOCUSED};
    use super::*;
    use crate::session::host_services::tests::bus;
    use std::time::Instant;

    /// A snapshot of windows, each a title with the id and facts of its elements.
    fn snapshot(windows: &[(&str, &[(&str, Value)])]) -> Snapshot {
        let mut snapshot = Snapshot::default();
        for (index, (title, elements)) in windows.iter().enumerate() {
            let window = ("bus".to_string(), title.to_string());
            snapshot.windows.push((window, title.to_string()));
            for (id, facts) in *elements {
                snapshot.elements.push(Element {
                    key: ("bus".into(), id.to_string()),
                    window: index,
                    facts: facts.as_object().expect("facts are an object").clone(),
                    repeats_parent: false,
                });
            }
        }
        snapshot
    }

    #[test]
    fn visible_facts_leave_out_what_a_user_does_not_see_change() {
        let node = |role: &str, name: &str, bits: &[u32]| {
            let mut states = [0; 2];
            for bit in bits {
                states[(bit / 32) as usize] |= 1 << (bit % 32);
            }
            Node {
                bus: "bus".into(),
                path: "/1".into(),
                name: name.into(),
                role: role.into(),
                description: String::new(),
                accessible_id: None,
                child_count: Ok(0),
                states,
                depth: 1,
            }
        };
        let facts = |node: Node, text: Option<&str>, value| {
            visible_facts(&node, text.map(str::to_string), value).map(Value::Object)
        };
        let shown = [STATE_SHOWING, STATE_ENABLED];
        let field = [STATE_SHOWING, STATE_ENABLED, STATE_FOCUSABLE, STATE_FOCUSED];

        assert_eq!(
            facts(node("menu item", "Quit", &[STATE_ENABLED]), None, None),
            None
        );
        assert_eq!(facts(node("panel", "", &shown), None, None), None);
        assert_eq!(facts(node("scroll bar", "", &shown), None, Some(0.5)), None);
        assert_eq!(facts(node("generic", "", &shown), None, Some(0.5)), None);
        assert_eq!(
            facts(node("text", "", &field), Some("draft"), None),
            Some(json!({"role": "text", "name": "", "states": ["focusable"], "text": "draft"}))
        );
        assert_eq!(
            facts(node("password text", "", &field), Some("secret"), None),
            Some(json!({"role": "password text", "name": "", "states": ["focusable"]}))
        );
        assert_eq!(
            facts(node("label", "Total", &shown), Some("Total"), None),
            Some(json!({"role": "label", "name": "Total", "text": "Total"}))
        );
        let editable = [STATE_SHOWING, STATE_ENABLED, STATE_EDITABLE];
        assert_eq!(
            facts(node("text", "Title", &editable), Some("Title"), None),
            Some(json!({"role": "text", "name": "Title", "states": ["editable"], "text": "Title"}))
        );
        assert_eq!(
            facts(
                node("paragraph", "", &shown),
                Some("\u{fffc} \u{fffc}"),
                None
            ),
            None
        );
        assert_eq!(
            facts(node("paragraph", "", &shown), Some("See \u{fffc}"), None),
            Some(json!({"role": "paragraph", "name": "", "text": "See \u{fffc}"}))
        );
        assert_eq!(
            facts(node("check box", "", &shown), None, None),
            Some(json!({"role": "check box", "name": ""}))
        );
        assert_eq!(
            facts(node("progress bar", "", &shown), None, Some(0.5)),
            Some(json!({"role": "progress bar", "name": "", "value": 0.5}))
        );
    }

    /// An element that calls itself a text box, with the number of its role.
    struct TextBox(u32);

    #[zbus::interface(name = "org.a11y.atspi.Accessible")]
    impl TextBox {
        #[zbus(property)]
        fn name(&self) -> &str {
            if self.0 == 0 {
                "Editor"
            } else if self.0 == 1 {
                "Child"
            } else {
                ""
            }
        }
        #[zbus(property)]
        fn child_count(&self) -> zbus::fdo::Result<i32> {
            if self.0 == 0 {
                return Err(zbus::fdo::Error::Failed("child count unavailable".into()));
            }
            Ok(0)
        }
        fn get_children(
            &self,
            #[zbus(connection)] connection: &zbus::Connection,
        ) -> Vec<(String, zbus::zvariant::OwnedObjectPath)> {
            vec![(
                connection.unique_name().unwrap().to_string(),
                "/child".try_into().unwrap(),
            )]
        }
        fn get_role(&self) -> u32 {
            self.0
        }
        fn get_role_name(&self) -> &str {
            "text box"
        }
        fn get_state(&self) -> Vec<u32> {
            vec![(1 << STATE_SHOWING) | (1 << STATE_ENABLED) | (1 << STATE_FOCUSABLE)]
        }
        fn get_interfaces(&self) -> Vec<&str> {
            vec!["org.a11y.atspi.Text"]
        }
    }

    struct Contents(&'static str);

    #[zbus::interface(name = "org.a11y.atspi.Text")]
    impl Contents {
        #[zbus(property)]
        fn character_count(&self) -> i32 {
            self.0.len() as i32
        }
        fn get_text(&self, _start: i32, _end: i32) -> &str {
            self.0
        }
    }

    // GTK 4.14 calls a Gtk.PasswordEntry a text box.
    #[test]
    fn snapshot_and_tree_reads_on_a_private_accessibility_bus() {
        let dir = std::env::temp_dir().join(format!("agent-workspace-role-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("bus dir");
        let bus = bus(&dir, "bus");
        const PLAIN: u32 = 61; // ATSPI_ROLE_TEXT
        let mut app = zbus::blocking::connection::Builder::address(bus.address.as_str())
            .unwrap()
            .method_timeout(CALL_TIMEOUT);
        for role in [PLAIN, ROLE_PASSWORD_TEXT] {
            for text in ["old", "new", "more"] {
                let path = format!("/{role}/{text}");
                app = app
                    .serve_at(path.clone(), TextBox(role))
                    .and_then(|app| app.serve_at(path, Contents(text)))
                    .unwrap();
            }
        }
        app = app.serve_at("/child", TextBox(1)).unwrap();
        app = app.serve_at("/broken", TextBox(0)).unwrap();
        // The app reads itself through the bus.
        let mut tree = Tree {
            connection: app.build().unwrap(),
            scope: Scope::default(),
            deadline: Instant::now() + WALK_BUDGET,
            toolkit: None,
            roots: Vec::new(),
        };
        // GetAll omits a failed property. A failed retry must not turn a
        // populated window into a leaf and report its children as gone.
        let broken = (
            tree.connection.unique_name().unwrap().to_string(),
            "/broken".to_string(),
        );
        assert_eq!(tree.frame_name(&broken.0, &broken.1).unwrap(), "Editor");
        tree.roots.push(broken.clone());
        let mut names = Vec::new();
        tree.walk(2, 10, |node| {
            names.push(node.name.clone());
            true
        })
        .unwrap();
        assert_eq!(names, ["Editor", "Child"]);
        let result = Snapshot::from_windows(&tree, [Ok(vec![broken])]);
        assert!(
            matches!(result, Err(error) if format!("{error:#}").contains("child count unavailable"))
        );
        // The same accessible may be listed again as a top-level window.
        let window = (
            tree.connection.unique_name().unwrap().to_string(),
            format!("/{PLAIN}/old"),
        );
        // An accessible can disappear between GetInterfaces and Properties.Get.
        let missing = proxy(
            &tree.connection,
            tree.connection.unique_name().unwrap(),
            "/gone",
            "org.a11y.atspi.Text",
        )
        .unwrap();
        assert_eq!(
            present::<i32>(missing.get_property("CharacterCount").map_err(Into::into)).unwrap(),
            None
        );
        let single = Snapshot::from_windows(&tree, [Ok(vec![window.clone()])]).unwrap();
        let twice = Snapshot::from_windows(&tree, [Ok(vec![window.clone(), window])]).unwrap();
        assert_eq!(
            twice.changes_since(&Snapshot::default()),
            single.changes_since(&Snapshot::default())
        );
        assert_eq!(twice.changes_since(&single), json!([]));
        assert_eq!(single.changes_since(&twice), json!([]));
        let field = |role: u32, text: &str| {
            let name = tree.connection.unique_name().unwrap();
            let node = tree.node(name, &format!("/{role}/{text}"), 0).unwrap();
            json!(tree.content(&node, &mut 100).unwrap())
        };
        // One field's text changes, and another field appears with some.
        let changes = |role| {
            snapshot(&[(
                "Login",
                &[("1", field(role, "new")), ("2", field(role, "more"))],
            )])
            .changes_since(&snapshot(&[("Login", &[("1", field(role, "old"))])]))
        };
        assert_eq!(
            changes(PLAIN),
            json!([{
                "window": "Login",
                "appeared": [{"role": "text box", "name": "", "states": ["focusable"], "text": "more"}],
                "changed": [{"role": "text box", "name": "", "text": ["old", "new"]}],
            }])
        );
        assert_eq!(
            changes(ROLE_PASSWORD_TEXT),
            json!([{
                "window": "Login",
                "appeared": [{"role": "text box", "name": "", "states": ["focusable"]}],
            }])
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn only_what_has_gone_is_left_out_of_a_snapshot() {
        let failed = |name: &str| {
            let call = zbus::message::Message::method_call("/", "Get")
                .unwrap()
                .build(&())
                .unwrap();
            let reply = zbus::message::Message::error(&call.header(), name)
                .unwrap()
                .build(&())
                .unwrap();
            present::<()>(Err(zbus::Error::from(reply).into()))
        };
        assert_eq!(present(Ok(1)).unwrap(), Some(1));
        assert_eq!(
            failed("org.freedesktop.DBus.Error.UnknownObject").unwrap(),
            None
        );
        assert_eq!(
            failed("org.freedesktop.DBus.Error.UnknownProperty").unwrap(),
            None
        );
        assert!(failed("org.freedesktop.DBus.Error.Failed").is_err());
        let denied = zbus::Error::from(zbus::fdo::Error::AccessDenied("private".into()));
        assert!(present::<()>(Err(denied.into())).is_err());
        let timeout = std::io::Error::from(std::io::ErrorKind::TimedOut);
        let busy = present::<()>(Err(zbus::Error::from(timeout).into())).unwrap_err();
        assert!(busy.to_string().contains("did not answer"), "{busy}");
    }

    #[test]
    fn changes_name_what_appeared_went_away_and_changed() {
        let before = snapshot(&[(
            "Editor",
            &[
                (
                    "1",
                    json!({"role": "button", "name": "Save", "enabled": false}),
                ),
                ("2", json!({"role": "label", "name": "0 words"})),
                (
                    "3",
                    json!({"role": "label", "name": "Hint", "description": "old"}),
                ),
                ("4", json!({"role": "check box", "name": "Wrap"})),
            ],
        )]);
        let after = snapshot(&[(
            "Editor",
            &[
                ("1", json!({"role": "button", "name": "Save"})),
                ("2", json!({"role": "label", "name": "2 words"})),
                (
                    "4",
                    json!({"role": "check box", "name": "Wrap", "states": ["checked"]}),
                ),
                ("5", json!({"role": "slider", "name": "Zoom", "value": 1.0})),
            ],
        )]);
        assert_eq!(
            after.changes_since(&before),
            json!([{
                "window": "Editor",
                "appeared": [{"role": "slider", "name": "Zoom", "value": 1.0}],
                "gone": [{"role": "label", "name": "Hint"}],
                "changed": [
                    {"role": "button", "name": "Save", "enabled": [false, true]},
                    {"role": "label", "name": ["0 words", "2 words"]},
                    {"role": "check box", "name": "Wrap", "states": [[], ["checked"]]},
                ],
            }])
        );
        assert_eq!(before.changes_since(&before), json!([]));
    }

    #[test]
    fn changes_name_windows_that_opened_and_closed() {
        let ok = || json!({"role": "button", "name": "OK"});
        let before = snapshot(&[("Main", &[("1", ok())]), ("Open file", &[("2", ok())])]);
        let after = snapshot(&[("Main", &[("1", ok())]), ("Save changes?", &[("3", ok())])]);
        assert_eq!(
            after.changes_since(&before),
            json!([
                {"window": "Save changes?", "opened": true, "appeared": [ok()]},
                {"window": "Open file", "closed": true},
            ])
        );
    }

    #[test]
    fn rebuilt_rows_do_not_match_a_duplicate_button_label() {
        let label = || json!({"role":"label", "name":"Open"});
        let mut button = snapshot(&[("Dialog", &[("1", label())])]);
        button.elements[0].repeats_parent = true;
        let row = snapshot(&[("Dialog", &[("2", label())])]);
        assert_eq!(row.changes_since(&button)[0]["appeared"], json!([label()]));
        assert_eq!(button.changes_since(&row)[0]["gone"], json!([label()]));
    }

    #[test]
    fn rows_rebuilt_with_the_same_content_are_not_changes() {
        let row = |name: &str| json!({"role": "label", "name": name});
        let before = snapshot(&[("List", &[("1", row("a")), ("2", row("b"))])]);
        let after = snapshot(&[("List", &[("3", row("a")), ("4", row("b")), ("5", row("b"))])]);
        assert_eq!(
            after.changes_since(&before),
            json!([{"window": "List", "appeared": [row("b")]}])
        );
    }

    #[test]
    fn a_label_that_repeats_its_button_is_listed_only_when_it_stops_or_starts() {
        let button = |name: &str| ("1", json!({"role": "button", "name": name}));
        let label = |name: &str| ("2", json!({"role": "label", "name": name, "text": name}));
        let form = |elements: &[(&str, Value)]| {
            let mut form = snapshot(&[("Form", elements)]);
            if let [button, label] = &mut form.elements[..] {
                let parent = button.facts["name"].as_str().expect("a name is a string");
                label.repeats_parent = repeats_parent(&label.facts, parent);
            }
            form
        };
        let changes = |old: &[_], new: &[_]| form(new).changes_since(&form(old))[0].clone();
        let save = [button("Save"), label("Save")];
        assert_eq!(
            changes(&save, &[button("Open"), label("Open")]),
            json!({"window": "Form", "changed": [{"role": "button", "name": ["Save", "Open"]}]})
        );
        assert_eq!(
            changes(&save, &[button("Save"), label("Saving")]),
            json!({"window": "Form", "changed": [{"role": "label", "name": ["Save", "Saving"]}]})
        );
        assert_eq!(
            changes(&[], &save),
            json!({"window": "Form", "appeared": [{"role": "button", "name": "Save"}]})
        );
        assert_eq!(
            changes(&save, &[]),
            json!({"window": "Form", "gone": [{"role": "button", "name": "Save"}]})
        );
        let log = |text: &str| {
            let label = json!({"role": "label", "name": "Log", "text": text});
            [button("Log"), ("2", label)]
        };
        assert_eq!(
            changes(&log("one"), &log("two")),
            json!({"window": "Form", "changed": [{"role": "label", "name": "Log", "text": ["one", "two"]}]})
        );
    }

    #[test]
    fn text_is_left_out_only_where_it_repeats_the_name() {
        let label = |name: &str, text: &str| json!({"role": "label", "name": name, "text": text});
        let changes = |old: Value, new: Value| {
            snapshot(&[("Form", &[("1", new)])])
                .changes_since(&snapshot(&[("Form", &[("1", old)])]))[0]["changed"][0]
                .clone()
        };
        assert_eq!(
            changes(label("Idle", "Idle"), label("Done", "Done")),
            json!({"role": "label", "name": ["Idle", "Done"]})
        );
        assert_eq!(
            changes(label("Title", "draft"), label("Title", "Title")),
            json!({"role": "label", "name": "Title", "text": ["draft", "Title"]})
        );
        assert_eq!(
            changes(label("Title", "Title"), label("Title", "draft")),
            json!({"role": "label", "name": "Title", "text": ["Title", "draft"]})
        );
        let field =
            json!({"role": "text", "name": "Title", "states": ["editable"], "text": "Title"});
        let after = snapshot(&[(
            "Form",
            &[("1", label("Idle", "Idle")), ("2", field.clone())],
        )]);
        assert_eq!(
            after.changes_since(&snapshot(&[("Form", &[])]))[0]["appeared"],
            json!([{"role": "label", "name": "Idle"}, field])
        );
    }

    #[test]
    fn long_lists_are_counted_and_long_text_is_cut_to_the_change() {
        let labels: Vec<(String, Value)> = (0..MAX_LISTED + 7)
            .map(|index| {
                (
                    index.to_string(),
                    json!({"role": "label", "name": index.to_string()}),
                )
            })
            .collect();
        let labels: Vec<(&str, Value)> = labels.iter().map(|(id, v)| (&**id, v.clone())).collect();
        let changes = snapshot(&[("Log", &labels)]).changes_since(&snapshot(&[("Log", &[])]));
        assert_eq!(
            changes[0]["appeared"].as_array().map(Vec::len),
            Some(MAX_LISTED)
        );
        assert_eq!(changes[0]["appeared_omitted"], 7);

        let long = "x".repeat(MAX_LISTED_TEXT + 1);
        let long = [("1", json!({"role": "label", "name": long}))];
        let gone = snapshot(&[("Log", &[])]).changes_since(&snapshot(&[("Log", &long)]));
        let cut = format!("{}…", "x".repeat(MAX_LISTED_TEXT));
        assert_eq!(gone[0]["gone"], json!([{"role": "label", "name": cut}]));

        let page = "é".repeat(500);
        let [before, after] =
            changed_part(&format!("{page}old{page}"), &format!("{page}new{page}"));
        let context = "é".repeat(TEXT_CONTEXT);
        assert_eq!(before, format!("…{context}old{context}…"));
        assert_eq!(after, format!("…{context}new{context}…"));
        // The repeated text must not be counted from both ends.
        assert_eq!(
            changed_part(&page, &format!("{page}é")),
            [format!("…{context}"), format!("…{context}é")]
        );
    }
}
