//! Focused legacy text insertion through this workspace's accessibility bus.
//! XWayland's keymap changes are asynchronous; do not claim Unicode delivery
//! from a successful XTEST request alone.
use crate::workspace::WorkspaceStatus;
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use zbus::{
    blocking::{connection::Builder, Proxy},
    zvariant::OwnedObjectPath,
};

type Object = (String, OwnedObjectPath);
type FieldId = (String, OwnedObjectPath);
// Retain only a digest for a rejected edit whose effects could not be
// restored. An identical retry on that field must not add the text again.
static INCOMPLETE_GTK_EDITS: LazyLock<Mutex<HashMap<FieldId, [u8; 32]>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// AtspiRole values from at-spi2-core atspi-constants.h.
const ROLE_PASSWORD_TEXT: u32 = 40;
const ROLE_TEXT: u32 = 61;
const ROLE_ENTRY: u32 = 79;

// Older GtkAccessibleText exposes CaretOffset but cannot set it. Check
// before editing, while preserving the existing selection and its direction.
fn gtk_needs_native_caret(target: &Proxy<'_>, start: i32, end: i32) -> Result<bool> {
    let supported: zbus::Result<bool> = if start == end {
        target.call("SetCaretOffset", &(start,))
    } else {
        let caret: i32 = target.get_property("CaretOffset")?;
        let anchor = if caret == start { end } else { start };
        target.call("SetSelection", &(0i32, anchor, caret))
    };
    match supported {
        Ok(value) => Ok(!value),
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str() == "org.freedesktop.DBus.Error.NotSupported" =>
        {
            Ok(true)
        }
        Err(error) => Err(error).context("check legacy GTK caret support"),
    }
}

struct GtkField<'a, 'bus> {
    target: &'a Proxy<'bus>,
    editable: &'a Proxy<'bus>,
    accessible: &'a Proxy<'bus>,
    runtime: &'a std::path::Path,
    compositor: u32,
    window_id: &'a str,
}

impl GtkField<'_, '_> {
    fn contents(&self) -> Result<String> {
        Ok(self.target.call("GetText", &(0i32, i32::MAX))?)
    }

    fn edit_digest(&self, requested: &str, contents: &str) -> Result<[u8; 32]> {
        let caret: i32 = self.target.get_property("CaretOffset")?;
        let count: i32 = self.target.call("GetNSelections", &())?;
        let mut digest = Sha256::new();
        digest.update(requested.len().to_le_bytes());
        digest.update(requested.as_bytes());
        digest.update(caret.to_le_bytes());
        digest.update(count.to_le_bytes());
        if count == 1 {
            let (a, b): (i32, i32) = self.target.call("GetSelection", &(0i32,))?;
            digest.update(a.to_le_bytes());
            digest.update(b.to_le_bytes());
        }
        digest.update(contents.as_bytes());
        Ok(digest.finalize().into())
    }

    fn check_focus(&self) -> Result<()> {
        let active = super::call(
            self.runtime,
            self.compositor,
            serde_json::json!({"op":"active"}),
        )?;
        let state: Vec<u32> = self.accessible.call("GetState", &())?;
        let required = (1 << 7) | (1 << 12); // Editable and Focused
        if active["id"].as_str() != Some(self.window_id)
            || !state
                .first()
                .is_some_and(|bits| bits & required == required)
        {
            bail!("legacy GTK text field is no longer focused and editable");
        }
        Ok(())
    }

