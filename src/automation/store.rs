//! Persistent command and workflow storage under the XDG data directory.
//!
//! Layout:
//! `~/.local/share/delve/commands/{built-in,global,projects/<slug>}/*.json`
//! `~/.local/share/delve/workflows/{global,projects/<slug>}/*.json`
//!
//! Writes are atomic (temporary file + rename) and built-in definitions are
//! re-installed from code on every start, so an application update can never
//! leave a stale or user-modified built-in behind.

use crate::automation::model::{
    now_secs, CommandDef, CommandKind, Param, Scope, Workflow, SCHEMA_VERSION,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub fn commands_root() -> PathBuf {
    crate::paths::data_dir().join("commands")
}

pub fn workflows_root() -> PathBuf {
    crate::paths::data_dir().join("workflows")
}

pub fn history_root() -> PathBuf {
    crate::paths::data_dir().join("history")
}

/// A stable, filesystem-safe directory name for a project directory.
pub fn project_slug(project: &Path) -> String {
    let name: String = project
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "root".into())
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    // FNV-1a keeps two projects with the same folder name apart.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in project.to_string_lossy().as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    format!("{}-{:08x}", name.trim_matches('-'), hash as u32)
}

fn scope_dir(root: &Path, scope: Scope, project: Option<&Path>) -> PathBuf {
    match scope {
        Scope::BuiltIn => root.join("built-in"),
        Scope::Global => root.join("global"),
        Scope::Project => match project {
            Some(path) => root.join("projects").join(project_slug(path)),
            None => root.join("projects").join("unassigned"),
        },
    }
}

/// Filenames are derived from the id but restricted to a safe alphabet.
fn file_stem(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(96)
        .collect();
    if cleaned.is_empty() {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in id.as_bytes() {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x1000_0000_01b3);
        }
        format!("id-{hash:016x}")
    } else {
        cleaned
    }
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(value).map_err(|e| format!("Could not encode: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(|e| format!("Could not write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("Could not save {}: {e}", path.display())
    })
}

fn read_dir<T: serde::de::DeserializeOwned>(dir: &Path) -> Vec<T> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<T>(&text) {
                Ok(value) => out.push(value),
                Err(err) => crate::util::log(&format!(
                    "Ignoring invalid definition {}: {err}",
                    path.display()
                )),
            },
            Err(err) => crate::util::log(&format!("Could not read {}: {err}", path.display())),
        }
    }
    out
}

/// Commands and workflows visible for one project (or only global data).
#[derive(Clone, Debug, Default)]
pub struct Library {
    pub commands: Vec<CommandDef>,
    pub workflows: Vec<Workflow>,
}

impl Library {
    pub fn command_map(&self) -> HashMap<String, CommandDef> {
        self.commands
            .iter()
            .map(|command| (command.id.clone(), command.clone()))
            .collect()
    }

    pub fn workflow_map(&self) -> HashMap<String, Workflow> {
        self.workflows
            .iter()
            .map(|flow| (flow.id.clone(), flow.clone()))
            .collect()
    }

    pub fn command(&self, id: &str) -> Option<&CommandDef> {
        self.commands.iter().find(|c| c.id == id)
    }

    pub fn workflow(&self, id: &str) -> Option<&Workflow> {
        self.workflows.iter().find(|w| w.id == id)
    }

    pub fn commands_in(&self, scope: Scope) -> Vec<&CommandDef> {
        let mut list: Vec<&CommandDef> = self.commands.iter().filter(|c| c.scope == scope).collect();
        list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        list
    }

    pub fn workflows_in(&self, scope: Scope) -> Vec<&Workflow> {
        let mut list: Vec<&Workflow> = self.workflows.iter().filter(|w| w.scope == scope).collect();
        list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        list
    }
}

/// Install/refresh built-in commands. Called on every start.
pub fn install_builtins() {
    let dir = commands_root().join("built-in");
    let _ = std::fs::create_dir_all(&dir);
    for command in builtin_commands() {
        let path = dir.join(format!("{}.json", file_stem(&command.id)));
        if let Err(err) = write_json(&path, &command) {
            crate::util::log(&format!("Could not install built-in command: {err}"));
        }
    }
}

