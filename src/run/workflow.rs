//! The workflows that a ticket can run: the repo's own in .board/workflows, then agent-fab's, found by name as
//! agent-fab finds them. And what Petri needs changed in one before it takes it, as agent-fab's workflows have
//! what Fabro does not: attributes of their own, and nodes whose every edge has a condition.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use frontend_attractor::dot::{AstValue, Attr, DotGraph, Statement, parse};
use regex::Regex;
use runtime::frontend::FileSource;

/// The workflow of a ticket that names none
pub const DEFAULT: &str = "implement-ticket";

/// agent-fab's own attributes, which Petri is to carry without reading: this program reads them
const OWN: [&str; 3] = ["budget", "budget_steer", "version"];

/// The script of the node that ends a run where no edge leads on
pub const DEAD_END: &str = "agent-fab:no-edge";

const DEAD_END_PREFIX: &str = "agent_fab_no_edge_";

macro_rules! bundled {
    ($($name:literal),* $(,)?) => {
        [$(($name, include_str!(concat!("../../workflows/", $name)))),*]
    };
}

/// agent-fab's ticket workflows with all that they name, as agent-fab has them
const BUNDLED: [(&str, &str); 21] = bundled![
    "implement-ticket.dot",
    "quick-ticket.dot",
    "thorough-ticket.dot",
    "research-ticket.dot",
    "audit-ticket.dot",
    "versions-ticket.dot",
    "prompts/ticket/audit.md",
    "prompts/ticket/feature-audit-review.md",
    "prompts/ticket/feature-audit.md",
    "prompts/ticket/implement.md",
    "prompts/ticket/next-version.md",
    "prompts/ticket/research-review.md",
    "prompts/ticket/research.md",
    "prompts/ticket/review.md",
    "prompts/ticket/second-review.md",
    "scripts/check.sh",
    "scripts/ticket/check-audit.sh",
    "scripts/ticket/check-research.sh",
    "scripts/ticket/find-spec.sh",
    "scripts/ticket/next-audit.sh",
    "scripts/ticket/resolve.sh",
];

/// Where a workflow and the files it names with @ are
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The repo's .board/workflows
    Repo(PathBuf),
    Bundled,
}

impl Source {
    /// A file beside the workflow
    pub fn read(&self, path: &str) -> Option<String> {
        match self {
            Source::Repo(dir) => std::fs::read_to_string(dir.join(path)).ok(),
            Source::Bundled => BUNDLED.iter().find(|(name, _)| *name == path).map(|(_, text)| (*text).into()),
        }
    }
}

/// Its files as Petri reads them
pub struct Files<'a>(pub &'a Source);

