//! Guides: Claude skills (a SKILL.md plus reference files) served over MCP,
//! for hosts where the user cannot install skills. They are read from
//! AGENT_WORKSPACE_GUIDES, else $XDG_DATA_HOME/agent-workspace-linux/guides
//! (~/.local/share by default), one folder per guide. This project's own
//! skill is built in as the guide "agent-workspace-linux" unless a folder of
//! that name replaces it. Same tools as agent-workspace-windows.
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

pub const GUIDES_ENV: &str = "AGENT_WORKSPACE_GUIDES";
const BUILT_IN_NAME: &str = "agent-workspace-linux";
const BUILT_IN_SKILL: &str = include_str!("../skills/agent-workspace-linux/SKILL.md");
const MAX_GUIDE_FILE_BYTES: u64 = 1024 * 1024;

pub fn dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(GUIDES_ENV).filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir);
    }
    std::env::var_os("XDG_DATA_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("agent-workspace-linux")
        .join("guides")
}

/// A front-matter field of a SKILL.md, such as its description.
fn front_matter(body: &str, key: &str) -> String {
    let Some(rest) = body.strip_prefix("---") else {
        return String::new();
    };
    let head = rest.split("\n---").next().unwrap_or("");
    head.lines()
        .find_map(|line| line.strip_prefix(&format!("{key}:")))
        .map(|value| value.trim().trim_matches('"').to_string())
        .unwrap_or_default()
}

fn files_of(root: &Path, dir: &Path, out: &mut Vec<String>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                files_of(root, &path, out);
            } else if kind.is_file() {
                if let Ok(relative) = path.strip_prefix(root) {
                    out.push(relative.to_string_lossy().to_string());
                }
            }
        }
    }
}

pub fn list_in(dir: &Path) -> Value {
    let mut guides = Vec::new();
    let mut names = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(body) = fs::read_to_string(path.join("SKILL.md")) {
                let mut files = Vec::new();
                files_of(&path, &path, &mut files);
                files.sort();
                let name = entry.file_name().to_string_lossy().to_string();
                names.push(name.clone());
                guides.push(json!({
                    "name": name,
                    "description": front_matter(&body, "description"),
                    "files": files,
                }));
            }
        }
    }
    if !names.iter().any(|name| name == BUILT_IN_NAME) {
        guides.push(json!({
            "name": BUILT_IN_NAME,
            "description": front_matter(BUILT_IN_SKILL, "description"),
            "files": ["SKILL.md"],
            "built_in": true,
        }));
    }
    guides.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    json!({"dir": dir, "guides": guides})
}

pub fn list() -> Value {
    list_in(&dir())
}

/// A guide name or file path inside its folder: relative, no "..".
fn safe_relative(value: &str) -> bool {
    !value.is_empty()
        && !value.contains('\0')
        && Path::new(value)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

pub fn read_in(dir: &Path, name: &str, file: Option<&str>) -> Result<String> {
    let file = file.unwrap_or("SKILL.md");
    if !safe_relative(name) || name.contains('/') || !safe_relative(file) {
        bail!("bad guide name or file: give a name from guide_list and a path inside it");
    }
    let folder = dir.join(name);
    let path = folder.join(file);
    if !path.exists() {
        if name == BUILT_IN_NAME && file == "SKILL.md" {
            return Ok(BUILT_IN_SKILL.to_string());
        }
        bail!("no guide file {name}/{file} (see guide_list)");
    }
    // A symlink must not lead out of the guide's folder.
    let real_folder = folder
        .canonicalize()
        .with_context(|| format!("read guide folder {}", folder.display()))?;
    let real = path
        .canonicalize()
        .with_context(|| format!("read guide file {}", path.display()))?;
    if !real.starts_with(&real_folder) {
        bail!("guide file {name}/{file} points outside its guide folder");
    }
    let meta = fs::metadata(&real)?;
    if !meta.is_file() {
        bail!("{name}/{file} is not a file");
    }
    if meta.len() > MAX_GUIDE_FILE_BYTES {
        bail!("{name}/{file} is larger than {MAX_GUIDE_FILE_BYTES} bytes");
    }
    fs::read_to_string(&real).map_err(|error| anyhow!("read {name}/{file}: {error}"))
}

pub fn read(name: &str, file: Option<&str>) -> Result<String> {
    read_in(&dir(), name, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guides_list_read_and_stay_inside_their_folder() {
        let root = std::env::temp_dir().join(format!("aw-guides-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let guide = root.join("revit");
        fs::create_dir_all(guide.join("references")).unwrap();
        fs::write(
            guide.join("SKILL.md"),
            "---\nname: revit\ndescription: \"Drive Revit\"\n---\nBody",
        )
        .unwrap();
        fs::write(guide.join("references/bulk.md"), "bulk tools").unwrap();
        fs::write(root.join("secret.txt"), "outside").unwrap();
        std::os::unix::fs::symlink(root.join("secret.txt"), guide.join("leak.md")).unwrap();

        let listed = list_in(&root);
        let names: Vec<&str> = listed["guides"]
            .as_array()
            .unwrap()
            .iter()
            .map(|guide| guide["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["agent-workspace-linux", "revit"]);
        assert_eq!(listed["guides"][1]["description"], "Drive Revit");
        assert!(listed["guides"][1]["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|file| file == "references/bulk.md"));

        assert!(read_in(&root, "revit", None).unwrap().ends_with("Body"));
        assert_eq!(
            read_in(&root, "revit", Some("references/bulk.md")).unwrap(),
            "bulk tools"
        );
        assert!(read_in(&root, "agent-workspace-linux", None)
            .unwrap()
            .contains("name: agent-workspace-linux"));
        for (name, file) in [
            ("revit", Some("../secret.txt")),
            ("..", None),
            ("revit", Some("/etc/passwd")),
            ("revit/references", None),
        ] {
            assert!(read_in(&root, name, file).is_err(), "{name} {file:?}");
        }
        assert!(read_in(&root, "revit", Some("leak.md"))
            .unwrap_err()
            .to_string()
            .contains("outside"));
        let _ = fs::remove_dir_all(&root);
    }
}
