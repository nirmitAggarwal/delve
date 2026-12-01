//! Graph validation, dependency ordering and automatic layout.
//!
//! The graph is the single source of truth for execution order. Positions and
//! display labels are derived presentation data and are never consulted by the
//! engine.

use crate::automation::model::{NodeKind, Workflow};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

/// Validation findings. `errors` block execution; `warnings` do not.
#[derive(Clone, Debug, Default)]
pub struct Validation {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl Validation {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn summary(&self) -> String {
        if !self.errors.is_empty() {
            if self.errors.len() == 1 {
                self.errors[0].clone()
            } else {
                format!("{} problems: {}", self.errors.len(), self.errors.join("; "))
            }
        } else if !self.warnings.is_empty() {
            self.warnings.join("; ")
        } else {
            "Graph is valid".into()
        }
    }
}

/// Incoming edges per node id.
pub fn incoming<'a>(flow: &'a Workflow) -> HashMap<&'a str, Vec<&'a crate::automation::model::Edge>> {
    let mut map: HashMap<&str, Vec<&crate::automation::model::Edge>> = HashMap::new();
    for node in &flow.nodes {
        map.entry(node.id.as_str()).or_default();
    }
    for edge in &flow.edges {
        map.entry(edge.to.as_str()).or_default().push(edge);
    }
    map
}

/// Kahn's algorithm. Returns ids in a valid dependency order, or the names of
/// the nodes that participate in a cycle.
pub fn topo_order(flow: &Workflow) -> Result<Vec<String>, Vec<String>> {
    let mut indegree: HashMap<&str, usize> = flow.nodes.iter().map(|n| (n.id.as_str(), 0)).collect();
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in &flow.edges {
        if !indegree.contains_key(edge.from.as_str()) || !indegree.contains_key(edge.to.as_str()) {
            continue;
        }
        *indegree.get_mut(edge.to.as_str()).unwrap() += 1;
        children.entry(edge.from.as_str()).or_default().push(edge.to.as_str());
    }
    let mut queue: VecDeque<&str> = flow
        .nodes
        .iter()
        .filter(|n| indegree[n.id.as_str()] == 0)
        .map(|n| n.id.as_str())
        .collect();
    let mut order = Vec::with_capacity(flow.nodes.len());
    while let Some(id) = queue.pop_front() {
        order.push(id.to_string());
        if let Some(list) = children.get(id) {
            for child in list {
                let entry = indegree.get_mut(child).unwrap();
                *entry -= 1;
                if *entry == 0 {
                    queue.push_back(child);
                }
            }
        }
    }
    if order.len() == flow.nodes.len() {
        Ok(order)
    } else {
        let stuck: Vec<String> = flow
            .nodes
            .iter()
            .filter(|n| !order.contains(&n.id))
            .map(|n| {
                if n.name.trim().is_empty() {
                    n.id.clone()
                } else {
                    n.name.clone()
                }
            })
            .collect();
        Err(stuck)
    }
}

/// Would adding `from -> to` create a cycle? Used by the editor before it
/// writes an edge, and by importers validating untrusted workflows.
pub fn would_cycle(flow: &Workflow, from: &str, to: &str) -> bool {
    if from == to {
        return true;
    }
    // A cycle appears when `from` is already reachable from `to`.
    let mut seen = HashSet::new();
    let mut stack = vec![to.to_string()];
    while let Some(id) = stack.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        if id == from {
            return true;
        }
        for edge in flow.edges.iter().filter(|e| e.from == id) {
            stack.push(edge.to.clone());
        }
    }
    false
}

