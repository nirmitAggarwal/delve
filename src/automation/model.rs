//! Data model for the command library and workflow graphs.
//!
//! Everything here is plain data: it can be serialised to JSON, validated
//! without a display, and executed by the engine without GTK. Node and command
//! identities are opaque stable strings (UUIDv4 format); names and visual
//! positions are never used as identity.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const SCHEMA_VERSION: u32 = 1;

/// Where a command or workflow lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Shipped with Delve. Definitions are never edited in place.
    BuiltIn,
    /// Available everywhere.
    Global,
    /// Available while working inside one project directory.
    Project,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Scope::BuiltIn => "Built-in",
            Scope::Global => "Global",
            Scope::Project => "Project",
        }
    }
}

/// How a command's instructions are executed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandKind {
    /// One or more lines executed by the shell.
    Shell,
    /// A script file on disk.
    Script,
}

/// A named input or output of a command / node.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Param {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub default: String,
}

/// A reusable executable instruction.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandDef {
    pub schema: u32,
    pub id: String,
    pub name: String,
    pub description: String,
    pub scope: Scope,
    /// Project directory for `Scope::Project`.
    pub project: Option<PathBuf>,
    pub kind: CommandKind,
    /// Shell instructions, or the path of the script for `CommandKind::Script`.
    pub shell: String,
    pub script: Option<PathBuf>,
    pub working_dir: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub inputs: Vec<Param>,
    pub outputs: Vec<Param>,
    /// 0 disables the timeout.
    pub timeout_secs: u64,
    pub created: u64,
    pub modified: u64,
    /// Stable key of the built-in definition this command was copied from.
    pub origin: Option<String>,
    /// Built-in commands are installed from code and cannot be edited.
    pub protected: bool,
    /// Clearly destructive instructions. The UI asks before running these.
    pub destructive: bool,
}

impl Default for CommandDef {
    fn default() -> Self {
        let now = now_secs();
        CommandDef {
            schema: SCHEMA_VERSION,
            id: new_id(),
            name: String::new(),
            description: String::new(),
            scope: Scope::Global,
            project: None,
            kind: CommandKind::Shell,
            shell: String::new(),
            script: None,
            working_dir: None,
            env: BTreeMap::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            timeout_secs: 0,
            created: now,
            modified: now,
            origin: None,
            protected: false,
            destructive: false,
        }
    }
}

impl CommandDef {
    /// The single instruction line shown in lists.
    pub fn summary(&self) -> String {
        match self.kind {
            CommandKind::Script => self
                .script
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "No script selected".into()),
            CommandKind::Shell => self
                .shell
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("No instructions")
                .trim()
                .to_string(),
        }
    }

    pub fn timeout(&self) -> Option<std::time::Duration> {
        (self.timeout_secs > 0).then(|| std::time::Duration::from_secs(self.timeout_secs))
    }
}

/// Which node kinds the engine can execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    /// Runs a saved command from the library.
    Command,
    /// Runs shell instructions stored on the node.
    Shell,
    /// Runs a script file.
    Script,
    /// Runs another workflow as a component.
    Subworkflow,
    /// Waits for a duration.
    Delay,
    /// Evaluates a shell test; success/failure selects the branch.
    Condition,
}

impl NodeKind {
    pub fn label(self) -> &'static str {
        match self {
            NodeKind::Command => "Command",
            NodeKind::Shell => "Shell",
            NodeKind::Script => "Script",
            NodeKind::Subworkflow => "Subworkflow",
            NodeKind::Delay => "Delay",
            NodeKind::Condition => "Condition",
        }
    }
    pub fn icon(self) -> &'static str {
        match self {
            NodeKind::Command => "system-run-symbolic",
            NodeKind::Shell => "utilities-terminal-symbolic",
            NodeKind::Script => "text-x-script-symbolic",
            NodeKind::Subworkflow => "network-workgroup-symbolic",
            NodeKind::Delay => "alarm-symbolic",
            NodeKind::Condition => "dialog-question-symbolic",
        }
    }
    pub fn all() -> [NodeKind; 6] {
        [
            NodeKind::Command,
            NodeKind::Shell,
            NodeKind::Script,
            NodeKind::Subworkflow,
            NodeKind::Delay,
            NodeKind::Condition,
        ]
    }
}

