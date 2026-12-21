//! Workflows as agent-fab reads and checks them (src/workflow/model.ts and load.ts): their nodes with
//! a type each, their edges with a condition each, files named with @ read and imports copied in.

pub mod condition;
pub mod dot;
pub mod text;
pub mod validate;

use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use condition::Condition;
pub use dot::{Attrs, Value};
pub use validate::Diagnostic;

/// What a node's shape (or type) makes of it
pub const TYPES: [(&str, &str); 11] = [
    ("start", "Mdiamond"),
    ("exit", "Msquare"),
    ("agent", "box"),
    ("prompt", "tab"),
    ("command", "parallelogram"),
    ("human", "hexagon"),
    ("conditional", "diamond"),
    ("parallel", "component"),
    ("parallel.fan_in", "tripleoctagon"),
    ("wait", "insulator"),
    ("stack.manager_loop", "house"),
];

/// Shapes that are another name of one in TYPES
const MORE_SHAPES: [(&str, &str); 2] = [("rect", "agent"), ("rectangle", "agent")];

pub struct Node {
    pub id: String,
    pub kind: &'static str,
    /// Its type's, unless it says another
    pub shape: String,
    pub classes: Vec<String>,
    pub attrs: Attrs,
    pub line: usize,
    /// What its type attribute says when agent-fab knows no such type
    pub unknown_type: Option<String>,
}

#[derive(Clone)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub condition_text: Option<String>,
    pub condition: Option<Condition>,
    pub condition_error: Option<String>,
    pub freeform: bool,
    pub thread_id: Option<String>,
    pub line: usize,
    pub attrs: Attrs,
}

pub struct Workflow {
    pub name: String,
    pub attrs: Attrs,
    pub nodes: IndexMap<String, Node>,
    pub edges: Vec<Edge>,
    pub undeclared: IndexMap<String, usize>,
}

/// Whitespace as JavaScript's \s and trim() take it, which agent-fab reads with: with the byte order
/// mark, without U+0085
pub fn space(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

/// As JavaScript's trim()
pub fn trim(text: &str) -> &str {
    text.trim_matches(space)
}

pub fn text(attrs: &Attrs, key: &str) -> Option<String> {
    attrs.get(key).map(|value| value.text.clone())
}

/// true or false, whatever the case and the spaces around it
pub fn boolean(attrs: &Attrs, key: &str) -> Option<bool> {
    match trim(&attrs.get(key)?.text).to_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// "900s", "15m", "250ms" in milliseconds; a number alone is seconds
pub fn duration(value: &str) -> Option<f64> {
    let value = trim(value);
    let digits = value.find(|ch: char| !ch.is_ascii_digit() && ch != '.').unwrap_or(value.len());
    let (number, unit) = value.split_at(digits);
    let whole = number.split_once('.').map_or(number, |(whole, _)| whole);
    let fraction = number.split_once('.').map(|(_, fraction)| fraction);
    if whole.is_empty() || fraction.is_some_and(|f| f.is_empty() || f.contains('.')) {
        return None;
    }
    let unit = match unit.trim_start_matches(space) {
        "ms" => 1.0,
        "s" | "" => 1000.0,
        "m" => 60_000.0,
        "h" => 3_600_000.0,
        "d" => 86_400_000.0,
        _ => return None,
    };
    Some(number.parse::<f64>().ok()? * unit)
}

fn kind_of(id: &str, attrs: &Attrs) -> (&'static str, Option<String>) {
    let known = |name: &str| TYPES.iter().map(|(kind, _)| *kind).find(|kind| *kind == name);
    if let Some(explicit) = text(attrs, "type") {
        return match known(&explicit) {
            Some(kind) => (kind, None),
            None => ("agent", Some(explicit)),
        };
    }
    if let Some(shape) = text(attrs, "shape") {
        let by_shape = TYPES.iter().map(|(kind, shape)| (*shape, *kind)).chain(MORE_SHAPES.iter().copied());
        return (by_shape.into_iter().find(|(s, _)| *s == shape).map_or("agent", |(_, kind)| kind), None);
    }
    let kind = match id {
        "start" | "Start" => "start",
        "exit" | "Exit" | "end" | "End" => "exit",
        _ if attrs.contains_key("script") => "command",
        _ => "agent",
    };
    (kind, None)
}

fn shape_of(kind: &str) -> &'static str {
    TYPES.iter().find(|(k, _)| *k == kind).map_or("box", |(_, shape)| shape)
}

pub fn build(graph: dot::Graph) -> Workflow {
    let mut nodes = IndexMap::new();
    for (id, node) in graph.nodes {
        let (kind, unknown_type) = kind_of(&id, &node.attrs);
        let class = text(&node.attrs, "class").unwrap_or_default();
        let mut classes: Vec<String> = vec![];
        let named = class.split(|ch: char| space(ch) || ch == ',').filter(|c| !c.is_empty()).map(String::from);
        for class in named.chain(node.subgraph_classes) {
            if !classes.contains(&class) {
                classes.push(class);
            }
        }
        let shape = text(&node.attrs, "shape").unwrap_or_else(|| shape_of(kind).into());
        let node = Node { id: id.clone(), kind, shape, classes, attrs: node.attrs, line: node.line, unknown_type };
        nodes.insert(id, node);
    }
    let edges = graph
        .edges
        .into_iter()
        .map(|edge| {
            let condition_text = text(&edge.attrs, "condition").filter(|text| !trim(text).is_empty());
            let parsed = condition_text.as_deref().map(condition::parse);
            Edge {
                from: edge.from,
                to: edge.to,
                label: text(&edge.attrs, "label"),
                condition: parsed.clone().and_then(Result::ok),
                condition_error: parsed.and_then(Result::err),
                condition_text,
                freeform: boolean(&edge.attrs, "freeform").unwrap_or(false),
                thread_id: text(&edge.attrs, "thread_id"),
                line: edge.line,
                attrs: edge.attrs,
            }
        })
        .collect();
    Workflow { name: graph.name, attrs: graph.attrs, nodes, edges, undeclared: graph.undeclared }
}

impl Workflow {
    pub fn outgoing<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Edge> + 'a {
        self.edges.iter().filter(move |edge| edge.from == id)
    }
}