impl FileSource for Files<'_> {
    fn read(&self, path: &str) -> Option<String> {
        // Petri drops a line break at the end of a template
        self.0.read(path).map(|text| format!("{text}\n"))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Workflow {
    /// Its file's name without .dot
    pub name: String,
    /// Its file's name
    pub file: String,
    pub source: Source,
    pub text: String,
}

struct Found {
    workflow: Workflow,
    graph: Option<String>,
    parsed: Result<bool, String>,
}

/// "quick-ticket", "QuickTicket" and "quick ticket" are the same name
fn key(name: &str) -> String {
    name.to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect()
}

/// The repo's workflows, then those of agent-fab whose names it does not have
fn all(repo: &Path) -> Vec<Found> {
    let mut found = vec![];
    let dir = repo.join(".board").join("workflows");
    let entries = std::fs::read_dir(&dir).into_iter().flatten().flatten();
    let mut files: Vec<String> = entries.filter_map(|entry| entry.file_name().into_string().ok()).collect();
    files.sort();
    let stem = |file: &str| file.strip_suffix(".dot").or_else(|| file.strip_suffix(".fabro")).map(String::from);
    for file in files {
        let (Some(name), Ok(text)) = (stem(&file), std::fs::read_to_string(dir.join(&file))) else { continue };
        found.push(Workflow { name, file, source: Source::Repo(dir.clone()), text });
    }
    let own: BTreeSet<String> = found.iter().map(|workflow| workflow.name.clone()).collect();
    let mut bundled = BUNDLED;
    // as agent-fab lists a directory
    bundled.sort_by_key(|(file, _)| *file);
    for (file, text) in bundled {
        let Some(name) = file.strip_suffix(".dot").filter(|name| !name.contains('/') && !own.contains(*name)) else {
            continue;
        };
        found.push(Workflow { name: name.into(), file: file.into(), source: Source::Bundled, text: text.into() });
    }
    found.into_iter().map(read).collect()
}

fn read(workflow: Workflow) -> Found {
    match parse(&workflow.file, &workflow.text) {
        Ok(dot) => Found { graph: Some(dot.name.name.clone()), parsed: Ok(takes_ticket(&dot)), workflow },
        Err(why) => Found { graph: None, parsed: Err(why.to_string()), workflow },
    }
}

/// Whether it asks for {{ inputs.ticket }}, in its goal or stylesheet or in a node's prompt or script
fn takes_ticket(dot: &DotGraph) -> bool {
    static TICKET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\{\s*inputs\.ticket\s*\}\}").unwrap());
    let mut takes = false;
    walk(&dot.statements, &mut |statement| {
        let attrs: &[Attr] = match statement {
            Statement::GraphAttrs(attrs) | Statement::NodeDefaults(attrs) => attrs,
            Statement::Node(node) => node.attrs.as_deref().unwrap_or_default(),
            Statement::GraphAttr(attr) => std::slice::from_ref(attr),
            _ => &[],
        };
        let named = ["goal", "model_stylesheet", "prompt", "script"];
        let text = |attr: &&Attr| named.contains(&attr.key.as_str()).then(|| attr.value.as_text());
        takes |= attrs.iter().filter_map(|attr| text(&attr)).any(|text| TICKET.is_match(&text));
    });
    takes
}

fn walk<'a>(statements: &'a [Statement], each: &mut impl FnMut(&'a Statement)) {
    for statement in statements {
        each(statement);
        if let Statement::Subgraph(subgraph) = statement {
            walk(&subgraph.statements, each);
        }
    }
}

/// The ticket workflow of this name, as agent-fab finds it
pub fn find(repo: &Path, name: &str) -> Result<Workflow, String> {
    let mut all = all(repo);
    let by_file: Vec<usize> = (0..all.len()).filter(|at| key(&all[*at].workflow.name) == key(name)).collect();
    // a copy under another file name may still have the graph name of its original: the file name wins
    let named = if by_file.is_empty() {
        let graph = |at: &usize| all[*at].graph.as_deref().is_some_and(|graph| key(graph) == key(name));
        (0..all.len()).filter(graph).collect()
    } else {
        by_file
    };
    let takes = named.iter().find(|at| all[**at].parsed == Ok(true));
    let Some(&at) = takes.or_else(|| named.iter().find(|at| all[**at].parsed.is_err())) else {
        let mut tickets: Vec<&str> =
            all.iter().filter(|found| found.parsed == Ok(true)).map(|found| &*found.workflow.name).collect();
        tickets.dedup();
        let what = if named.is_empty() { "no workflow" } else { "workflow" };
        let takes = if named.is_empty() { "" } else { " takes no ticket" };
        return Err(format!("{what} {name}{takes}; there are {}", tickets.join(", ")));
    };
    let found = all.swap_remove(at);
    match found.parsed {
        Err(why) => Err(format!("workflow {} is invalid: {why}", found.workflow.name)),
        Ok(_) => Ok(found.workflow),
    }
}

/// What this program does at the nodes beyond what Petri does
#[derive(Debug, Default, PartialEq)]
pub struct Extras {
    /// How long the run may take, in ms
    pub budget_ms: Option<u64>,
    /// Whether the agent is told when the budget is used up
    pub budget_steer: bool,
    /// The nodes that publish a version when they succeed
    pub versions: BTreeSet<String>,
    /// The nodes with a limit of visits of their own
    pub limits: BTreeSet<String>,
}