pub fn load(project: Option<&Path>) -> Library {
    let mut library = Library::default();
    let command_root = commands_root();
    let workflow_root = workflows_root();
    let mut commands = read_dir::<CommandDef>(&command_root.join("built-in"));
    commands.extend(read_dir::<CommandDef>(&command_root.join("global")));
    if let Some(project) = project {
        commands.extend(read_dir::<CommandDef>(
            &command_root.join("projects").join(project_slug(project)),
        ));
    }
    // Built-ins win over a same-id duplicate, and duplicate ids never appear.
    commands.sort_by_key(|c| match c.scope {
        Scope::BuiltIn => 0,
        Scope::Global => 1,
        Scope::Project => 2,
    });
    let mut seen = std::collections::HashSet::new();
    library.commands = commands
        .into_iter()
        .filter(|c| !c.id.is_empty() && seen.insert(c.id.clone()))
        .collect();

    let mut workflows = read_dir::<Workflow>(&workflow_root.join("global"));
    if let Some(project) = project {
        workflows.extend(read_dir::<Workflow>(
            &workflow_root.join("projects").join(project_slug(project)),
        ));
    }
    workflows.sort_by_key(|w| match w.scope {
        Scope::BuiltIn => 0,
        Scope::Global => 1,
        Scope::Project => 2,
    });
    let mut seen = std::collections::HashSet::new();
    library.workflows = workflows
        .into_iter()
        .filter(|w| !w.id.is_empty() && seen.insert(w.id.clone()))
        .collect();
    library
}

pub fn save_command(command: &CommandDef) -> Result<(), String> {
    if command.scope == Scope::BuiltIn || command.protected {
        return Err("Built-in commands are read-only. Duplicate one to customise it.".into());
    }
    if command.name.trim().is_empty() {
        return Err("Give the command a name.".into());
    }
    let dir = scope_dir(&commands_root(), command.scope, command.project.as_deref());
    write_json(&dir.join(format!("{}.json", file_stem(&command.id))), command)
}

pub fn delete_command(command: &CommandDef) -> Result<(), String> {
    if command.scope == Scope::BuiltIn || command.protected {
        return Err("Built-in commands cannot be deleted.".into());
    }
    let dir = scope_dir(&commands_root(), command.scope, command.project.as_deref());
    let path = dir.join(format!("{}.json", file_stem(&command.id)));
    std::fs::remove_file(&path).map_err(|e| format!("Could not delete {}: {e}", path.display()))
}

pub fn save_workflow(flow: &Workflow) -> Result<(), String> {
    if flow.name.trim().is_empty() {
        return Err("Give the workflow a name.".into());
    }
    let mut copy = flow.clone();
    copy.schema = SCHEMA_VERSION;
    copy.modified = now_secs();
    let dir = scope_dir(&workflows_root(), flow.scope, flow.project.as_deref());
    write_json(&dir.join(format!("{}.json", file_stem(&flow.id))), &copy)
}

pub fn delete_workflow(flow: &Workflow) -> Result<(), String> {
    let dir = scope_dir(&workflows_root(), flow.scope, flow.project.as_deref());
    let path = dir.join(format!("{}.json", file_stem(&flow.id)));
    std::fs::remove_file(&path).map_err(|e| format!("Could not delete {}: {e}", path.display()))
}

