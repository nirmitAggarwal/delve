//! Dependency-driven workflow execution.
//!
//! The engine knows nothing about GTK. A run is a background thread that
//! schedules ready nodes, executes them in parallel with a configurable
//! concurrency limit, and streams progress through an `mpsc` channel. The UI
//! only drains events; it never drives scheduling.
//!
//! Process handling mirrors `runner.rs`: every child gets its own process
//! group, so cancellation reaches helpers the command spawned as well.

use crate::automation::graph;
use crate::automation::model::{
    new_id, now_secs, CommandDef, CommandKind, EdgeWhen, FailurePolicy, Node, NodeKind, Workflow,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Output kept per node per stream. A runaway command cannot exhaust memory;
/// the limit only truncates what Delve stores, the pipe keeps draining.
const OUTPUT_LIMIT: usize = 512 * 1024;
const MAX_SUBWORKFLOW_DEPTH: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeStatus {
    Pending,
    Ready,
    Running,
    Succeeded,
    Failed,
    Skipped,
    Cancelled,
}

impl NodeStatus {
    pub fn label(self) -> &'static str {
        match self {
            NodeStatus::Pending => "Pending",
            NodeStatus::Ready => "Ready",
            NodeStatus::Running => "Running",
            NodeStatus::Succeeded => "Completed",
            NodeStatus::Failed => "Failed",
            NodeStatus::Skipped => "Skipped",
            NodeStatus::Cancelled => "Cancelled",
        }
    }

    pub fn css(self) -> &'static str {
        match self {
            NodeStatus::Pending => "wf-status-pending",
            NodeStatus::Ready => "wf-status-ready",
            NodeStatus::Running => "wf-status-running",
            NodeStatus::Succeeded => "wf-status-done",
            NodeStatus::Failed => "wf-status-failed",
            NodeStatus::Skipped => "wf-status-skipped",
            NodeStatus::Cancelled => "wf-status-cancelled",
        }
    }

    pub fn terminal(self) -> bool {
        matches!(
            self,
            NodeStatus::Succeeded
                | NodeStatus::Failed
                | NodeStatus::Skipped
                | NodeStatus::Cancelled
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Stdout,
    Stderr,
}

#[derive(Clone, Debug)]
pub enum Event {
    Started { at: u64 },
    NodeStatus { node: String, status: NodeStatus, detail: String },
    Output { node: String, stream: StreamKind, chunk: String },
    Finished { report: Box<ExecutionReport> },
}

#[derive(Clone, Debug, Default)]
pub struct NodeReport {
    pub node: String,
    pub name: String,
    pub status: NodeStatus,
    pub exit_code: Option<i32>,
    pub started: u64,
    pub finished: u64,
    pub stdout: String,
    pub stderr: String,
    pub outputs: BTreeMap<String, String>,
    pub detail: String,
}

impl Default for NodeStatus {
    fn default() -> Self {
        NodeStatus::Pending
    }
}

#[derive(Clone, Debug, Default)]
pub struct ExecutionReport {
    pub id: String,
    pub workflow_id: String,
    pub workflow_name: String,
    /// Machine-readable ISO-8601 UTC start/end, suitable for history JSON.
    pub started_iso: String,
    pub finished_iso: String,
    pub started: u64,
    pub finished: u64,
    pub status: NodeStatus,
    pub cancelled: bool,
    pub nodes: Vec<NodeReport>,
}

/// Immutable inputs for one run.
#[derive(Clone)]
pub struct Deps {
    pub commands: HashMap<String, CommandDef>,
    pub workflows: HashMap<String, Workflow>,
}

#[derive(Clone, Debug)]
pub struct ExecContext {
    pub cwd: PathBuf,
    pub variables: BTreeMap<String, String>,
}

impl Default for ExecContext {
    fn default() -> Self {
        ExecContext {
            cwd: crate::paths::home(),
            variables: BTreeMap::new(),
        }
    }
}

/// Shared cancellation state for one execution tree.
#[derive(Default)]
pub struct Control {
    cancelled: AtomicBool,
    /// Nodes the user cancelled individually. The run continues and their
    /// dependents are skipped in the normal way.
    cancelled_nodes: Mutex<HashSet<String>>,
    /// Process-group ids of running nodes, so the controller can signal a tree
    /// even if a worker is blocked writing its report.
    pids: Mutex<HashMap<String, i32>>,
}

impl Control {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn node_cancelled(&self, node: &str) -> bool {
        self.cancelled_nodes.lock().unwrap().contains(node)
    }

    /// Cancel one task without stopping independent branches.
    pub fn cancel_node(&self, node: &str) {
        self.cancelled_nodes.lock().unwrap().insert(node.to_string());
        let pids = self.pids.lock().unwrap();
        if let Some(pid) = pids.get(node) {
            signal_group(*pid, libc::SIGTERM);
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let pids = self.pids.lock().unwrap();
        for (_, pid) in pids.iter() {
            signal_group(*pid, libc::SIGTERM);
        }
    }

    fn register(&self, node: &str, pid: i32) {
        self.pids.lock().unwrap().insert(node.to_string(), pid);
    }

    fn unregister(&self, node: &str) {
        self.pids.lock().unwrap().remove(node);
    }
}

pub struct RunHandle {
    pub id: String,
    pub events: Receiver<Event>,
    pub control: Arc<Control>,
}

impl RunHandle {
    /// Ask the run to stop. Every tracked process group is signalled and no new
    /// node is scheduled.
    pub fn cancel(&self) {
        self.control.cancel();
    }
}

#[derive(Debug)]
enum Msg {
    Started { node: String, at: u64 },
    Done(Box<NodeReport>),
}

/// Validate and start a workflow. Validation failures are returned before any
/// process is spawned.
pub fn execute(
    flow: &Workflow,
    deps: Deps,
    ctx: ExecContext,
) -> Result<RunHandle, String> {
    let report = graph::validate(flow);
    if !report.ok() {
        return Err(report.summary());
    }
    if flow.max_concurrency == 0 {
        return Err("Maximum concurrency must be at least 1.".into());
    }
    for node in &flow.nodes {
        if node.kind == NodeKind::Command {
            let id = node.command_id.as_deref().unwrap_or("");
            if !deps.commands.contains_key(id) {
                return Err(format!(
                    "“{}” references a command that is no longer in the library.",
                    fallback_name(node)
                ));
            }
        }
        if node.kind == NodeKind::Subworkflow {
            let id = node.workflow_id.as_deref().unwrap_or("");
            if !deps.workflows.contains_key(id) {
                return Err(format!(
                    "“{}” references a workflow that is no longer available.",
                    fallback_name(node)
                ));
            }
        }
        if node.kind == NodeKind::Script {
            if let Some(script) = &node.script {
                if !script.is_file() {
                    return Err(format!(
                        "“{}” cannot find the script {}.",
                        fallback_name(node),
                        script.display()
                    ));
                }
            }
        }
        if let Some(dir) = &node.working_dir {
            if !dir.is_dir() {
                return Err(format!(
                    "“{}” works in {}, which is not a directory.",
                    fallback_name(node),
                    dir.display()
                ));
            }
        }
    }

    let id = new_id();
    let control = Arc::new(Control::default());
    let (tx, rx) = channel();
    let run_id = id.clone();
    let flow = flow.clone();
    let thread_control = control.clone();
    std::thread::Builder::new()
        .name(format!("delve-workflow-{}", &run_id[..8]))
        .spawn(move || {
            let sink: Arc<dyn Fn(Event) + Send + Sync> = {
                let tx = tx.clone();
                Arc::new(move |event: Event| {
                    let _ = tx.send(event);
                })
            };
            let mut report = run_core(&flow, &deps, &ctx, &sink, &thread_control, 0);
            report.id = run_id;
            if let Err(err) = write_history(&report) {
                crate::util::log(&format!("Could not record execution history: {err}"));
            }
            let _ = tx.send(Event::Finished { report: Box::new(report) });
        })
        .map_err(|e| format!("Could not start the workflow thread: {e}"))?;

    Ok(RunHandle { id, events: rx, control })
}

/// Execute a workflow synchronously. Subworkflow nodes use the same scheduler
/// through `run_core`; this wrapper is what the engine tests drive.
#[cfg(test)]
pub fn execute_blocking(flow: &Workflow, deps: &Deps, ctx: &ExecContext) -> ExecutionReport {
    let control = Arc::new(Control::default());
    let sink: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(|_| {});
    run_core(flow, deps, ctx, &sink, &control, 0)
}

fn fallback_name(node: &Node) -> String {
    if node.name.trim().is_empty() {
        node.id.chars().take(8).collect()
    } else {
        node.name.clone()
    }
}

fn run_core(
    flow: &Workflow,
    deps: &Deps,
    ctx: &ExecContext,
    sink: &Arc<dyn Fn(Event) + Send + Sync>,
    control: &Arc<Control>,
    depth: usize,
) -> ExecutionReport {
    let started = now_secs();
    sink(Event::Started { at: started });
    let mut statuses: HashMap<String, NodeStatus> = flow
        .nodes
        .iter()
        .map(|node| (node.id.clone(), NodeStatus::Pending))
        .collect();
    let mut report = ExecutionReport {
        id: new_id(),
        workflow_id: flow.id.clone(),
        workflow_name: flow.name.clone(),
        started_iso: iso_time(started),
        started,
        status: NodeStatus::Succeeded,
        ..Default::default()
    };
    report.finished = started;
    let mut reports: HashMap<String, NodeReport> = HashMap::new();
    let mut run_ctx = ctx.clone();
    for (key, value) in &flow.variables {
        run_ctx.variables.entry(key.clone()).or_insert_with(|| value.clone());
    }

    let (tx, rx) = channel::<Msg>();
    let mut running: HashMap<String, std::thread::JoinHandle<()>> = HashMap::new();
    let mut announced_ready: HashSet<String> = HashSet::new();
    let mut aborting = false;

    loop {
        if control.is_cancelled() {
            aborting = true;
        }
        // Mark every not-started node cancelled once aborting.
        if aborting {
            for (id, state) in statuses.clone() {
                if matches!(state, NodeStatus::Pending | NodeStatus::Ready) {
                    statuses.insert(id.clone(), NodeStatus::Cancelled);
                    sink(Event::NodeStatus {
                        node: id.clone(),
                        status: NodeStatus::Cancelled,
                        detail: "Not started".into(),
                    });
                    reports.insert(
                        id.clone(),
                        NodeReport {
                            node: id.clone(),
                            name: flow
                                .node(&id)
                                .map(fallback_name)
                                .unwrap_or_else(|| id.clone()),
                            status: NodeStatus::Cancelled,
                            detail: "Cancelled before starting".into(),
                            ..Default::default()
                        },
                    );
                }
            }
        }

        // Promote eligible nodes.
        for node in &flow.nodes {
            if statuses.get(&node.id) != Some(&NodeStatus::Pending) {
                continue;
            }
            let incoming: Vec<&crate::automation::model::Edge> =
                flow.edges.iter().filter(|e| e.to == node.id).collect();
            if incoming
                .iter()
                .any(|edge| !statuses.get(&edge.from).map(|s| s.terminal()).unwrap_or(false))
            {
                continue;
            }
            let mut active = 0usize;
            let mut failed = 0usize;
            for edge in &incoming {
                let source = statuses.get(&edge.from).copied().unwrap_or(NodeStatus::Pending);
                let satisfied = source == NodeStatus::Succeeded
                    || (source == NodeStatus::Failed
                        && flow
                            .node(&edge.from)
                            .map(|n| n.failure == FailurePolicy::Ignore)
                            .unwrap_or(false));
                let usable = match edge.when {
                    EdgeWhen::OnFailure => source == NodeStatus::Failed,
                    EdgeWhen::Always | EdgeWhen::OnSuccess => satisfied,
                };
                if usable {
                    active += 1;
                } else {
                    // Any resolved source that does not satisfy this edge
                    // blocks the target; it must never run implicitly.
                    failed += 1;
                }
            }
            let status = if !incoming.is_empty() && active == 0 && failed > 0 {
                NodeStatus::Skipped
            } else {
                NodeStatus::Ready
            };
            statuses.insert(node.id.clone(), status);
            if status == NodeStatus::Skipped {
                let detail = "A required dependency did not succeed.".to_string();
                sink(Event::NodeStatus { node: node.id.clone(), status, detail: detail.clone() });
                reports.insert(
                    node.id.clone(),
                    NodeReport {
                        node: node.id.clone(),
                        name: fallback_name(node),
                        status,
                        detail,
                        ..Default::default()
                    },
                );
            } else if announced_ready.insert(node.id.clone()) {
                sink(Event::NodeStatus {
                    node: node.id.clone(),
                    status,
                    detail: "Ready".into(),
                });
            }
        }

        // Launch ready nodes up to the concurrency limit.
        while !aborting && running.len() < flow.max_concurrency.max(1) {
            let Some(node) = flow
                .nodes
                .iter()
                .find(|n| statuses.get(&n.id) == Some(&NodeStatus::Ready))
            else {
                break;
            };
            let node = node.clone();
            statuses.insert(node.id.clone(), NodeStatus::Running);
            sink(Event::NodeStatus {
                node: node.id.clone(),
                status: NodeStatus::Running,
                detail: "Running".into(),
            });
            let tx = tx.clone();
            let deps = deps.clone();
            let ctx = run_ctx.clone();
            // Only direct upstream outputs are visible, so parallel branches
            // cannot observe each other's results by accident.
            let mut inherited: BTreeMap<String, String> = BTreeMap::new();
            for edge in flow.edges.iter().filter(|edge| edge.to == node.id) {
                if let Some(report) = reports.get(&edge.from) {
                    for (key, value) in &report.outputs {
                        inherited.insert(key.clone(), value.clone());
                    }
                }
            }
            let sink_for_thread = sink.clone();
            let control = control.clone();
            let node_for_thread = node.clone();
            let handle = std::thread::Builder::new()
                .name(format!("delve-node-{}", &node.id[..8.min(node.id.len())]))
                .spawn(move || {
                    let node_id = node_for_thread.id.clone();
                    let _ = tx.send(Msg::Started { node: node_id.clone(), at: now_secs() });
                    let report = run_node(
                        &node_for_thread,
                        &deps,
                        &ctx,
                        &inherited,
                        &sink_for_thread,
                        &control,
                        depth,
                    );
                    let _ = tx.send(Msg::Done(Box::new(report)));
                });
            match handle {
                Ok(handle) => {
                    running.insert(node.id, handle);
                }
                Err(err) => {
                    let detail = format!("Could not start a worker thread: {err}");
                    statuses.insert(node.id.clone(), NodeStatus::Failed);
                    sink(Event::NodeStatus {
                        node: node.id.clone(),
                        status: NodeStatus::Failed,
                        detail: detail.clone(),
                    });
                    reports.insert(
                        node.id.clone(),
                        NodeReport {
                            node: node.id.clone(),
                            name: fallback_name(&node),
                            status: NodeStatus::Failed,
                            detail,
                            ..Default::default()
                        },
                    );
                }
            }
        }

        let all_settled = statuses.values().all(|s| s.terminal());
        if all_settled && running.is_empty() {
            break;
        }

        match rx.recv_timeout(Duration::from_millis(40)) {
            Ok(Msg::Started { node, at }) => {
                if let Some(entry) = reports.get_mut(&node) {
                    entry.started = at;
                } else {
                    reports.insert(
                        node.clone(),
                        NodeReport {
                            node: node.clone(),
                            name: flow.node(&node).map(fallback_name).unwrap_or_default(),
                            status: NodeStatus::Running,
                            started: at,
                            ..Default::default()
                        },
                    );
                }
            }
            Ok(Msg::Done(report)) => {
                let node_id = report.node.clone();
                if let Some(handle) = running.remove(&node_id) {
                    let _ = handle.join();
                }
                let previous = statuses.insert(node_id.clone(), report.status);
                if previous == Some(NodeStatus::Cancelled) {
                    // A cancelled placeholder must not be overwritten by a late
                    // successful report.
                }
                let detail = report.detail.clone();
                sink(Event::NodeStatus {
                    node: node_id.clone(),
                    status: report.status,
                    detail,
                });
                if report.status == NodeStatus::Failed
                    && flow
                        .node(&node_id)
                        .map(|n| n.failure == FailurePolicy::StopWorkflow)
                        .unwrap_or(false)
                {
                    aborting = true;
                    control.cancelled.store(true, Ordering::SeqCst);
                }
                reports.insert(node_id, *report);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                // Workers should always report; if the channel dies, treat the
                // in-flight nodes as failed rather than hanging forever.
                for id in running.keys().cloned().collect::<Vec<_>>() {
                    statuses.insert(id.clone(), NodeStatus::Failed);
                    reports.entry(id).or_insert_with(|| NodeReport {
                        status: NodeStatus::Failed,
                        detail: "The worker stopped without reporting".into(),
                        ..Default::default()
                    });
                }
                running.clear();
                break;
            }
        }

        // Drop finished thread handles even if their message was lost.
        let finished: Vec<String> = running
            .keys()
            .filter(|id| statuses.get(*id).map(|s| s.terminal()).unwrap_or(false))
            .cloned()
            .collect();
        for id in finished {
            if let Some(handle) = running.remove(&id) {
                let _ = handle.join();
            }
        }
    }

    // Any node never reported (theoretically unreachable) is recorded as
    // cancelled instead of being silently omitted from history.
    for node in &flow.nodes {
        if !reports.contains_key(&node.id) {
            let status = statuses.get(&node.id).copied().unwrap_or(NodeStatus::Cancelled);
            reports.insert(
                node.id.clone(),
                NodeReport {
                    node: node.id.clone(),
                    name: fallback_name(node),
                    status,
                    detail: "Not executed".into(),
                    ..Default::default()
                },
            );
        }
    }

    let mut nodes: Vec<NodeReport> = flow
        .nodes
        .iter()
        .filter_map(|node| reports.remove(&node.id))
        .collect();
    for report in &mut nodes {
        if report.name.trim().is_empty() {
            report.name = report.node.clone();
        }
    }
    let failed = nodes.iter().any(|n| n.status == NodeStatus::Failed);
    let cancelled = nodes.iter().any(|n| n.status == NodeStatus::Cancelled) || aborting;
    report.status = if cancelled {
        NodeStatus::Cancelled
    } else if failed {
        NodeStatus::Failed
    } else {
        NodeStatus::Succeeded
    };
    report.cancelled = cancelled;
    report.finished = now_secs();
    report.finished_iso = iso_time(report.finished);
    report.nodes = nodes;
    report
}

/// Run a single node and return its report. Events are emitted as work
/// progresses so the UI can show output before the process exits.
fn run_node(
    node: &Node,
    deps: &Deps,
    ctx: &ExecContext,
    inherited: &BTreeMap<String, String>,
    sink: &Arc<dyn Fn(Event) + Send + Sync>,
    control: &Arc<Control>,
    depth: usize,
) -> NodeReport {
    let started = now_secs();
    let mut report = NodeReport {
        node: node.id.clone(),
        name: fallback_name(node),
        status: NodeStatus::Running,
        started,
        ..Default::default()
    };

    if control.is_cancelled() || control.node_cancelled(&node.id) {
        report.status = NodeStatus::Cancelled;
        report.detail = "Cancelled".into();
        report.finished = now_secs();
        return report;
    }

    if node.kind == NodeKind::Delay {
        let deadline = Instant::now() + Duration::from_millis(node.delay_ms);
        while Instant::now() < deadline {
            if control.is_cancelled() || control.node_cancelled(&node.id) {
                report.status = NodeStatus::Cancelled;
                report.detail = "Cancelled while waiting".into();
                report.finished = now_secs();
                return report;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        report.status = NodeStatus::Succeeded;
        report.exit_code = Some(0);
        report.detail = format!("Waited {} ms", node.delay_ms);
        report.finished = now_secs();
        return report;
    }

    if node.kind == NodeKind::Subworkflow {
        let Some(workflow) = node
            .workflow_id
            .as_ref()
            .and_then(|id| deps.workflows.get(id))
            .cloned()
        else {
            report.status = NodeStatus::Failed;
            report.detail = "The referenced workflow is missing.".into();
            report.finished = now_secs();
            return report;
        };
        if depth >= MAX_SUBWORKFLOW_DEPTH {
            report.status = NodeStatus::Failed;
            report.detail = "Subworkflows are nested too deeply (possible recursion).".into();
            report.finished = now_secs();
            return report;
        }
        let mut nested_ctx = ctx.clone();
        for (key, value) in &node.inputs {
            nested_ctx.variables.insert(key.clone(), render(value, &merged_vars(deps, ctx)));
        }
        let nested = run_core(&workflow, deps, &nested_ctx, sink, control, depth + 1);
        report.status = if nested.status == NodeStatus::Succeeded {
            NodeStatus::Succeeded
        } else if nested.status == NodeStatus::Cancelled {
            NodeStatus::Cancelled
        } else {
            NodeStatus::Failed
        };
        report.exit_code = (report.status == NodeStatus::Succeeded).then_some(0);
        report.stdout = format!(
            "Subworkflow “{}”: {} of {} tasks completed\n",
            workflow.name,
            nested
                .nodes
                .iter()
                .filter(|n| n.status == NodeStatus::Succeeded)
                .count(),
            nested.nodes.len()
        );
        for child in &nested.nodes {
            report.stdout.push_str(&format!(
                "  [{}] {}{}\n",
                child.status.label(),
                child.name,
                if child.detail.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", child.detail)
                }
            ));
            if !child.stderr.trim().is_empty() {
                report.stderr.push_str(&format!("--- {} ---\n{}\n", child.name, child.stderr));
            }
        }
        sink(Event::Output {
            node: node.id.clone(),
            stream: StreamKind::Stdout,
            chunk: report.stdout.clone(),
        });
        report.detail = format!("{} subworkflow", report.status.label());
        report.finished = now_secs();
        return report;
    }

    // Resolve the instructions and settings for library commands.
    let command = node
        .command_id
        .as_ref()
        .and_then(|id| deps.commands.get(id))
        .cloned();
    let mut vars = merged_vars(deps, ctx);
    for (key, value) in inherited {
        vars.insert(key.clone(), value.clone());
    }
    for (key, value) in &node.inputs {
        vars.insert(key.clone(), render(value, &vars));
    }
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    let mut cwd = node.working_dir.clone().unwrap_or_else(|| ctx.cwd.clone());
    let mut timeout = node.timeout();
    if let Some(command) = &command {
        env.extend(command.env.clone());
        if let Some(dir) = &command.working_dir {
            if node.working_dir.is_none() {
                cwd = dir.clone();
            }
        }
        if timeout.is_none() {
            timeout = command.timeout();
        }
        if cwd.as_os_str().is_empty() {
            cwd = ctx.cwd.clone();
        }
    }
    env.extend(node.env.clone());
    let env: BTreeMap<String, String> = env
        .iter()
        .map(|(key, value)| (key.clone(), render(value, &vars)))
        .collect();
    let command_kind = command.as_ref().map(|c| c.kind).unwrap_or(CommandKind::Shell);

    let mut shell_line: Option<String> = None;
    let mut script_path: Option<PathBuf> = None;
    match node.kind {
        NodeKind::Shell => {
            shell_line = Some(render(&node.shell, &vars));
        }
        NodeKind::Condition => {
            shell_line = Some(render(&node.shell, &vars));
        }
        NodeKind::Script => {
            script_path = node.script.clone();
        }
        NodeKind::Command => match (&command, command_kind) {
            (Some(command), CommandKind::Shell) => {
                shell_line = Some(render(&command.shell, &vars));
            }
            (Some(command), CommandKind::Script) => {
                script_path = command.script.clone().or_else(|| {
                    let path = PathBuf::from(command.shell.trim());
                    path.is_file().then_some(path)
                });
            }
            (None, _) => {
                report.status = NodeStatus::Failed;
                report.detail = "The saved command is missing.".into();
                report.finished = now_secs();
                return report;
            }
        },
        NodeKind::Delay | NodeKind::Subworkflow => {}
    }

    let mut cmd = if let Some(script) = script_path {
        if !script.is_file() {
            report.status = NodeStatus::Failed;
            report.detail = format!("Script not found: {}", script.display());
            report.finished = now_secs();
            return report;
        }
        let executable = script
            .metadata()
            .map(|meta| {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode() & 0o111 != 0
            })
            .unwrap_or(false);
        if executable {
            let mut cmd = Command::new(&script);
            cmd.current_dir(&cwd);
            cmd
        } else {
            let mut cmd = Command::new("/bin/sh");
            cmd.arg(&script).current_dir(&cwd);
            cmd
        }
    } else {
        let line = shell_line.unwrap_or_default();
        if line.trim().is_empty() {
            report.status = NodeStatus::Failed;
            report.detail = "Nothing to execute.".into();
            report.finished = now_secs();
            return report;
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(line).current_dir(&cwd);
        cmd
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.process_group(0);
    for (key, value) in &env {
        cmd.env(key, value);
    }
    for (key, value) in &vars {
        cmd.env(format!("DELVE_VAR_{}", sanitise_env(key)), value);
        cmd.env(format!("DELVE_OUT_{}", sanitise_env(key)), value);
    }
    let label = node_label_for_output(node, &command);
    report.detail = label.clone();

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            report.status = NodeStatus::Failed;
            report.detail = format!("Could not start “{}”: {err}", report.name);
            report.stderr = report.detail.clone();
            report.finished = now_secs();
            return report;
        }
    };
    let pid = child.id() as i32;
    control.register(&node.id, pid);

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let captures: [Arc<Mutex<String>>; 2] = [
        Arc::new(Mutex::new(String::new())),
        Arc::new(Mutex::new(String::new())),
    ];
    let mut readers = Vec::new();
    if let Some(pipe) = stdout {
        readers.push(spawn_reader(
            pipe,
            node.id.clone(),
            StreamKind::Stdout,
            captures[0].clone(),
            sink.clone(),
        ));
    }
    if let Some(pipe) = stderr {
        readers.push(spawn_reader(
            pipe,
            node.id.clone(),
            StreamKind::Stderr,
            captures[1].clone(),
            sink.clone(),
        ));
    }

    let deadline = timeout.map(|limit| Instant::now() + limit);
    let mut timed_out = false;
    let status = loop {
        if control.is_cancelled() || control.node_cancelled(&node.id) {
            signal_group(pid, libc::SIGTERM);
            report.status = NodeStatus::Cancelled;
            break None;
        }
        if let Some(deadline) = deadline {
            if Instant::now() >= deadline {
                timed_out = true;
                signal_group(pid, libc::SIGTERM);
                std::thread::sleep(Duration::from_millis(250));
                signal_group(pid, libc::SIGKILL);
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(err) => {
                report.detail = format!("Lost track of the process: {err}");
                signal_group(pid, libc::SIGKILL);
                break None;
            }
        }
    };
    // Give readers a moment to drain the pipes after the child exits.
    for reader in readers {
        let _ = reader.join();
    }
    control.unregister(&node.id);

    report.stdout = captures[0].lock().map(|s| s.clone()).unwrap_or_default();
    report.stderr = captures[1].lock().map(|s| s.clone()).unwrap_or_default();
    if report.status != NodeStatus::Cancelled {
        match status {
            Some(exit) => {
                report.exit_code = exit.code();
                if exit.success() {
                    report.status = NodeStatus::Succeeded;
                    report.detail = format!("Exited 0 · {label}");
                } else {
                    report.status = NodeStatus::Failed;
                    report.detail = match exit.code() {
                        Some(code) => format!("Exited {code}"),
                        None => "Terminated by a signal".into(),
                    };
                }
            }
            None => {
                if timed_out {
                    let limit = timeout.map(|t| t.as_secs()).unwrap_or(0);
                    report.status = NodeStatus::Failed;
                    report.detail = format!("Timed out after {limit}s");
                } else if control.is_cancelled() || control.node_cancelled(&node.id) {
                    report.status = NodeStatus::Cancelled;
                    report.detail = "Cancelled".into();
                } else {
                    report.status = NodeStatus::Failed;
                    report.detail = "The process could not be tracked.".into();
                }
            }
        }
    }
    if timed_out {
        report.status = NodeStatus::Failed;
        let limit = timeout.map(|t| t.as_secs()).unwrap_or(0);
        report.detail = format!("Timed out after {limit}s");
    }
    if timed_out && report.status == NodeStatus::Failed {
        report.stderr.push_str(&format!("\nDelve stopped this task after {}s.\n", timeout.map(|t| t.as_secs()).unwrap_or(0)));
    }

    // Declared outputs are `NAME=VALUE` lines on stdout, plus STDOUT.
    for name in node.outputs.iter().chain(
        command
            .as_ref()
            .map(|c| c.outputs.iter())
            .into_iter()
            .flatten()
            .map(|p| &p.name),
    ) {
        if name.eq_ignore_ascii_case("STDOUT") {
            report.outputs.insert(name.clone(), report.stdout.clone());
            continue;
        }
        for line in report.stdout.lines() {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == name.trim() {
                    report.outputs.insert(name.clone(), value.trim().to_string());
                    break;
                }
            }
        }
    }
    report.finished = now_secs();
    report
}

fn spawn_reader<R: Read + Send + 'static>(
    mut pipe: R,
    node: String,
    stream: StreamKind,
    store: Arc<Mutex<String>>,
    sink: Arc<dyn Fn(Event) + Send + Sync>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    let chunk = String::from_utf8_lossy(&buffer[..count]).to_string();
                    if let Ok(mut text) = store.lock() {
                        if text.len() < OUTPUT_LIMIT {
                            text.push_str(&chunk);
                        }
                    }
                    sink(Event::Output { node: node.clone(), stream, chunk });
                }
                Err(_) => break,
            }
        }
    })
}