pub fn validate(flow: &Workflow) -> Validation {
    let mut out = Validation::default();
    if flow.name.trim().is_empty() {
        out.errors.push("The workflow needs a name.".into());
    }
    if flow.max_concurrency == 0 {
        out.errors.push("Maximum concurrency must be at least 1.".into());
    }
    let mut ids = HashSet::new();
    for node in &flow.nodes {
        if !ids.insert(node.id.clone()) {
            out.errors.push(format!("Duplicate node id “{}”.", node.id));
        }
        if node.name.trim().is_empty() {
            out.warnings.push(format!("A {} node has no name.", node.kind.label()));
        }
        match node.kind {
            NodeKind::Command if node.command_id.as_deref().unwrap_or("").is_empty() => out.errors.push(format!(
                "“{}” does not reference a saved command.",
                node_label(node.name.as_str(), &node.id)
            )),
            NodeKind::Shell if node.shell.trim().is_empty() => out.errors.push(format!(
                "“{}” has no shell instructions.",
                node_label(node.name.as_str(), &node.id)
            )),
            NodeKind::Condition if node.shell.trim().is_empty() => out.errors.push(format!(
                "“{}” has no test command.",
                node_label(node.name.as_str(), &node.id)
            )),
            NodeKind::Script if node.script.as_ref().map(|p| p.as_os_str().is_empty()).unwrap_or(true) => {
                out.errors.push(format!(
                    "“{}” has no script file.",
                    node_label(node.name.as_str(), &node.id)
                ))
            }
            NodeKind::Subworkflow if node.workflow_id.as_deref().unwrap_or("").is_empty() => out.errors.push(format!(
                "“{}” does not reference a workflow.",
                node_label(node.name.as_str(), &node.id)
            )),
            NodeKind::Delay if node.delay_ms == 0 => out.errors.push(format!(
                "“{}” has a zero delay.",
                node_label(node.name.as_str(), &node.id)
            )),
            _ => {}
        }
        if let Some(dir) = &node.working_dir {
            if !dir.is_dir() {
                out.warnings.push(format!(
                    "“{}” works in {}, which is not a directory.",
                    node_label(node.name.as_str(), &node.id),
                    dir.display()
                ));
            }
        }
        if node.timeout_secs > 0 && node.timeout_secs < 1 {
            out.errors.push("Node timeouts must be whole seconds.".into());
        }
    }
    let mut seen_edges = HashSet::new();
    for edge in &flow.edges {
        if !ids.contains(&edge.from) || !ids.contains(&edge.to) {
            out.errors.push("An edge references a node that no longer exists.".into());
            continue;
        }
        if edge.from == edge.to {
            out.errors.push("A node cannot depend on itself.".into());
        }
        if !seen_edges.insert((edge.from.clone(), edge.to.clone(), edge.when as u8)) {
            out.errors.push("The same connection is defined twice.".into());
        }
    }
    if flow.nodes.is_empty() {
        out.errors.push("Add at least one node before running.".into());
    } else if let Err(cycle) = topo_order(flow) {
        out.errors.push(format!("Circular dependency between {}.", cycle.join(", ")));
    }
    if out.errors.is_empty() && flow.nodes.is_empty() {
        out.errors.push("Add at least one node before running.".into());
    }
    out
}

fn node_label(name: &str, id: &str) -> String {
    if name.trim().is_empty() {
        id.chars().take(8).collect()
    } else {
        name.to_string()
    }
}

/// Longest-path depth per node, used for left-to-right layout.
pub fn layers(flow: &Workflow) -> BTreeMap<String, usize> {
    let order = match topo_order(flow) {
        Ok(order) => order,
        Err(_) => {
            // A cyclic graph cannot be laid out by depth; stack it so the
            // editor still shows the nodes while the user fixes the cycle.
            return flow
                .nodes
                .iter()
                .enumerate()
                .map(|(index, node)| (node.id.clone(), index))
                .collect();
        }
    };
    let mut depth: HashMap<String, usize> = flow.nodes.iter().map(|n| (n.id.clone(), 0)).collect();
    for id in &order {
        let current = depth[id];
        for edge in flow.edges.iter().filter(|e| &e.from == id) {
            let slot = depth.entry(edge.to.clone()).or_insert(0);
            if *slot < current + 1 {
                *slot = current + 1;
            }
        }
    }
    flow.nodes
        .iter()
        .map(|node| (node.id.clone(), *depth.get(&node.id).unwrap_or(&0)))
        .collect()
}

pub const COLUMN_WIDTH: f64 = 268.0;
pub const ROW_HEIGHT: f64 = 132.0;
pub const MARGIN: f64 = 36.0;

/// Assign positions that mirror the dependency structure: columns by depth,
/// rows by order inside the column, branches side by side and merges after the
/// widest upstream branch.
pub fn auto_layout(flow: &mut Workflow) {
    let depth = layers(flow);
    let mut per_layer: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for node in &flow.nodes {
        per_layer
            .entry(*depth.get(&node.id).unwrap_or(&0))
            .or_default()
            .push(node.id.clone());
    }
    for (layer, ids) in per_layer {
        let count = ids.len();
        for (row, id) in ids.iter().enumerate() {
            if let Some(node) = flow.node_mut(id) {
                node.layout = (
                    MARGIN + layer as f64 * COLUMN_WIDTH,
                    MARGIN + row as f64 * ROW_HEIGHT,
                );
            }
        }
        let _ = count;
    }
}