    fn check_edit(
        &self,
        before: &str,
        expected: &str,
        caret: i32,
        delivery: Result<()>,
        wait_for_client: bool,
        mut overwritten: Option<(String, String)>,
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let actual = self.contents()?;
            let actual_caret: i32 = self.target.get_property("CaretOffset")?;
            if actual == expected
                && actual_caret == caret
                && self.target.call::<_, _, i32>("GetNSelections", &())? == 0
            {
                return Ok(());
            }
            // A native character replaces the next logical character in
            // GTK overwrite mode. Put that exact original text back at the
            // caret to preserve the workspace's insertion semantics.
            if let Some((_, missing)) =
                overwritten.take_if(|(state, _)| actual_caret == caret && *state == actual)
            {
                self.check_focus()?;
                let accepted: bool = self.editable.call(
                    "InsertText",
                    &(caret, &missing, i32::try_from(missing.len())?),
                )?;
                if !accepted {
                    bail!("GTK rejected restoration of the overwritten character");
                }
                continue;
            }
            if !wait_for_client || Instant::now() >= deadline {
                if actual != before {
                    bail!("legacy GTK field changed during insertion. Verify its text before retrying (caret {actual_caret}, expected {caret}).");
                }
                delivery?;
                bail!("legacy GTK field did not accept the text");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    // A native GTK input-method commit advances the insertion point even
    // inside a newly formed grapheme. GTK then shifts that position when
    // GtkEditable inserts the preceding run strictly before it.
    fn deliver(
        &self,
        original: &str,
        prefix: &str,
        start: i32,
        suffix: &str,
        text: &str,
    ) -> Result<()> {
        let last = text.chars().next_back().context("empty legacy GTK input")?;
        let run = &text[..text.len() - last.len_utf8()];
        let anchor = format!("{prefix}{last}{suffix}");
        let anchor_caret = start.checked_add(1).context("GTK text offset overflow")?;
        let final_caret = start
            .checked_add(i32::try_from(text.chars().count())?)
            .context("GTK text offset overflow")?;
        let overwritten = if !suffix.is_empty() && original.len() == prefix.len() + suffix.len() {
            // AT-SPI character granularity comes from this field's own Pango
            // layout. Its next legal cursor position can span several scalars.
            let unit: zbus::Result<(String, i32, i32)> =
                self.target.call("GetStringAtOffset", &(start, 0u32));
            if let Some((_, _, to)) = unit
                .ok()
                .filter(|(_, from, to)| *from <= start && *to > start)
            {
                let missing: String = self.target.call("GetText", &(start, to))?;
                suffix
                    .strip_prefix(&missing)
                    .filter(|_| !missing.is_empty())
                    .map(|remaining| (format!("{prefix}{last}{remaining}"), missing.clone()))
            } else {
                None
            }
        } else {
            None
        };
        self.check_focus()?;
        let sent = super::call(self.runtime, self.compositor, serde_json::json!({"op":"gtk-character", "focus":self.window_id, "codepoint":u32::from(last)})).map(|_| ());
        self.check_edit(original, &anchor, anchor_caret, sent, true, overwritten)?;
        if run.is_empty() {
            return Ok(());
        }
        self.check_focus()
            .context("GTK committed the last character. Verify the field before retrying")?;
        let inserted: zbus::Result<bool> = self
            .editable
            .call("InsertText", &(start, run, i32::try_from(run.len())?));
        // GtkEditable handles InsertText before replying. A missing reply
        // still needs observation because the request may have been delivered.
        let wait_for_client = inserted.is_err();
        let sent = match inserted {
            Ok(true) => Ok(()),
            Ok(false) => Err(anyhow::anyhow!("GTK committed the last character and rejected the other characters. Verify the field before retrying.")),
            Err(error) => Err(error).context("GTK committed the last character. Verify the field before retrying"),
        };
        self.check_edit(
            &anchor,
            &format!("{prefix}{text}{suffix}"),
            final_caret,
            sent,
            wait_for_client,
            None,
        )
    }

    // A bounded GtkText may accept just a prefix of the bulk insertion.
    // Remove only the verified characters this call added to the original range.
    fn remove_partial(
        &self,
        prefix: &str,
        suffix: &str,
        start: i32,
        wanted: &str,
        observed: &str,
    ) -> Result<bool> {
        let Some(added) = observed
            .strip_prefix(prefix)
            .and_then(|tail| tail.strip_suffix(suffix))
        else {
            return Ok(false);
        };
        let Some(last) = wanted.chars().next_back() else {
            return Ok(false);
        };
        let Some(run) = added.strip_suffix(last) else {
            return Ok(false);
        };
        if !wanted[..wanted.len() - last.len_utf8()].starts_with(run) {
            return Ok(false);
        }
        let end = start
            .checked_add(i32::try_from(added.chars().count())?)
            .context("GTK text offset overflow")?;
        self.check_focus()?;
        if self.target.get_property::<i32>("CaretOffset")? != end || self.contents()? != observed {
            return Ok(false);
        }
        Ok(self.editable.call("DeleteText", &(start, end))?)
    }

    fn insert(&self, start: i32, end: i32, suffix: &str, text: &str) -> Result<()> {
        let id = (
            self.target.destination().to_string(),
            self.target.path().to_owned().into(),
        );
        let mut incomplete = INCOMPLETE_GTK_EDITS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let original = self.contents()?;
        let original_state = self.edit_digest(text, &original)?;
        if incomplete.get(&id) == Some(&original_state) {
            bail!("This input already changed this GTK field. Inspect or modify the field before repeating it.");
        }
        let prefix: String = self.target.call("GetText", &(0i32, start))?;
        let selected = original
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(suffix))
            .context("legacy GTK field changed before insertion")?;
        let original_caret: i32 = self.target.get_property("CaretOffset")?;
        let Err(error) = self.deliver(&original, &prefix, start, suffix, text) else {
            incomplete.remove(&id);
            return Ok(());
        };
        let mut observed = self
            .contents()
            .context("GTK delivery outcome is unverified. Inspect the field before retrying")?;
        if observed != original
            && self
                .remove_partial(&prefix, suffix, start, text, &observed)
                .unwrap_or(false)
        {
            if start != end && self.contents()? == format!("{prefix}{suffix}") {
                let _ = self.editable.call::<_, _, bool>(
                    "InsertText",
                    &(start, selected, i32::try_from(selected.len())?),
                );
                if prefix.is_empty() && suffix.is_empty() && self.contents()? == original {
                    // GTK can restore a whole-field selection in either direction.
                    let keys = if original_caret == start {
                        ["ctrl+End", "ctrl+shift+Home"]
                    } else {
                        ["ctrl+Home", "ctrl+shift+End"]
                    };
                    for key in keys {
                        if self.check_focus().is_err() {
                            break;
                        }
                        let keys = super::super::input_keys::keysyms(key)?;
                        if super::call(
                            self.runtime,
                            self.compositor,
                            serde_json::json!({"op":"keys","focus":self.window_id,"keys":keys}),
                        )
                        .is_err()
                        {
                            break;
                        }
                    }
                }
            }
            observed = self.contents()?;
            if self.edit_digest(text, &observed)? == original_state {
                bail!("GTK did not accept the complete insertion. The original text, caret and selection were restored.");
            }
        }
        let observed_state = self.edit_digest(text, &observed)?;
        if observed_state != original_state {
            incomplete.insert(id, observed_state);
            if observed == original {
                bail!("GTK restored the original text. Restore the original selection or caret before repeating this input.");
            }
            return Err(error).context(
                "GTK changed the field. The same input is blocked until the field changes",
            );
        }
        Err(error)
    }
}

pub(super) fn insert(
    status: &WorkspaceStatus,
    compositor: u32,
    window_id: &str,
    pid: u32,
    text: &str,
) -> Result<()> {
    let address = fs::read_to_string(status.runtime_dir.join("atspi-address"))?;
    let connection = Builder::address(address.trim())?
        .method_timeout(Duration::from_secs(5))
        .build()?;
    let dbus = zbus::blocking::fdo::DBusProxy::new(&connection)?;
    let root = Proxy::new(
        &connection,
        "org.a11y.atspi.Registry",
        "/org/a11y/atspi/accessible/root",
        "org.a11y.atspi.Accessible",
    )?;
    let apps: Vec<Object> = root.call("GetChildren", &())?;
    if let Ok(mut incomplete) = INCOMPLETE_GTK_EDITS.try_lock() {
        incomplete.retain(|(owner, _), _| apps.iter().any(|(app, _)| app == owner));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    for (owner, path) in apps {
        if dbus
            .get_connection_unix_process_id(owner.as_str().try_into()?)
            .ok()
            != Some(pid)
        {
            continue;
        }
        let application_path = path.clone();
        let mut queue = VecDeque::from([path]);
        let mut visited = HashSet::new();
        while let Some(path) = queue.pop_front() {
            if Instant::now() >= deadline {
                bail!("timed out finding the focused legacy editable field");
            }
            if !visited.insert(path.clone()) {
                continue;
            }
            let accessible = Proxy::new(
                &connection,
                owner.as_str(),
                path.as_str(),
                "org.a11y.atspi.Accessible",
            )?;
            let state: Vec<u32> = accessible.call("GetState", &())?;
            let interfaces: Vec<String> = accessible.call("GetInterfaces", &())?;
            let role: u32 = accessible.call("GetRole", &())?;
            // AT-SPI StateType::Focused is bit12; interface membership is
            // checked separately so read-only text never becomes editable.
            // Role names differ per toolkit (GTK4 says "text box"), so match
            // the AT-SPI role enum: TEXT for GTK and Qt fields, ENTRY for
            // Chromium, Firefox, Electron and search fields. Readback below
            // applies to every role.
            if matches!(role, ROLE_TEXT | ROLE_ENTRY | ROLE_PASSWORD_TEXT)
                && state.first().is_some_and(|s| s & (1 << 12) != 0)
                && ["org.a11y.atspi.EditableText", "org.a11y.atspi.Text"]
                    .iter()
                    .all(|interface| interfaces.iter().any(|s| s == interface))
            {
                if role == ROLE_PASSWORD_TEXT {
                    bail!("legacy password text cannot be verified through accessibility");
                }
                let target = zbus::blocking::proxy::Builder::<Proxy>::new(&connection)
                    .destination(owner.as_str())?
                    .path(path.as_str())?
                    .interface("org.a11y.atspi.Text")?
                    .cache_properties(zbus::proxy::CacheProperties::No)
                    .build()?;
                let editable = Proxy::new(
                    &connection,
                    owner.as_str(),
                    path.as_str(),
                    "org.a11y.atspi.EditableText",
                )?;
                let application = zbus::blocking::proxy::Builder::<Proxy>::new(&connection)
                    .destination(owner.as_str())?
                    .path(application_path.as_str())?
                    .interface("org.a11y.atspi.Application")?
                    .cache_properties(zbus::proxy::CacheProperties::No)
                    .build()?;
                let toolkit: String = application.get_property("ToolkitName")?;
                let utf16_len = i32::try_from(text.encode_utf16().count())?;
                let insert_len = if toolkit == "Qt" {
                    utf16_len
                } else {
                    i32::try_from(text.len())?
                };
                let count: i32 = target
                    .call("GetNSelections", &())
                    .context("legacy GetNSelections")?;
                if !(0..=1).contains(&count) {
                    bail!("legacy text has unsupported multiple selections");
                }
                let (start, end) = if count == 1 {
                    target
                        .call::<_, _, (i32, i32)>("GetSelection", &(0i32,))
                        .context("legacy GetSelection")?
                } else {
                    let caret: i32 = target
                        .get_property("CaretOffset")
                        .context("legacy CaretOffset")?;
                    (caret, caret)
                };
                let (start, end) = (start.min(end), start.max(end));
                if start < 0 || end < start {
                    bail!("legacy text caret/selection is invalid");
                }
                let suffix: String = target
                    .call("GetText", &(end, i32::MAX))
                    .context("legacy suffix readback")?;
                let active = super::call(
                    &status.runtime_dir,
                    compositor,
                    serde_json::json!({"op":"active"}),
                )?;
                let state: Vec<u32> = accessible.call("GetState", &())?;
                if active["id"].as_str() != Some(window_id)
                    || !state.first().is_some_and(|s| s & (1 << 12) != 0)
                {
                    bail!("legacy text focus changed before insertion");
                }
                if toolkit.eq_ignore_ascii_case("gtk")
                    && gtk_needs_native_caret(&target, start, end)?
                {
                    return GtkField {
                        target: &target,
                        editable: &editable,
                        accessible: &accessible,
                        runtime: &status.runtime_dir,
                        compositor,
                        window_id,
                    }
                    .insert(start, end, &suffix, text);
                }
                if end > start {
                    let deleted: bool = editable
                        .call("DeleteText", &(start, end))
                        .context("legacy DeleteText")?;
                    if !deleted {
                        bail!("legacy editable field rejected selection deletion");
                    }
                }
                let inserted: bool = editable
                    .call("InsertText", &(start, text, insert_len))
                    .context("legacy InsertText")?;
                if !inserted {
                    bail!("legacy editable field rejected text insertion");
                }
                let scalar_end = start
                    .checked_add(i32::try_from(text.chars().count())?)
                    .context("text offset overflow")?;
                let utf16_end = start
                    .checked_add(utf16_len)
                    .context("text offset overflow")?;
                let mut last_readback = None;
                loop {
                    let current: i32 = target
                        .get_property("CaretOffset")
                        .context("legacy CaretOffset readback")?;
                    for caret in [current, scalar_end, utf16_end] {
                        if caret < start {
                            continue;
                        }
                        let actual: String = target
                            .call("GetText", &(start, caret))
                            .context("legacy GetText")?;
                        if actual == text {
                            let trailing: String = target
                                .call("GetText", &(caret, i32::MAX))
                                .context("legacy trailing text readback")?;
                            if trailing == suffix {
                                if caret != current {
                                    let moved: bool = target
                                        .call("SetCaretOffset", &(caret,))
                                        .context("legacy SetCaretOffset")?;
                                    if !moved {
                                        bail!(
                                            "legacy field inserted text but rejected caret update"
                                        );
                                    }
                                }
                                return Ok(());
                            }
                        }
                        last_readback = Some((caret, actual));
                    }
                    if Instant::now() >= deadline {
                        bail!("legacy text insertion did not match readback: {last_readback:?}");
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            let children: Vec<Object> = accessible.call("GetChildren", &())?;
            queue.extend(
                children
                    .into_iter()
                    .filter_map(|(bus, path)| (bus == owner).then_some(path)),
            );
        }
    }
    bail!("focused legacy window has no accessible editable text field; Unicode insertion is unavailable")
}