/// The workflow as Petri takes it, and what this program reads of it itself
pub fn adapted(workflow: &Workflow) -> Result<(String, Extras), String> {
    let text = &workflow.text;
    let dot = parse(&workflow.file, text).map_err(|why| why.to_string())?;
    let mut edits: Vec<(usize, usize, String)> = vec![];
    let mut extras = Extras::default();
    let mut ways = Ways::default();
    let offsets = Offsets::new(text);
    scan(&dot.statements, &Scope::default(), true, &mut BTreeSet::new(), &mut |found| match found {
        Seen::Own(attr) => {
            let start = offsets.of(attr.span.line, attr.span.column);
            // the key as written: quoted or not
            let written = if text[start..].starts_with('"') { attr.key.len() + 2 } else { attr.key.len() };
            edits.push((start, start + written, format!("\"x.{}\"", attr.key)));
        }
        Seen::Setting(attr, on) => {
            let yes = matches!(&attr.value, AstValue::Bool(true)) || attr.value.as_text() == "true";
            match (attr.key.as_str(), on) {
                ("budget", On::Top) => extras.budget_ms = duration(&attr.value.as_text()),
                ("budget_steer", On::Top) => extras.budget_steer = yes,
                ("version", On::Node(node)) if yes => drop(extras.versions.insert(node.into())),
                ("version", On::Node(node)) => drop(extras.versions.remove(node)),
                ("max_visits", On::Node(node)) => drop(extras.limits.insert(node.into())),
                _ => {}
            }
        }
        Seen::Node(id, shape) => {
            ways.nodes.entry(id.into()).or_default();
            if let Some(shape) = shape {
                ways.shapes.insert(id.into(), shape);
            }
        }
        Seen::Edge(from, to, conditioned) => {
            ways.nodes.entry(from.into()).or_default().push(conditioned);
            ways.nodes.entry(to.into()).or_default();
        }
    });
    edits.sort_by_key(|(start, ..)| *start);
    let mut adapted = String::new();
    let mut at = 0;
    for (start, end, with) in edits {
        adapted.push_str(&text[at..start]);
        adapted.push_str(&with);
        at = end;
    }
    adapted.push_str(&text[at..]);

    let dead_ends: Vec<&String> = ways
        .nodes
        .iter()
        .filter(|(_, edges)| !edges.is_empty() && edges.iter().all(|c| *c))
        .map(|(id, _)| id)
        .collect();
    if let (false, Some(exit)) = (dead_ends.is_empty(), ways.exit()) {
        let end = adapted.rfind('}').ok_or("The workflow has no end")?;
        let mut more =
            String::from("\n    // by agent-fab-rs: where no edge leads on, the run fails, as in agent-fab\n");
        for node in dead_ends {
            let dead = format!("{DEAD_END_PREFIX}{node}");
            more += &format!(
                "    {dead} [shape=parallelogram, label=\"No matching edge\", script=\"@{DEAD_END}\", on_failure=\"exit\"]\n    \
                 {node} -> {dead}\n    {dead} -> {exit}\n"
            );
        }
        adapted.insert_str(end, &more);
    }
    Ok((adapted, extras))
}

/// The edges of each node, whether each has a condition
#[derive(Default)]
struct Ways {
    nodes: BTreeMap<String, Vec<bool>>,
    shapes: HashMap<String, String>,
}

impl Ways {
    /// The node a run ends at
    fn exit(&self) -> Option<&str> {
        let by_shape = self.shapes.iter().find(|(_, shape)| *shape == "Msquare").map(|(id, _)| id.as_str());
        let by_name = || ["exit", "Exit", "end", "End"].into_iter().find(|id| self.nodes.contains_key(*id));
        by_shape.or_else(by_name)
    }
}

enum Seen<'a> {
    /// One of agent-fab's own attributes, where it is written
    Own(&'a Attr),
    /// One of them, and what it is for
    Setting(&'a Attr, On<'a>),
    Node(&'a str, Option<String>),
    Edge(&'a str, &'a str, bool),
}

enum On<'a> {
    /// The graph itself, not a subgraph
    Top,
    Node(&'a str),
    Other,
}

/// The defaults of a scope
#[derive(Clone, Default)]
struct Scope<'a> {
    node: Vec<&'a Attr>,
    edge: Vec<&'a Attr>,
}