/// Presentation numbering (1, 1.A, 1.A.1). Stable for a given graph but never
/// persisted and never used to resolve a node.
pub fn display_labels(flow: &Workflow) -> BTreeMap<String, String> {
    let order = match topo_order(flow) {
        Ok(order) => order,
        Err(_) => flow.nodes.iter().map(|n| n.id.clone()).collect(),
    };
    let incoming = incoming(flow);
    let mut labels: BTreeMap<String, String> = BTreeMap::new();
    let mut root_counter = 0;
    let mut child_counter: HashMap<(String, String), usize> = HashMap::new();
    for id in order {
        if labels.contains_key(&id) {
            continue;
        }
        let parents: Vec<&str> = incoming
            .get(id.as_str())
            .map(|edges| edges.iter().map(|e| e.from.as_str()).collect())
            .unwrap_or_default();
        let label = if parents.is_empty() {
            root_counter += 1;
            format!("{root_counter}")
        } else {
            let parent = parents[0];
            let parent_label = labels
                .get(parent)
                .cloned()
                .unwrap_or_else(|| "?".to_string());
            if parents.len() > 1 {
                // A merge keeps a distinct marker so two branches never share
                // the same presented path.
                format!("{parent_label}+")
            } else {
                let key = (parent.to_string(), parent_label.clone());
                let index = child_counter.entry(key).or_insert(0);
                let letter = (b'A' + (*index % 26) as u8) as char;
                *index += 1;
                format!("{parent_label}.{letter}")
            }
        };
        labels.insert(id, label);
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::model::{Edge, EdgeWhen, Node};

    fn node(name: &str) -> Node {
        Node {
            name: name.into(),
            kind: NodeKind::Shell,
            shell: "true".into(),
            ..Default::default()
        }
    }

    fn connect(flow: &mut Workflow, from: &str, to: &str) {
        flow.edges.push(Edge {
            id: format!("{from}->{to}"),
            from: from.into(),
            to: to.into(),
            when: EdgeWhen::Always,
        });
    }

    /// START -> A -> (A1, A2); A -> (B1, B2); all four merge into Z.
    fn diamond() -> (Workflow, Vec<String>) {
        let mut flow = Workflow { name: "diamond".into(), ..Default::default() };
        let names = ["start", "a", "b1", "b2", "c1", "c2", "end"];
        for name in names {
            flow.nodes.push(node(name));
        }
        let ids: Vec<String> = flow.nodes.iter().map(|n| n.id.clone()).collect();
        let id = |index: usize| ids[index].clone();
        connect(&mut flow, &id(0), &id(1));
        connect(&mut flow, &id(1), &id(2));
        connect(&mut flow, &id(1), &id(3));
        connect(&mut flow, &id(2), &id(4));
        connect(&mut flow, &id(3), &id(5));
        connect(&mut flow, &id(4), &id(6));
        connect(&mut flow, &id(5), &id(6));
        (flow, ids)
    }

    #[test]
    fn diamond_is_valid() {
        let (flow, _) = diamond();
        assert!(validate(&flow).ok(), "{:?}", validate(&flow).errors);
        assert!(topo_order(&flow).is_ok());
    }

    #[test]
    fn cycle_is_detected() {
        let mut flow = Workflow::default();
        let a = node("a");
        let b = node("b");
        let c = node("c");
        let (aid, bid, cid) = (a.id.clone(), b.id.clone(), c.id.clone());
        flow.nodes.extend([a, b, c]);
        connect(&mut flow, &aid, &bid);
        connect(&mut flow, &bid, &cid);
        connect(&mut flow, &cid, &aid);
        let report = validate(&flow);
        assert!(!report.ok());
        assert!(report.errors.iter().any(|e| e.contains("Circular")));
        assert!(topo_order(&flow).is_err());
    }

    #[test]
    fn would_cycle_is_predictive() {
        let (flow, ids) = diamond();
        assert!(would_cycle(&flow, &ids[6], &ids[0]));
        assert!(!would_cycle(&flow, &ids[0], &ids[6]));
    }

    #[test]
    fn layers_follow_dependencies() {
        let (flow, ids) = diamond();
        let depth = layers(&flow);
        assert_eq!(depth[&ids[0]], 0);
        assert_eq!(depth[&ids[1]], 1);
        assert_eq!(depth[&ids[2]], 2);
        assert_eq!(depth[&ids[3]], 2);
        assert_eq!(depth[&ids[6]], 4);
    }

    #[test]
    fn auto_layout_puts_parallel_nodes_in_one_column() {
        let (mut flow, ids) = diamond();
        auto_layout(&mut flow);
        let x = |id: &str| flow.node(id).unwrap().layout.0;
        assert_eq!(x(&ids[2]), x(&ids[3]));
        assert_ne!(x(&ids[1]), x(&ids[2]));
        assert!(flow
            .node(&ids[6])
            .unwrap()
            .layout
            .0
            > flow.node(&ids[4]).unwrap().layout.0);
    }

    #[test]
    fn labels_are_presentation_only() {
        let (flow, ids) = diamond();
        let labels = display_labels(&flow);
        assert_eq!(labels[&ids[0]], "1");
        assert_eq!(labels[&ids[1]], "1.A");
        assert_eq!(labels[&ids[2]], "1.A.A");
        assert_eq!(labels[&ids[6]], "1.A.A.A+");
    }
}