impl Node {
    pub fn llm(&self) -> bool {
        matches!(self.kind, "agent" | "prompt")
    }
}

/// A workflow file, or why it is none
pub struct Loaded {
    pub workflow: Option<Workflow>,
    pub diagnostics: Vec<Diagnostic>,
}

/// The attributes whose value may name a file with @, beside the workflow's file
const FILE_ATTRS: [&str; 3] = ["prompt", "script", "output_schema"];

/// What a path with @ names, from the directory of the workflow's file; @~/ in the home directory
fn file_named(reference: &str, base: &Path) -> PathBuf {
    let path = &reference[1..];
    match path.strip_prefix("~/") {
        Some(home) => std::env::home_dir().unwrap_or_default().join(home),
        None => base.join(path),
    }
}

/// a/./b/../c as a/c, as Node's path.resolve gives it
fn normal(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// Read and check a workflow file, its files and imports with it. `chain`: the files that import it
pub fn load_file(path: &Path, chain: &[PathBuf]) -> Result<Loaded, String> {
    let path = normal(&std::env::current_dir().map_err(|e| e.to_string())?.join(path));
    let source = std::fs::read(&path).map_err(|why| unreadable(&path, &why))?;
    let source = String::from_utf8_lossy(&source);
    load(&source, &path, chain)
}

/// Node's words for a file it cannot read, as agent-fab ends with them
fn unreadable(path: &Path, why: &std::io::Error) -> String {
    match why.kind() {
        std::io::ErrorKind::NotFound => format!("ENOENT: no such file or directory, open '{}'", path.display()),
        std::io::ErrorKind::IsADirectory => "EISDIR: illegal operation on a directory, read".into(),
        std::io::ErrorKind::PermissionDenied => format!("EACCES: permission denied, open '{}'", path.display()),
        _ => format!("{}: {why}", path.display()),
    }
}

pub fn load(source: &str, path: &Path, chain: &[PathBuf]) -> Result<Loaded, String> {
    let graph = match dot::parse(source) {
        Ok(graph) => graph,
        Err(why) => return Ok(Loaded { workflow: None, diagnostics: vec![Diagnostic::error(why.message, why.line)] }),
    };
    let mut workflow = build(graph);
    let mut diagnostics = vec![];
    let base = path.parent().unwrap_or(Path::new("/"));
    for node in workflow.nodes.values_mut() {
        for key in FILE_ATTRS {
            let Some(value) = node.attrs.get(key).filter(|value| value.text.starts_with('@')) else { continue };
            let file = file_named(&value.text, base);
            let message = format!("\"{}\": file {} not found", node.id, value.text);
            if !file.exists() {
                diagnostics.push(Diagnostic::error(message, node.line));
                continue;
            }
            // agent-fab ends at one it cannot read
            let bytes = std::fs::read(&file).map_err(|why| unreadable(&file, &why))?;
            node.attrs.insert(key.into(), quoted(String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
    let mut chain = chain.to_vec();
    chain.push(path.to_path_buf());
    diagnostics.extend(imports(&mut workflow, base, &chain)?);
    diagnostics.extend(validate::workflow(&workflow));
    Ok(Loaded { workflow: Some(workflow), diagnostics })
}

/// What a node that imports a workflow may have besides import, which its nodes take
const IMPORT_DEFAULTS: [&str; 7] =
    ["model", "provider", "reasoning_effort", "fidelity", "max_retries", "thread_id", "agent"];
/// Graph attributes of an imported workflow that its nodes take, when they do not say it themselves
const NODE_DEFAULTS: [(&str, &str); 9] = [
    ("max_node_visits", "max_visits"),
    ("default_max_retries", "max_retries"),
    ("retry_target", "retry_target"),
    ("fallback_retry_target", "fallback_retry_target"),
    ("on_failure", "on_failure"),
    ("pi.extensions", "pi.extensions"),
    ("pi.skills", "pi.skills"),
    ("pi.mcp", "pi.mcp"),
    ("agent", "agent"),
];
/// Node attributes that name another node of the workflow
const NODE_REFS: [&str; 3] = ["retry_target", "fallback_retry_target", "human.default_choice"];

/// The file of a workflow, else the same with .fabro for .dot or the other way, if only that one is there
fn workflow_file(path: PathBuf) -> PathBuf {
    if path.exists() {
        return path;
    }
    for (ext, other) in [("dot", "fabro"), ("fabro", "dot")] {
        if path.extension().is_some_and(|e| e == ext) && path.with_extension(other).exists() {
            return path.with_extension(other);
        }
    }
    path
}

/// Copy in the workflows that nodes import (import="file"): edges into the node lead to the first step
/// of the workflow, whose exit leads back to the node, which passes the outcome on
fn imports(workflow: &mut Workflow, base: &Path, chain: &[PathBuf]) -> Result<Vec<Diagnostic>, String> {
    let mut out = vec![];
    let ids: Vec<String> = workflow.nodes.keys().cloned().collect();
    for id in ids {
        let node = &mut workflow.nodes[&id];
        let Some(reference) = text(&node.attrs, "import") else { continue };
        node.kind = "conditional";
        let line = node.line;
        let mut fail = |message: String| out.push(Diagnostic::error(format!("\"{id}\": {message}"), line));
        let allowed = || ["import", "label", "shape", "class"].into_iter().chain(IMPORT_DEFAULTS);
        let extra: Vec<&str> =
            node.attrs.keys().map(String::as_str).filter(|key| !allowed().any(|a| a == *key)).collect();
        if !extra.is_empty() {
            let allowed: Vec<&str> = allowed().skip(1).collect();
            fail(format!("{} not allowed on an import (allowed: {})", extra.join(", "), allowed.join(", ")));
            continue;
        }
        let named = if reference.starts_with('@') { reference.clone() } else { format!("@{reference}") };
        let path = workflow_file(normal(&file_named(&named, base)));
        if !path.is_file() {
            fail(format!("file {reference} not found"));
            continue;
        }
        if chain.contains(&path) {
            let names: Vec<String> = chain
                .iter()
                .chain([&path])
                .map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
                .collect();
            fail(format!("import cycle ({})", names.join(" → ")));
            continue;
        }
        // as agent-fab, it ends at a file of an import that it cannot read
        let child = load_file(&path, chain)?;
        let errors: Vec<&Diagnostic> = child.diagnostics.iter().filter(|d| d.error).collect();
        for d in &errors {
            let at = if d.line > 0 { format!(" line {}", d.line) } else { String::new() };
            fail(format!("{reference}{at}: {}", d.message));
        }
        let (Some(child), true) = (child.workflow, errors.is_empty()) else { continue };
        if let Err(why) = import(workflow, &id, child) {
            out.push(Diagnostic::error(format!("\"{id}\": {reference}: {why}"), line));
        }
    }
    Ok(out)
}

fn quoted(text: String) -> Value {
    Value { text, quoted: true }
}

/// Copy `child` in at the node `at` that imports it (src/workflow/subflow.ts)
fn import(parent: &mut Workflow, at: &str, child: Workflow) -> Result<(), String> {
    let start = child.nodes.values().find(|n| n.kind == "start").map(|n| n.id.clone()).unwrap_or_default();
    let exit = child.nodes.values().find(|n| n.kind == "exit").map(|n| n.id.clone()).unwrap_or_default();
    let first: Vec<&Edge> = child.outgoing(&start).collect();
    if first.len() != 1
        || first[0].condition_text.is_some()
        || child.nodes.get(&first[0].to).is_some_and(|n| n.kind == "exit")
    {
        return Err("the imported workflow must lead from its start to its first step with one plain edge".into());
    }
    let id = |child_id: &str| format!("{at}.{child_id}");
    if let Some(clash) = child.nodes.keys().map(|k| id(k)).find(|x| parent.nodes.contains_key(x)) {
        return Err(format!("node \"{clash}\" exists already"));
    }
    let placeholder = &parent.nodes[at];
    let defaults: Vec<(&str, Value)> =
        IMPORT_DEFAULTS.iter().filter_map(|key| Some((*key, placeholder.attrs.get(*key)?.clone()))).collect();
    let classes: Vec<String> = placeholder.classes.iter().cloned().chain([at.to_string()]).collect();
    let line = placeholder.line;
    let entry = id(&first[0].to);
    // what led to the node leads to the first step
    for edge in &mut parent.edges {
        if edge.to == at {
            edge.to = entry.clone();
        }
    }
    for node in parent.nodes.values_mut() {
        for key in NODE_REFS {
            if text(&node.attrs, key).as_deref() == Some(at) {
                node.attrs.insert(key.into(), quoted(entry.clone()));
            }
        }
    }
    for key in ["retry_target", "fallback_retry_target"] {
        if text(&parent.attrs, key).as_deref() == Some(at) {
            parent.attrs.insert(key.into(), quoted(entry.clone()));
        }
    }
    let fidelity = text(&child.attrs, "default_fidelity");
    let thread = text(&child.attrs, "default_thread");
    let thread_default = defaults.iter().any(|(key, _)| *key == "thread_id");
    for node in child.nodes.values() {
        if node.id == exit || node.id == start {
            continue;
        }
        let mut attrs = node.attrs.clone();
        for (key, value) in &defaults {
            // a thread is for agent nodes; a prompt node is always a session of its own
            let applies = if *key == "thread_id" { node.kind == "agent" } else { node.llm() };
            if applies && !attrs.contains_key(*key) {
                attrs.insert(key.to_string(), value.clone());
            }
        }
        for (graph_key, node_key) in NODE_DEFAULTS {
            if let Some(value) = child.attrs.get(graph_key)
                && !attrs.contains_key(node_key)
            {
                attrs.insert(node_key.into(), value.clone());
            }
        }
        // the copies keep their own fidelity and threads; one with the parent only by the import's thread_id
        if node.llm() {
            let own = text(&attrs, "fidelity").or(fidelity.clone()).unwrap_or_else(|| "compact".into());
            attrs.insert("fidelity".into(), quoted(own.clone()));
            let thread_id = text(&node.attrs, "thread_id");
            if node.kind == "agent" && own == "full" && thread_id.is_none() && !thread_default {
                attrs.insert("thread_id".into(), quoted(id(thread.as_deref().unwrap_or("__run__"))));
            } else if let Some(thread_id) = thread_id {
                attrs.insert("thread_id".into(), quoted(id(&thread_id)));
            }
        }
        for key in NODE_REFS {
            let Some(target) = text(&attrs, key) else { continue };
            if target == start {
                attrs.insert(key.into(), quoted(entry.clone()));
            } else if target == exit {
                // a gate's default to the exit ends the import; a retry at the exit is none
                if key == "human.default_choice" {
                    attrs.insert(key.into(), quoted(at.into()));
                } else {
                    attrs.shift_remove(key);
                }
            } else {
                attrs.insert(key.into(), quoted(id(&target)));
            }
        }
        let mut node_classes = node.classes.clone();
        for class in &classes {
            if !node_classes.contains(class) {
                node_classes.push(class.clone());
            }
        }
        let copy = Node {
            id: id(&node.id),
            kind: node.kind,
            shape: node.shape.clone(),
            classes: node_classes,
            attrs,
            line,
            unknown_type: node.unknown_type.clone(),
        };
        parent.nodes.insert(copy.id.clone(), copy);
    }
    for edge in &child.edges {
        if edge.from == exit || edge.from == start || !child.nodes.contains_key(&edge.from) {
            continue;
        }
        let mut copy = edge.clone();
        copy.from = id(&edge.from);
        copy.to = if edge.to == exit { at.into() } else { id(&edge.to) };
        copy.line = line;
        copy.thread_id = edge.thread_id.as_deref().map(id);
        if let Some(condition) = &edge.condition
            && !condition.label_nodes().is_empty()
        {
            copy.condition = Some(condition.renamed(&id));
        }
        parent.edges.push(copy);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_durations_as_agent_fab() {
        for (text, ms) in
            [("900s", Some(900_000.0)), ("15 m", Some(900_000.0)), ("1.5h", Some(5_400_000.0)), ("250ms", Some(250.0))]
        {
            assert_eq!(duration(text), ms, "{text}");
        }
        for text in ["", "m", "1.", "1.2.3", "-1", "1 day", "1x"] {
            assert_eq!(duration(text), None, "{text}");
        }
    }
}