fn is_own(attr: &&Attr) -> bool {
    OWN.contains(&attr.key.as_str())
}

/// seen: the nodes so far, as one that first shows up in an edge has the defaults of its scope, too
fn scan<'a>(
    statements: &'a [Statement],
    outer: &Scope<'a>,
    top: bool,
    seen: &mut BTreeSet<&'a str>,
    each: &mut impl FnMut(Seen<'a>),
) {
    let mut scope = outer.clone();
    let value = |attrs: &[&'a Attr], key: &str| attrs.iter().rev().find(|a| a.key == key).map(|a| a.value.as_text());
    for statement in statements {
        let attrs: Vec<&'a Attr> = match statement {
            Statement::GraphAttrs(attrs) | Statement::NodeDefaults(attrs) | Statement::EdgeDefaults(attrs) => {
                attrs.iter().collect()
            }
            Statement::GraphAttr(attr) => vec![attr],
            Statement::Node(node) => node.attrs.iter().flatten().collect(),
            Statement::Edge(edge) => edge.attrs.iter().flatten().collect(),
            Statement::Subgraph(_) => vec![],
        };
        attrs.iter().copied().filter(is_own).for_each(|attr| each(Seen::Own(attr)));
        match statement {
            Statement::GraphAttrs(_) | Statement::GraphAttr(_) => {
                for attr in attrs.iter().copied().filter(is_own) {
                    each(Seen::Setting(attr, if top { On::Top } else { On::Other }));
                }
            }
            Statement::NodeDefaults(_) => scope.node.extend(attrs),
            Statement::EdgeDefaults(_) => scope.edge.extend(attrs),
            Statement::Subgraph(subgraph) => scan(&subgraph.statements, &scope, false, seen, each),
            Statement::Node(node) => {
                let id = node.id.name.as_str();
                // a default of the scope is the node's, too, unless it has its own
                let all: Vec<&'a Attr> = scope.node.iter().copied().chain(attrs).collect();
                node_settings(id, &all, each);
                seen.insert(id);
            }
            Statement::Edge(edge) => {
                let all: Vec<&'a Attr> = scope.edge.iter().copied().chain(attrs).collect();
                let conditioned = value(&all, "condition").is_some_and(|c| !c.trim().is_empty());
                for node in &edge.nodes {
                    if seen.insert(&node.name) {
                        node_settings(&node.name, &scope.node, each);
                    }
                }
                for pair in edge.nodes.windows(2) {
                    each(Seen::Edge(&pair[0].name, &pair[1].name, conditioned));
                }
            }
        }
    }
}

/// What a node's attributes, its own and those of its scope, say to this program
fn node_settings<'a>(id: &'a str, all: &[&'a Attr], each: &mut impl FnMut(Seen<'a>)) {
    let last = |key: &str| all.iter().rev().find(|a| a.key == key).copied();
    for key in ["version", "max_visits"] {
        if let Some(attr) = last(key) {
            each(Seen::Setting(attr, On::Node(id)));
        }
    }
    each(Seen::Node(id, last("shape").map(|shape| shape.value.as_text())));
}

/// Byte offsets of the lines, as Petri counts lines and columns: by character, from 1
struct Offsets<'a> {
    text: &'a str,
    lines: Vec<usize>,
}

impl<'a> Offsets<'a> {
    fn new(text: &'a str) -> Self {
        let lines = std::iter::once(0).chain(text.match_indices('\n').map(|(at, _)| at + 1)).collect();
        Offsets { text, lines }
    }

    fn of(&self, line: u32, column: u32) -> usize {
        let start = self.lines.get(line as usize - 1).copied().unwrap_or(self.text.len());
        let rest = &self.text[start..];
        start + rest.char_indices().nth(column as usize - 1).map_or(rest.len(), |(at, _)| at)
    }
}