/// Import the pre-automation `settings.json` run-command profiles exactly once.
///
/// The old profiles are left untouched so the legacy feature keeps working;
/// each imported id is recorded so repeated starts never duplicate them.
pub fn migrate_legacy_commands(profiles: &[crate::settings::RunCommand]) -> usize {
    let marker = commands_root().join("legacy-imported.json");
    let mut imported: Vec<String> = std::fs::read_to_string(&marker)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let mut count = 0;
    for profile in profiles {
        if profile.effective_steps().is_empty() {
            continue;
        }
        let key = if profile.id.trim().is_empty() {
            format!("legacy-{}", profile.name)
        } else {
            profile.id.clone()
        };
        if imported.iter().any(|id| id == &key) {
            continue;
        }
        let scope = if profile.folder.is_some() {
            Scope::Project
        } else {
            Scope::Global
        };
        let mut command = CommandDef {
            name: if profile.name.trim().is_empty() {
                "Imported command".into()
            } else {
                profile.name.clone()
            },
            description: if profile.description.trim().is_empty() {
                "Imported from Delve’s earlier run-command sets.".into()
            } else {
                profile.description.clone()
            },
            scope,
            project: profile.folder.clone(),
            kind: CommandKind::Shell,
            shell: steps_to_shell(profile),
            env: profile.env.clone(),
            origin: Some(key.clone()),
            ..Default::default()
        };
        command.outputs = vec![Param {
            name: "STDOUT".into(),
            description: "Captured standard output".into(),
            default: String::new(),
        }];
        command.timeout_secs = 0;
        if save_command(&command).is_ok() {
            imported.push(key);
            count += 1;
        }
    }
    if count > 0 || !marker.exists() {
        if let Ok(json) = serde_json::to_string_pretty(&imported) {
            let _ = std::fs::create_dir_all(commands_root());
            let _ = std::fs::write(&marker, json);
        }
    }
    count
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c))
    {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn steps_to_shell(profile: &crate::settings::RunCommand) -> String {
    let mut lines = vec!["set -e".to_string()];
    for step in profile.effective_steps() {
        let mut line = shell_quote(&step.program);
        for arg in &step.args {
            line.push(' ');
            line.push_str(&shell_quote(arg));
        }
        lines.push(line);
    }
    lines.join("\n")
}

/// Built-in command definitions. Ids are fixed UUIDs so workflows can
/// reference them across releases.
pub fn builtin_commands() -> Vec<CommandDef> {
    fn stub(id: &str, name: &str, description: &str, shell: &str) -> CommandDef {
        CommandDef {
            id: id.into(),
            name: name.into(),
            description: description.into(),
            scope: Scope::BuiltIn,
            protected: true,
            kind: CommandKind::Shell,
            shell: shell.into(),
            outputs: vec![Param {
                name: "STDOUT".into(),
                description: "Captured output".into(),
                default: String::new(),
            }],
            ..Default::default()
        }
    }
    vec![
        stub(
            "3f2c1b40-6d1a-4c7e-9a21-1c0d5e7f8a01",
            "Git: working tree status",
            "Short branch and change summary for the current repository.",
            "git status --short --branch",
        ),
        stub(
            "3f2c1b40-6d1a-4c7e-9a21-1c0d5e7f8a02",
            "Git: recent commits",
            "The last 15 commits, one line each.",
            "git log --oneline -n 15",
        ),
        stub(
            "3f2c1b40-6d1a-4c7e-9a21-1c0d5e7f8a03",
            "Disk usage of this folder",
            "Total size of the current directory.",
            "du -sh .",
        ),
        stub(
            "3f2c1b40-6d1a-4c7e-9a21-1c0d5e7f8a04",
            "Find large files",
            "Files over 100 MiB up to two levels deep, largest first.",
            "find . -maxdepth 2 -type f -size +100M -printf '%s\\t%p\\n' | sort -rn | head -20",
        ),
        stub(
            "3f2c1b40-6d1a-4c7e-9a21-1c0d5e7f8a05",
            "Count files by extension",
            "A quick histogram of file extensions in this folder.",
            "find . -maxdepth 1 -type f -printf '%f\\n' | sed 's/.*\\.//' | sort | uniq -c | sort -rn | head -20",
        ),
        CommandDef {
            destructive: true,
            name: "Remove build outputs".into(),
            description:
                "Deletes target/, build/ and dist/ in the current directory. Requires confirmation."
                    .into(),
            shell: "rm -rf ./target ./build ./dist".into(),
            ..stub(
                "3f2c1b40-6d1a-4c7e-9a21-1c0d5e7f8a06",
                "",
                "",
                "",
            )
        },
    ]
}

/// Keep empty/default maps serialisable and tidy on save.
pub fn normalise(mut command: CommandDef) -> CommandDef {
    command.env = command.env.into_iter().filter(|(k, _)| !k.trim().is_empty()).collect();
    command.inputs.retain(|p| !p.name.trim().is_empty());
    command.outputs.retain(|p| !p.name.trim().is_empty());
    command.modified = now_secs();
    if command.created == 0 {
        command.created = command.modified;
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_safe_and_distinct() {
        let a = project_slug(Path::new("/home/me/My Project"));
        let b = project_slug(Path::new("/tmp/My Project"));
        assert!(a.starts_with("My-Project-"));
        assert_ne!(a, b);
        assert!(!a.contains('/'));
    }

    #[test]
    fn legacy_steps_become_shell_instructions() {
        use crate::settings::{RunCommand, RunStep};
        let profile = RunCommand {
            name: "Build".into(),
            steps: vec![
                RunStep { program: "cargo".into(), args: vec!["build".into()], group: 0 },
                RunStep { program: "echo".into(), args: vec!["done".into()], group: 0 },
            ],
            ..Default::default()
        };
        let shell = steps_to_shell(&profile);
        assert_eq!(shell, "set -e\ncargo build\necho done");
    }

    #[test]
    fn quoting_handles_spaces() {
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("plain"), "plain");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn builtins_are_protected_and_unique() {
        let list = builtin_commands();
        let mut ids = std::collections::HashSet::new();
        for command in &list {
            assert!(command.protected);
            assert_eq!(command.scope, Scope::BuiltIn);
            assert!(ids.insert(command.id.clone()));
        }
        assert_eq!(list.len(), 6);
    }
}