/// What happens to the rest of the run when a node fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailurePolicy {
    /// Stop scheduling; running tasks are cancelled.
    StopWorkflow,
    /// Keep independent branches going; dependents are skipped (default).
    Continue,
    /// Treat the failure as satisfied so dependents still run.
    Ignore,
}

impl Default for FailurePolicy {
    fn default() -> Self {
        FailurePolicy::Continue
    }
}

impl FailurePolicy {
    pub fn label(self) -> &'static str {
        match self {
            FailurePolicy::StopWorkflow => "Stop the whole workflow",
            FailurePolicy::Continue => "Continue other branches",
            FailurePolicy::Ignore => "Ignore and run dependents",
        }
    }
    pub fn all() -> [FailurePolicy; 3] {
        [
            FailurePolicy::Continue,
            FailurePolicy::StopWorkflow,
            FailurePolicy::Ignore,
        ]
    }
}

/// When an edge carries a dependency.
///
/// `Always` means "source must succeed". `OnFailure` lets a failed node feed a
/// recovery branch, and is what makes a `Condition` node branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeWhen {
    Always,
    OnSuccess,
    OnFailure,
}

impl Default for EdgeWhen {
    fn default() -> Self {
        EdgeWhen::Always
    }
}

impl EdgeWhen {
    pub fn label(self) -> &'static str {
        match self {
            EdgeWhen::Always => "On success",
            EdgeWhen::OnSuccess => "On success",
            EdgeWhen::OnFailure => "On failure",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Edge {
    pub id: String,
    pub from: String,
    pub to: String,
    pub when: EdgeWhen,
}

impl Default for Edge {
    fn default() -> Self {
        Edge {
            id: new_id(),
            from: String::new(),
            to: String::new(),
            when: EdgeWhen::Always,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Node {
    pub id: String,
    pub name: String,
    pub description: String,
    pub kind: NodeKind,
    /// Library command for `NodeKind::Command`.
    pub command_id: Option<String>,
    /// Instructions for `NodeKind::Shell`, test command for `Condition`.
    pub shell: String,
    /// Script file for `NodeKind::Script`.
    pub script: Option<PathBuf>,
    /// Referenced workflow for `NodeKind::Subworkflow`.
    pub workflow_id: Option<String>,
    pub delay_ms: u64,
    pub working_dir: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    /// Extra variables substituted into this node's instructions.
    pub inputs: BTreeMap<String, String>,
    /// Names parsed from `NAME=VALUE` lines on stdout.
    pub outputs: Vec<String>,
    pub timeout_secs: u64,
    pub failure: FailurePolicy,
    /// Visual position only. Never affects execution order.
    pub layout: (f64, f64),
}

impl Default for Node {
    fn default() -> Self {
        Node {
            id: new_id(),
            name: String::new(),
            description: String::new(),
            kind: NodeKind::Command,
            command_id: None,
            shell: String::new(),
            script: None,
            workflow_id: None,
            delay_ms: 1000,
            working_dir: None,
            env: BTreeMap::new(),
            inputs: BTreeMap::new(),
            outputs: Vec::new(),
            timeout_secs: 0,
            failure: FailurePolicy::Continue,
            layout: (0.0, 0.0),
        }
    }
}

impl Node {
    pub fn timeout(&self) -> Option<std::time::Duration> {
        (self.timeout_secs > 0).then(|| std::time::Duration::from_secs(self.timeout_secs))
    }

}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Workflow {
    pub schema: u32,
    pub id: String,
    pub name: String,
    pub description: String,
    pub scope: Scope,
    pub project: Option<PathBuf>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub variables: BTreeMap<String, String>,
    /// Upper bound on simultaneous processes. At least 1.
    pub max_concurrency: usize,
    pub created: u64,
    pub modified: u64,
}

impl Default for Workflow {
    fn default() -> Self {
        let now = now_secs();
        Workflow {
            schema: SCHEMA_VERSION,
            id: new_id(),
            name: String::new(),
            description: String::new(),
            scope: Scope::Global,
            project: None,
            nodes: Vec::new(),
            edges: Vec::new(),
            variables: BTreeMap::new(),
            max_concurrency: 4,
            created: now,
            modified: now,
        }
    }
}

impl Workflow {
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn node_mut(&mut self, id: &str) -> Option<&mut Node> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    /// Remove a node and every edge that touched it.
    pub fn remove_node(&mut self, id: &str) {
        self.nodes.retain(|n| n.id != id);
        self.edges.retain(|e| e.from != id && e.to != id);
    }

    pub fn add_edge(&mut self, from: &str, to: &str, when: EdgeWhen) -> Option<&Edge> {
        if from == to
            || self.edges.iter().any(|e| e.from == from && e.to == to && e.when == when)
            || self.node(from).is_none()
            || self.node(to).is_none()
        {
            return None;
        }
        self.edges.push(Edge {
            id: new_id(),
            from: from.to_string(),
            to: to.to_string(),
            when,
        });
        self.edges.last()
    }

    pub fn remove_edge(&mut self, id: &str) {
        self.edges.retain(|e| e.id != id);
    }

    /// Number the nodes for display: 1, 1.A, 1.A.1 … derived from the graph,
    /// never stored.
    pub fn display_labels(&self) -> BTreeMap<String, String> {
        crate::automation::graph::display_labels(self)
    }
}

/// A random RFC-4122-shaped identifier. Uses the OS entropy source and falls
/// back to a monotonic time/pid mixture so ids stay unique without a crate.
pub fn new_id() -> String {
    let mut bytes = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut file| {
            use std::io::Read;
            file.read_exact(&mut bytes)
        })
        .is_ok();
    if !filled {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id() as u128;
        let mixed = nanos.rotate_left(17) ^ pid.rotate_left(41) ^ 0x9e37_79b9_7f4a_7c15;
        bytes[..16].copy_from_slice(&mixed.to_le_bytes());
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_uuid_shaped() {
        let a = new_id();
        let b = new_id();
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(a.as_bytes()[8], b'-');
        assert_eq!(a.as_bytes()[13], b'-');
    }

    #[test]
    fn removing_a_node_removes_its_edges() {
        let mut flow = Workflow::default();
        let a = Node { name: "a".into(), ..Default::default() };
        let b = Node { name: "b".into(), ..Default::default() };
        let (aid, bid) = (a.id.clone(), b.id.clone());
        flow.nodes.push(a);
        flow.nodes.push(b);
        assert!(flow.add_edge(&aid, &bid, EdgeWhen::Always).is_some());
        flow.remove_node(&aid);
        assert!(flow.edges.is_empty());
    }

    #[test]
    fn workflow_json_round_trips() {
        let mut flow = Workflow { name: "Round trip".into(), ..Default::default() };
        let mut node = Node {
            name: "build".into(),
            kind: NodeKind::Shell,
            shell: "echo hi".into(),
            timeout_secs: 30,
            failure: FailurePolicy::StopWorkflow,
            ..Default::default()
        };
        node.layout = (12.5, 40.0);
        let id = node.id.clone();
        flow.nodes.push(node);
        flow.edges.push(Edge {
            id: new_id(),
            from: id.clone(),
            to: id.clone(),
            when: EdgeWhen::OnFailure,
        });
        let json = serde_json::to_string(&flow).unwrap();
        let back: Workflow = serde_json::from_str(&json).unwrap();
        assert_eq!(back.id, flow.id);
        assert_eq!(back.nodes[0].id, id);
        assert_eq!(back.nodes[0].layout, (12.5, 40.0));
        assert_eq!(back.nodes[0].failure, FailurePolicy::StopWorkflow);
        assert_eq!(back.edges[0].when, EdgeWhen::OnFailure);
    }

    #[test]
    fn old_command_json_uses_defaults() {
        let parsed: CommandDef = serde_json::from_str(
            r#"{"id":"x","name":"Old","shell":"true","scope":"global"}"#,
        )
        .unwrap();
        assert_eq!(parsed.kind, CommandKind::Shell);
        assert!(!parsed.destructive);
        assert_eq!(parsed.timeout_secs, 0);
    }

    #[test]
    fn duplicate_edges_are_rejected() {
        let mut flow = Workflow::default();
        let a = Node::default();
        let b = Node::default();
        let (aid, bid) = (a.id.clone(), b.id.clone());
        flow.nodes.push(a);
        flow.nodes.push(b);
        assert!(flow.add_edge(&aid, &bid, EdgeWhen::Always).is_some());
        assert!(flow.add_edge(&aid, &bid, EdgeWhen::Always).is_none());
        assert!(flow.add_edge(&aid, &aid, EdgeWhen::Always).is_none());
    }
}