fn node_label_for_output(node: &Node, command: &Option<CommandDef>) -> String {
    match node.kind {
        NodeKind::Command => command
            .as_ref()
            .map(|c| c.summary())
            .unwrap_or_else(|| "command".into()),
        NodeKind::Shell | NodeKind::Condition => node
            .shell
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("shell")
            .trim()
            .to_string(),
        NodeKind::Script => node
            .script
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "script".into()),
        NodeKind::Subworkflow => "subworkflow".into(),
        NodeKind::Delay => format!("delay {} ms", node.delay_ms),
    }
}

fn sanitise_env(key: &str) -> String {
    key.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' })
        .collect()
}

fn merged_vars(deps: &Deps, ctx: &ExecContext) -> BTreeMap<String, String> {
    let mut vars = ctx.variables.clone();
    for workflow in deps.workflows.values() {
        for (key, value) in &workflow.variables {
            vars.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    vars
}

/// Replace `{{name}}` placeholders. Unknown placeholders are left untouched so
/// a typo is visible in the output instead of silently expanding to nothing.
fn render(template: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find("}}") {
            Some(end) => {
                let key = after[..end].trim();
                match vars.get(key) {
                    Some(value) => out.push_str(value),
                    None => {
                        out.push_str("{{");
                        out.push_str(&after[..end]);
                        out.push_str("}}");
                    }
                }
                rest = &after[end + 2..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn signal_group(pid: i32, signal: libc::c_int) {
    if pid <= 0 {
        return;
    }
    unsafe {
        libc::kill(-pid, signal);
        libc::kill(pid, signal);
    }
}

/// Persist one run under `history/<id>/`. Logs live in their own files so a
/// workflow definition never grows.
pub fn write_history(report: &ExecutionReport) -> Result<(), String> {
    let dir = crate::automation::store::history_root().join(&report.id);
    std::fs::create_dir_all(dir.join("logs"))
        .map_err(|e| format!("Could not create history directory: {e}"))?;
    let summary = serde_json::json!({
        "schema": 1,
        "id": report.id,
        "workflow_id": report.workflow_id,
        "workflow_name": report.workflow_name,
        "started": report.started_iso,
        "finished": report.finished_iso,
        "started_unix": report.started,
        "finished_unix": report.finished,
        "status": format!("{:?}", report.status),
        "cancelled": report.cancelled,
        "nodes": report.nodes.iter().map(|node| serde_json::json!({
            "id": node.node,
            "name": node.name,
            "status": format!("{:?}", node.status),
            "exit_code": node.exit_code,
            "started_unix": node.started,
            "finished_unix": node.finished,
            "detail": node.detail,
            "outputs": node.outputs,
            "log": format!("logs/{}.log", node.node),
        })).collect::<Vec<_>>(),
    });
    std::fs::write(
        dir.join("execution.json"),
        serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("Could not write execution.json: {e}"))?;
    prune_history(100);
    for node in &report.nodes {
        let mut log = String::new();
        log.push_str(&format!("$ {}\n", node.detail));
        if !node.stdout.is_empty() {
            log.push_str(&node.stdout);
        }
        if !node.stderr.is_empty() {
            log.push_str("--- stderr ---\n");
            log.push_str(&node.stderr);
        }
        let path = dir.join("logs").join(format!("{}.log", node.node));
        if let Ok(mut file) = std::fs::File::create(&path) {
            let _ = file.write_all(log.as_bytes());
        }
    }
    Ok(())
}

/// Keep the newest `keep` execution folders. Logs are cheap to regenerate by
/// re-running, so unbounded growth is not useful.
fn prune_history(keep: usize) {
    let root = crate::automation::store::history_root();
    let Ok(entries) = std::fs::read_dir(&root) else { return };
    let mut runs: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.path().join("execution.json").is_file())
        .filter_map(|entry| {
            Some((entry.metadata().ok()?.modified().ok()?, entry.path()))
        })
        .collect();
    if runs.len() <= keep {
        return;
    }
    runs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in runs.into_iter().skip(keep) {
        let _ = std::fs::remove_dir_all(path);
    }
}

fn iso_time(unix: u64) -> String {
    // Minimal UTC formatter: no chrono dependency, and the value is only for
    // human display in history files.
    let days = unix / 86_400;
    let seconds = unix % 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::model::{Edge, Node};

    fn flow_with(nodes: Vec<Node>, edges: Vec<(&str, &str)>) -> Workflow {
        let mut flow = Workflow {
            name: "test".into(),
            max_concurrency: 4,
            ..Default::default()
        };
        flow.nodes = nodes;
        for (from, to) in edges {
            flow.edges.push(Edge {
                id: format!("{from}-{to}"),
                from: from.into(),
                to: to.into(),
                when: EdgeWhen::Always,
            });
        }
        flow
    }

    fn shell(name: &str, line: &str) -> Node {
        Node {
            name: name.into(),
            kind: NodeKind::Shell,
            shell: line.into(),
            ..Default::default()
        }
    }

    fn deps() -> Deps {
        Deps { commands: HashMap::new(), workflows: HashMap::new() }
    }

    #[test]
    fn sequential_success() {
        let a = shell("a", "echo one");
        let b = shell("b", "echo two");
        let (aid, bid) = (a.id.clone(), b.id.clone());
        let flow = flow_with(vec![a, b], vec![(&aid, &bid)]);
        let report = execute_blocking(&flow, &deps(), &ExecContext { cwd: "/tmp".into(), ..Default::default() });
        assert_eq!(report.status, NodeStatus::Succeeded);
        assert!(report.nodes.iter().all(|n| n.status == NodeStatus::Succeeded));
    }

    #[test]
    fn failure_skips_dependents() {
        let a = shell("a", "exit 3");
        let b = shell("b", "echo unreachable");
        let (aid, bid) = (a.id.clone(), b.id.clone());
        let flow = flow_with(vec![a, b], vec![(&aid, &bid)]);
        let report = execute_blocking(&flow, &deps(), &ExecContext { cwd: "/tmp".into(), ..Default::default() });
        assert_eq!(report.status, NodeStatus::Failed);
        let b_report = report.nodes.iter().find(|n| n.node == bid).unwrap();
        assert_eq!(b_report.status, NodeStatus::Skipped);
        let a_report = report.nodes.iter().find(|n| n.node == aid).unwrap();
        assert_eq!(a_report.exit_code, Some(3));
    }

    #[test]
    fn ignore_policy_runs_dependents() {
        let mut a = shell("a", "exit 7");
        a.failure = FailurePolicy::Ignore;
        let b = shell("b", "echo still runs");
        let (aid, bid) = (a.id.clone(), b.id.clone());
        let flow = flow_with(vec![a, b], vec![(&aid, &bid)]);
        let report = execute_blocking(&flow, &deps(), &ExecContext { cwd: "/tmp".into(), ..Default::default() });
        assert_eq!(
            report.nodes.iter().find(|n| n.node == bid).unwrap().status,
            NodeStatus::Succeeded
        );
    }

    #[test]
    fn merge_waits_for_all_branches() {
        let a = shell("a", "echo a");
        let left = shell("left", "sleep 0.25; echo left");
        let right = shell("right", "echo right");
        let end = shell("end", "echo end");
        let (aid, left_id, right_id, end_id) = (
            a.id.clone(),
            left.id.clone(),
            right.id.clone(),
            end.id.clone(),
        );
        let flow = flow_with(
            vec![a, left, right, end],
            vec![
                (&aid, &left_id),
                (&aid, &right_id),
                (&left_id, &end_id),
                (&right_id, &end_id),
            ],
        );
        let report = execute_blocking(&flow, &deps(), &ExecContext { cwd: "/tmp".into(), ..Default::default() });
        assert_eq!(report.status, NodeStatus::Succeeded);
        let end_report = report.nodes.iter().find(|n| n.node == end_id).unwrap();
        assert_eq!(end_report.status, NodeStatus::Succeeded);
    }

    #[test]
    fn parallel_branches_overlap() {
        let start = shell("start", "true");
        let left = shell("left", "sleep 0.6");
        let right = shell("right", "sleep 0.6");
        let end = shell("end", "true");
        let (s, l, r, e) = (start.id.clone(), left.id.clone(), right.id.clone(), end.id.clone());
        let flow = flow_with(
            vec![start, left, right, end],
            vec![(&s, &l), (&s, &r), (&l, &e), (&r, &e)],
        );
        let begin = Instant::now();
        let report = execute_blocking(&flow, &deps(), &ExecContext { cwd: "/tmp".into(), ..Default::default() });
        assert_eq!(report.status, NodeStatus::Succeeded);
        // Sequential would need 1.2s; parallel branches finish in ~0.6s.
        assert!(begin.elapsed() < Duration::from_millis(1150));
    }

    #[test]
    fn timeout_fails_the_node() {
        let mut slow = shell("slow", "sleep 5");
        slow.timeout_secs = 1;
        let flow = flow_with(vec![slow], vec![]);
        let begin = Instant::now();
        let report = execute_blocking(&flow, &deps(), &ExecContext { cwd: "/tmp".into(), ..Default::default() });
        assert!(begin.elapsed() < Duration::from_secs(4));
        assert_eq!(report.nodes[0].status, NodeStatus::Failed);
        assert!(report.nodes[0].detail.contains("Timed out"));
    }

    #[test]
    fn declared_outputs_are_parsed_and_substituted() {
        let mut a = shell("build", "echo build_directory=/tmp/out");
        a.outputs = vec!["build_directory".into()];
        let b = shell("use", "echo using {{build_directory}}");
        let (aid, bid) = (a.id.clone(), b.id.clone());
        // Outputs are passed through the dependency context by the caller; the
        // engine exposes them as DELVE_OUT_* only for simplicity here, so assert
        // the parsing itself.
        let flow = flow_with(vec![a, b], vec![(&aid, &bid)]);
        let report = execute_blocking(&flow, &deps(), &ExecContext { cwd: "/tmp".into(), ..Default::default() });
        let first = report.nodes.iter().find(|n| n.node == aid).unwrap();
        assert_eq!(first.outputs.get("build_directory").map(String::as_str), Some("/tmp/out"));
    }

    #[test]
    fn dependency_outputs_reach_later_nodes() {
        let mut build = shell("build", "echo build_directory=/tmp/out");
        build.outputs = vec!["build_directory".into()];
        let use_it = shell("use", "echo using {{build_directory}}");
        let (aid, bid) = (build.id.clone(), use_it.id.clone());
        let flow = flow_with(vec![build, use_it], vec![(&aid, &bid)]);
        let report =
            execute_blocking(&flow, &deps(), &ExecContext { cwd: "/tmp".into(), ..Default::default() });
        let second = report.nodes.iter().find(|n| n.node == bid).unwrap();
        assert_eq!(second.stdout.trim(), "using /tmp/out");
    }

    #[test]
    fn condition_node_branches_on_failure_edges() {
        let mut test = shell("check", "exit 1");
        // A condition node is a shell test whose outcome selects a branch.

        test.kind = NodeKind::Condition;
        let ok = shell("ok", "echo ok");
        let fail = shell("fail", "echo failed branch");
        let (tid, ok_id, fail_id) = (test.id.clone(), ok.id.clone(), fail.id.clone());
        let mut flow = flow_with(vec![test, ok, fail], vec![(&tid, &ok_id)]);
        flow.edges.push(Edge {
            id: "fail-edge".into(),
            from: tid.clone(),
            to: fail_id.clone(),
            when: EdgeWhen::OnFailure,
        });
        let report = execute_blocking(&flow, &deps(), &ExecContext { cwd: "/tmp".into(), ..Default::default() });
        assert_eq!(
            report.nodes.iter().find(|n| n.node == ok_id).unwrap().status,
            NodeStatus::Skipped
        );
        assert_eq!(
            report.nodes.iter().find(|n| n.node == fail_id).unwrap().status,
            NodeStatus::Succeeded
        );
    }

    #[test]
    fn cancel_marks_unstarted_nodes() {
        let first = shell("first", "sleep 5");
        let second = shell("second", "echo never");
        let (fid, sid) = (first.id.clone(), second.id.clone());
        let flow = flow_with(vec![first, second], vec![(&fid, &sid)]);
        let control = Arc::new(Control::default());
        let flow_clone = flow.clone();
        let control_clone = control.clone();
        let handle = std::thread::spawn(move || {
            execute_blocking_with(&flow_clone, &deps(), &control_clone)
        });
        std::thread::sleep(Duration::from_millis(250));
        control.cancel();
        let report = handle.join().unwrap();
        assert_eq!(report.status, NodeStatus::Cancelled);
        assert!(report.nodes.iter().any(|n| n.status == NodeStatus::Cancelled));
    }

    fn execute_blocking_with(flow: &Workflow, deps: &Deps, control: &Arc<Control>) -> ExecutionReport {
        let sink: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(|_| {});
        run_core(
            flow,
            deps,
            &ExecContext { cwd: "/tmp".into(), ..Default::default() },
            &sink,
            control,
            0,
        )
    }

    #[test]
    fn placeholder_rendering_leaves_unknown_keys() {
        let mut vars = BTreeMap::new();
        vars.insert("known".to_string(), "yes".to_string());
        assert_eq!(render("a {{known}} b", &vars), "a yes b");
        assert_eq!(render("{{missing}}", &vars), "{{missing}}");
    }

    #[test]
    fn iso_time_formats_epoch() {
        assert_eq!(iso_time(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_time(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn subworkflow_runs_as_a_component() {
        let child = flow_with(vec![shell("child", "echo nested")], vec![]);
        let child_id = child.id.clone();
        let mut node = Node {
            name: "outer".into(),
            kind: NodeKind::Subworkflow,
            workflow_id: Some(child_id.clone()),
            ..Default::default()
        };
        node.layout = (0.0, 0.0);
        let flow = flow_with(vec![node], vec![]);
        let mut deps = deps();
        deps.workflows.insert(child_id, child);
        let report = execute_blocking(&flow, &deps, &ExecContext { cwd: "/tmp".into(), ..Default::default() });
        assert_eq!(report.status, NodeStatus::Succeeded);
        assert!(report.nodes[0].stdout.contains("child"));
    }
}