/// "60m", "1.5h", "90" (seconds), as agent-fab reads a duration
pub fn duration(text: &str) -> Option<u64> {
    static DURATION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*(\d+(?:\.\d+)?)\s*(ms|s|m|h|d)?\s*$").unwrap());
    let found = DURATION.captures(text)?;
    let unit = match found.get(2).map_or("s", |unit| unit.as_str()) {
        "ms" => 1.0,
        "s" => 1e3,
        "m" => 60e3,
        "h" => 3600e3,
        _ => 86400e3,
    };
    Some((found[1].parse::<f64>().ok()? * unit) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own(text: &str) -> Workflow {
        Workflow { name: "w".into(), file: "w.dot".into(), source: Source::Bundled, text: text.into() }
    }

    #[test]
    fn finds_the_repo_s_own_first_and_then_by_graph_name() {
        let dir = tempfile::tempdir().unwrap();
        let workflows = dir.path().join(".board/workflows");
        std::fs::create_dir_all(&workflows).unwrap();
        let ticket = "goal=\"{{ inputs.ticket }}\"";
        std::fs::write(workflows.join("quick-ticket.dot"), format!("digraph Mine {{ graph [{ticket}] }}")).unwrap();
        std::fs::write(workflows.join("copy.dot"), format!("digraph Special {{ graph [{ticket}] }}")).unwrap();
        std::fs::write(workflows.join("plain.dot"), "digraph Plain { a -> b }").unwrap();
        std::fs::write(workflows.join("broken.dot"), "digraph {").unwrap();

        let quick = find(dir.path(), "Quick Ticket").unwrap();
        assert_eq!((quick.source, quick.text.contains("Mine")), (Source::Repo(workflows), true));
        assert_eq!(find(dir.path(), "special").unwrap().name, "copy");
        assert_eq!(find(dir.path(), "thorough-ticket").unwrap().source, Source::Bundled);
        let refused = |name: &str| find(dir.path(), name).unwrap_err();
        assert!(refused("plain").starts_with("workflow plain takes no ticket; there are copy, quick-ticket, "));
        assert!(refused("nothing").starts_with("no workflow nothing; there are "));
        assert!(refused("broken").starts_with("workflow broken is invalid: "));
    }

    #[test]
    fn gives_petri_what_it_takes_and_keeps_the_rest() {
        let text = "digraph V {\n  graph [budget=\"2m\", \"budget_steer\"=true]\n  node [version=true]\n  \
                    exit [shape=Msquare]\n  a [prompt=\"ä\", version=false]\n  b [script=\"x\"]\n  \
                    c [max_visits=2]\n  start -> a -> b\n  b -> c [condition=\"outcome=succeeded\"]\n  \
                    c -> exit [condition=\"outcome=succeeded\"]\n}\n";
        let (adapted, extras) = adapted(&own(text)).unwrap();
        assert!(adapted.contains("graph [\"x.budget\"=\"2m\", \"x.budget_steer\"=true]"), "{adapted}");
        assert!(
            adapted.contains("node [\"x.version\"=true]") && adapted.contains("a [prompt=\"ä\", \"x.version\"=false]")
        );
        let expected = Extras {
            budget_ms: Some(120_000),
            budget_steer: true,
            versions: ["b", "c", "exit", "start"].map(String::from).into(),
            limits: ["c".to_string()].into(),
        };
        assert_eq!(extras, expected);
        // b and c have only edges with a condition: where none holds, the run ends as in agent-fab
        for node in ["b", "c"] {
            let dead = format!("{DEAD_END_PREFIX}{node}");
            assert!(adapted.contains(&format!("{node} -> {dead}\n    {dead} -> exit\n")), "{adapted}");
        }
        assert!(!adapted.contains(&format!("{DEAD_END_PREFIX}a")));
    }

    #[test]
    fn reads_a_duration_as_agent_fab_does() {
        assert_eq!(
            ["60m", "1.5h", "90", " 2 s ", "500ms", "1d"].map(duration),
            [Some(3_600_000), Some(5_400_000), Some(90_000), Some(2000), Some(500), Some(86_400_000)]
        );
        assert_eq!(["", "1h30m", "m", "-1m"].map(duration), [None; 4]);
    }
}
