//! The workflows that a ticket can run: the repo's own in .board/workflows, then agent-fab's, found by name as
//! agent-fab finds them. And what Petri needs changed in one before it takes it, as agent-fab's workflows have
//! what Fabro does not: attributes of their own, and nodes whose every edge has a condition.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use frontend_attractor::dot::{AstValue, Attr, DotGraph, Statement, parse};
use regex::Regex;
use runtime::frontend::FileSource;

/// The workflow of a ticket that names none
pub const DEFAULT: &str = "implement-ticket";

/// agent-fab's own attributes, which Petri is to carry without reading: this program reads them
const OWN: [&str; 4] = ["budget", "budget_steer", "version", "phase"];

/// The script of the node that ends a run where no edge leads on
pub const DEAD_END: &str = "agent-fab:no-edge";

/// The label of the edge from a dead end to the retry target of its node
pub const RETRY: &str = "agent-fab:retry";

/// Where a failed stage goes when no edge of its own takes it, as agent-fab reads them: the node's first, then
/// the graph's
const RETRY_TARGETS: [&str; 2] = ["retry_target", "fallback_retry_target"];

pub const DEAD_END_PREFIX: &str = "agent_fab_no_edge_";

/// Where a workflow and the files it names with @ are
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The repo's .board/workflows
    Repo(PathBuf),
    Bundled,
}

impl Source {
    /// A file beside the workflow, or in the home directory for ~/, as agent-fab reads them
    pub fn read(&self, path: &str) -> Option<String> {
        if let Some(path) = path.strip_prefix("~/") {
            return std::fs::read_to_string(std::env::home_dir()?.join(path)).ok();
        }
        match self {
            Source::Repo(dir) => std::fs::read_to_string(dir.join(path)).ok(),
            Source::Bundled => {
                crate::bundled::FILES.iter().find(|(name, _)| *name == path).map(|(_, text)| (*text).into())
            }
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

impl Workflow {
    /// Its file: in the repo, or bundled: for one of this program, which agent-fab has where it is installed
    pub fn path(&self) -> PathBuf {
        match &self.source {
            Source::Repo(dir) => dir.join(&self.file),
            Source::Bundled => PathBuf::from(format!("bundled:{}", self.file)),
        }
    }
}

/// The workflow of a run, by the path that the board has of it: a file, or bundled: one of this program.
/// None when it is not there
pub fn at(path: &str) -> Option<Workflow> {
    if let Some(file) = path.strip_prefix("bundled:") {
        let (file, text) = crate::bundled::FILES.iter().find(|(name, _)| *name == file)?;
        let name = file.strip_suffix(".dot").unwrap_or(file).to_string();
        return Some(Workflow { name, file: (*file).into(), source: Source::Bundled, text: (*text).into() });
    }
    let path = Path::new(path);
    let text = std::fs::read_to_string(path).ok()?;
    let file = path.file_name()?.to_string_lossy().into_owned();
    let name = file.strip_suffix(".dot").or_else(|| file.strip_suffix(".fabro")).unwrap_or(&file).to_string();
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    Some(Workflow { name, file, source: Source::Repo(dir), text })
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
    let mut bundled = crate::bundled::FILES;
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
        Ok(dot) => {
            let takes = takes_ticket(&dot, &workflow.source);
            Found { graph: Some(dot.name.name.clone()), parsed: Ok(takes), workflow }
        }
        Err(why) => Found { graph: None, parsed: Err(why.to_string()), workflow },
    }
}

/// Whether it asks for {{ inputs.ticket }}, in its goal or stylesheet or in a node's prompt or script, also in
/// the file that one names with @
fn takes_ticket(dot: &DotGraph, source: &Source) -> bool {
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
        let text = |attr: &Attr| {
            let text = attr.value.as_text();
            let file = matches!(attr.key.as_str(), "prompt" | "script").then(|| text.strip_prefix('@')).flatten();
            file.map_or(Some(text.clone()), |path| source.read(path))
        };
        let asked = attrs.iter().filter(|attr| named.contains(&attr.key.as_str())).filter_map(text);
        takes |= asked.into_iter().any(|text| TICKET.is_match(&text));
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
#[cfg(test)]
pub fn adapted(workflow: &Workflow) -> Result<(String, Extras), String> {
    adapted_housed(workflow, &BTreeSet::new())
}

/// The same with the nodes of a workflow hung on (housed), the update's, which take nothing from the run's
/// graph, as graphAttrs in agent-fab's src/workflow/model.ts gives them none: no retry target, and no limit of
/// visits but their own. As Petri takes the smaller of a node's limit and the graph's, the graph's goes on each
/// of the other nodes then
pub fn adapted_housed(workflow: &Workflow, housed: &BTreeSet<String>) -> Result<(String, Extras), String> {
    let text = &workflow.text;
    let dot = parse(&workflow.file, text).map_err(|why| why.to_string())?;
    let mut edits: Vec<(usize, usize, String)> = vec![];
    let mut extras = Extras::default();
    let mut ways = Ways::default();
    let mut wrong: Vec<String> = vec![];
    // by node and for the graph (""): the retry targets in their order
    let mut retries: BTreeMap<String, [Option<String>; 2]> = BTreeMap::new();
    // the graph's limit of visits, where the nodes of a workflow hung on are not to have it
    let mut graph_limit: Option<String> = None;
    let offsets = Offsets::new(text);
    scan(&dot.statements, &Scope::default(), true, &mut BTreeSet::new(), &mut |found| match found {
        Seen::Own(attr) => {
            let start = offsets.of(attr.span.line, attr.span.column);
            // the key as written: quoted or not
            let written = if text[start..].starts_with('"') { attr.key.len() + 2 } else { attr.key.len() };
            edits.push((start, start + written, format!("\"x.{}\"", attr.key)));
        }
        Seen::Setting(attr, on) => {
            let yes = boolean(&attr.value);
            if attr.key == "max_node_visits" && matches!(on, On::Top) && !housed.is_empty() {
                let start = offsets.of(attr.span.line, attr.span.column);
                let written = if text[start..].starts_with('"') { attr.key.len() + 2 } else { attr.key.len() };
                edits.push((start, start + written, format!("\"x.{}\"", attr.key)));
                graph_limit = Some(attr.value.as_text());
            }
            let text = attr.value.as_text();
            // as agent-fab checks them; Petri does not see them
            match (attr.key.as_str(), on) {
                ("budget", On::Top) => match duration(&text).filter(|ms| *ms > 0) {
                    Some(ms) => extras.budget_ms = Some(ms),
                    None => wrong.push(format!("budget \"{text}\" is not a duration (e.g. 20m, 1h)")),
                },
                ("budget_steer", On::Top) => match yes {
                    Some(yes) => extras.budget_steer = yes,
                    None => wrong.push("Graph attribute budget_steer must be true or false".into()),
                },
                ("version", On::Node(node)) => match yes {
                    Some(true) => drop(extras.versions.insert(node.into())),
                    Some(false) => drop(extras.versions.remove(node)),
                    None => wrong.push(format!("\"{node}\": version must be true or false")),
                },
                ("max_visits", On::Node(node)) => drop(extras.limits.insert(node.into())),
                (key, On::Node(_) | On::Top) if RETRY_TARGETS.contains(&key) => {
                    let of = match on {
                        On::Node(node) => node,
                        _ => "",
                    };
                    let at = usize::from(key == RETRY_TARGETS[1]);
                    retries.entry(of.into()).or_default()[at] = Some(text).filter(|text| !text.trim().is_empty());
                }
                _ => {}
            }
        }
        Seen::Node(id, shape) => {
            ways.nodes.entry(id.into()).or_default();
            if let Some(shape) = shape {
                ways.shapes.insert(id.into(), shape);
            }
        }
        Seen::Edge(from, to, conditioned, freeform) => {
            ways.nodes.entry(from.into()).or_default().push(conditioned);
            if freeform || !conditioned {
                ways.answerable.insert(from.into());
            }
            ways.nodes.entry(to.into()).or_default();
        }
    });
    let exit = ways.exit().map(String::from);
    let without = ways.nodes.iter().find(|(id, edges)| edges.is_empty() && Some(*id) != exit.as_ref());
    wrong.extend(without.map(|(id, _)| format!("Node \"{id}\" has no outgoing edge")));
    // validate.ts: a gate offers its edges without a condition, or free text
    let gates = ways.shapes.iter().filter(|(id, shape)| *shape == "hexagon" && !ways.answerable.contains(*id));
    let mut gates: Vec<&String> = gates.map(|(id, _)| id).collect();
    gates.sort();
    wrong.extend(
        gates
            .into_iter()
            .map(|id| format!("Human gate \"{id}\" needs at least one option (edge label) or a freeform edge")),
    );
    if let Some(first) = wrong.into_iter().next() {
        return Err(first);
    }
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
        let end = closing_brace(&adapted).ok_or("The workflow has no end")?;
        let mut more =
            String::from("\n    // by agent-fab-rs: where no edge leads on, the run fails, as in agent-fab\n");
        let names = (1..).map(|n| format!("{DEAD_END_PREFIX}{n}")).filter(|name| !ways.nodes.contains_key(name));
        let graph = retries.get("").cloned().unwrap_or_default();
        for (node, dead) in dead_ends.into_iter().zip(names) {
            let own = retries.get(node).cloned().unwrap_or_default();
            let graph = if housed.contains(node) { Default::default() } else { graph.clone() };
            let retry = own.into_iter().chain(graph).flatten().next();
            let (node, exit) = (quoted_id(node), quoted_id(exit));
            // passed as often as its node is, which has its own limit
            more += &format!(
                "    {dead} [shape=parallelogram, label=\"No matching edge\", script=\"@{DEAD_END}\", on_failure=\"exit\", \
                 max_visits=500]\n    {node} -> {dead}\n    {dead} -> {exit}\n"
            );
            if let Some(retry) = retry {
                more += &format!("    {dead} -> {} [label=\"{RETRY}\"]\n", quoted_id(&retry));
            }
        }
        adapted.insert_str(end, &more);
    }
    if let Some(limit) = graph_limit {
        let end = closing_brace(&adapted).ok_or("The workflow has no end")?;
        let mut more =
            String::from("\n    // by agent-fab-rs: the graph's limit of visits, but not in what is hung on\n");
        let others = ways.nodes.keys().filter(|node| !housed.contains(*node) && !extras.limits.contains(*node));
        for node in others {
            more += &format!("    {} [max_visits={}]\n", quoted_id(node), quoted_id(&limit));
        }
        adapted.insert_str(end, &more);
    }
    Ok((adapted, extras))
}

/// What the start of a run that goes on where it stopped sets, for the edge to the node it stopped in
pub const RESUMED_AT: &str = "internal.resumed_at";

/// The weight of the edge to where a run goes on: above that of any edge of a workflow, so that it wins among
/// the start's edges whose conditions hold, too
const RESUMED_WEIGHT: u32 = u32::MAX;

/// The text that Petri gets for a run that goes on where it stopped: with the goal that the run has, and an edge
/// from the start to the node where it goes on, which it takes once the start sets RESUMED_AT to it. attrs: those
/// of the edge that led there, for the session the node goes on with. Without a node, it goes on at the start,
/// which runs again
pub fn resumed(text: &str, resume: &super::Resume) -> Result<String, String> {
    let goal = &resume.goal;
    // as agent-fab takes it: the goal as it is, not a template again
    let goal = if goal.contains('{') { format!("{{% raw %}}{goal}{{% endraw %}}") } else { goal.to_string() };
    let mut added = format!("    graph [goal={}]\n", quoted_id(&goal));
    if let Some(node) = &resume.at {
        let (start, attrs) = (&resume.start, &resume.attrs);
        // the node as a text of the condition, whatever is in its id
        let value = node.replace('\\', "\\\\").replace('"', "\\\"");
        let condition = quoted_id(&format!("{RESUMED_AT}=\"{value}\""));
        added +=
            &format!("    {} -> {} [condition={condition}, weight={RESUMED_WEIGHT}", quoted_id(start), quoted_id(node));
        for (key, value) in attrs {
            added += &format!(", {}={}", quoted_id(key), quoted_id(value));
        }
        added += "]\n";
    }
    let end = closing_brace(text).ok_or("The workflow has no end")?;
    let mut text = text.to_string();
    text.insert_str(end, &format!("\n    // by agent-fab-rs: the run goes on\n{added}"));
    Ok(text)
}

/// The script of the node where a run enters a workflow that agent-fab hangs on, such as the update
pub const ENTER: &str = "agent-fab:enter";
/// The script of the house node of such a workflow, where it ends
pub const HOUSE: &str = "agent-fab:house";

/// A workflow that a run goes through after its own, as the board has it hung on (the update)
pub struct Attach<'a> {
    /// The run's workflow as the board has it, with the update hung on
    pub workflow: &'a crate::workflow::Workflow,
    pub house: &'a str,
    /// The run's inputs and context, for the inputs of the workflow hung on
    pub inputs: &'a serde_json::Map<String, serde_json::Value>,
    pub context: &'a serde_json::Map<String, serde_json::Value>,
}

/// What a node of a workflow hung on has where it says nothing: agent-fab's defaults, not the run's graph's,
/// which Petri would take (graphAttrs in agent-fab's src/workflow/model.ts)
const NEUTRAL: [(&str, &str); 2] = [("on_failure", "route"), ("max_retries", "0")];

/// What the steps know of a workflow hung on at a house node
#[derive(Clone, Debug, PartialEq)]
pub struct House {
    pub name: String,
    /// Its goal, as its nodes see it
    pub goal: String,
    /// How the run's error begins when it fails in there, as attachedFailure in agent-fab's runner.ts says it
    pub failed: String,
    /// The model of each of its agent and prompt nodes: their own and their workflow's stylesheet's, never the
    /// run's, which Petri would give them (resolveModel in agent-fab's runner.ts)
    pub models: HashMap<String, Model>,
}

/// What pi is started with for a stage, where it says it
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    pub model: Option<String>,
    pub provider: Option<String>,
    pub reasoning_effort: Option<String>,
}

/// {{ inputs.x }} and {{ context.x }} of a run, as agent-fab renders the templates of a house node's inputs
fn render(
    template: &str,
    inputs: &serde_json::Map<String, serde_json::Value>,
    context: &serde_json::Map<String, serde_json::Value>,
) -> String {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\{\s*(inputs|context)\.([\w.-]+)\s*\}\}").unwrap());
    PLACE
        .replace_all(template, |found: &regex::Captures| {
            let from = if &found[1] == "inputs" { inputs } else { context };
            crate::node::js_string(from.get(&found[2]).filter(|v| !v.is_null()))
        })
        .into_owned()
}

/// The text of a workflow with one that agent-fab hangs on, for Petri: its nodes as the board has them, the
/// node where a run enters it and its house node as steps of this program, and the inputs that its nodes see
/// put in, as their values are when the run goes into it. at: where the run goes on; where that is not the
/// entry, an edge to the entry that the run does not take keeps Petri from finding the nodes before unreachable
pub fn with_house(text: &str, attach: &Attach, at: Option<&str>) -> Result<(String, House), String> {
    let model = attach.workflow;
    let house = attach.house;
    let sub = model.subflows.get(house).ok_or_else(|| format!("No workflow is hung on at {house}"))?;
    let values: Vec<(String, String)> = sub
        .inputs
        .iter()
        .map(|(key, template)| (key.clone(), render(template, attach.inputs, attach.context)))
        .collect();
    let mut seen = attach.inputs.clone();
    seen.extend(values.iter().map(|(key, value)| (key.clone(), value.as_str().into())));
    let goal = sub.goal.as_deref().map_or_else(
        || crate::node::js_string(attach.context.get("graph.goal")),
        |goal| render(goal, &seen, &serde_json::Map::new()),
    );
    // the inputs of the house and its goal in the texts of its nodes; those of the run are Petri's
    static INPUT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{\{\s*(?:inputs\.([\w.-]+)|(goal))\s*\}\}").unwrap());
    let put_in = |text: &str, shell: bool| {
        INPUT
            .replace_all(text, |found: &regex::Captures| {
                let value = match found.get(1) {
                    Some(key) => values.iter().find(|(k, _)| k == key.as_str()).map(|(_, value)| value),
                    None => Some(&goal),
                };
                let value = match value {
                    Some(value) if shell => super::quoted(value),
                    Some(value) => value.clone(),
                    None => return found[0].to_string(),
                };
                // a value is no template: Petri renders the text once more
                if value.contains('{') { format!("{{% raw %}}{value}{{% endraw %}}") } else { value }
            })
            .into_owned()
    };
    let attrs_of = |pairs: Vec<(String, String)>| {
        pairs
            .iter()
            .map(|(key, value)| format!("{}={}", quoted_id(key), quoted_id(value)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut added =
        format!("\n    // by agent-fab-rs: the {} at {}, as agent-fab hangs it on\n", sub.name, quoted_id(house));
    let label =
        |node: &crate::workflow::Node| crate::workflow::text(&node.attrs, "label").unwrap_or_else(|| node.id.clone());
    let house_node = model.nodes.get(house).ok_or_else(|| format!("No node {house}"))?;
    let own = vec![
        ("shape".into(), "parallelogram".into()),
        ("label".into(), label(house_node)),
        ("script".into(), format!("@{HOUSE}")),
    ];
    added += &format!("    {} [{}]\n", quoted_id(house), attrs_of(own));
    for node in model.nodes.values().filter(|node| node.scope.as_deref() == Some(house)) {
        let pairs: Vec<(String, String)> = if node.kind == "start" {
            vec![
                ("shape".into(), "parallelogram".into()),
                ("label".into(), label(node)),
                ("script".into(), format!("@{ENTER}")),
            ]
        } else {
            let mut pairs: Vec<(String, String)> = node
                .attrs
                .iter()
                .map(|(key, value)| {
                    let text = match key.as_str() {
                        "prompt" | "label" | "goal" => put_in(&value.text, false),
                        "script" => put_in(&value.text, true),
                        _ => value.text.clone(),
                    };
                    (key.clone(), text)
                })
                .collect();
            // what it does not say itself is not the run's graph's either, but agent-fab's default
            for (key, neutral) in NEUTRAL {
                if !node.attrs.contains_key(key) {
                    pairs.push((key.into(), neutral.into()));
                }
            }
            pairs
        };
        added += &format!("    {} [{}]\n", quoted_id(&node.id), attrs_of(pairs));
    }
    let inside = |id: &str| id == house || model.nodes.get(id).is_some_and(|n| n.scope.as_deref() == Some(house));
    for edge in model.edges.iter().filter(|edge| inside(&edge.from)) {
        let mut pairs: Vec<(String, String)> = edge.attrs.iter().map(|(k, v)| (k.clone(), v.text.clone())).collect();
        for (key, value) in [("condition", &edge.condition_text), ("thread_id", &edge.thread_id)] {
            if let (Some(value), Some(pair)) = (value, pairs.iter_mut().find(|(k, _)| k == key)) {
                pair.1 = value.clone();
            }
        }
        let attrs = if pairs.is_empty() { String::new() } else { format!(" [{}]", attrs_of(pairs)) };
        added += &format!("    {} -> {}{attrs}\n", quoted_id(&edge.from), quoted_id(&edge.to));
    }
    if at != Some(sub.entry.as_str()) {
        let start = model.nodes.values().find(|node| node.kind == "start" && node.scope.is_none());
        let start = start.ok_or("The workflow has no start node")?;
        let condition =
            quoted_id(&format!("{RESUMED_AT}=\"{}\"", sub.entry.replace('\\', "\\\\").replace('"', "\\\"")));
        added += &format!("    {} -> {} [condition={condition}]\n", quoted_id(&start.id), quoted_id(&sub.entry));
    }
    let end = closing_brace(text).ok_or("The workflow has no end")?;
    let mut text = text.to_string();
    text.insert_str(end, &added);
    let base = crate::node::js_string(attach.context.get("update_base"));
    let failed = format!("Update with {base} failed");
    let of = |node: &crate::workflow::Node, key: &str| crate::workflow::text(&node.attrs, key);
    let models = model
        .nodes
        .values()
        .filter(|node| node.scope.as_deref() == Some(house) && node.llm())
        .map(|node| {
            let own = Model {
                model: of(node, "model"),
                provider: of(node, "provider"),
                reasoning_effort: of(node, "reasoning_effort"),
            };
            (node.id.clone(), own)
        })
        .collect();
    Ok((text, House { name: sub.name.clone(), goal, failed, models }))
}

/// true or false, as agent-fab reads them: whatever the case
fn boolean(value: &AstValue) -> Option<bool> {
    match value {
        AstValue::Bool(yes) => Some(*yes),
        other => match other.as_text().trim().to_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
    }
}

/// A node's id as DOT takes it, whatever it is
fn quoted_id(id: &str) -> String {
    format!("\"{}\"", id.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Where the brace that ends the graph is: not one in a string or comment, nor after the graph
fn closing_brace(text: &str) -> Option<usize> {
    let mut depth = 0;
    let mut chars = text.char_indices().peekable();
    let mut line_start = true;
    while let Some((at, c)) = chars.next() {
        let starts_line = std::mem::replace(&mut line_start, c == '\n');
        match c {
            '"' => {
                while let Some((_, c)) = chars.next() {
                    match c {
                        '\\' => drop(chars.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '#' if starts_line => {
                chars.by_ref().find(|(_, c)| *c == '\n');
                line_start = true;
            }
            '/' if chars.peek().is_some_and(|(_, c)| *c == '/') => {
                chars.by_ref().find(|(_, c)| *c == '\n');
                line_start = true;
            }
            '/' if chars.peek().is_some_and(|(_, c)| *c == '*') => {
                chars.next();
                let mut star = false;
                for (_, c) in chars.by_ref() {
                    if star && c == '/' {
                        break;
                    }
                    star = c == '*';
                }
            }
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            ' ' | '\t' => line_start = starts_line,
            _ => {}
        }
    }
    None
}

/// The edges of each node, whether each has a condition
#[derive(Default)]
struct Ways {
    nodes: BTreeMap<String, Vec<bool>>,
    shapes: HashMap<String, String>,
    /// The nodes with an edge for the person: free text, or one without a condition
    answerable: HashSet<String>,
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
    /// From, to, whether it has a condition, and whether it is for free text
    Edge(&'a str, &'a str, bool, bool),
}

#[derive(Clone, Copy)]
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
                let read = |attr: &&Attr| {
                    is_own(attr) || RETRY_TARGETS.contains(&attr.key.as_str()) || attr.key == "max_node_visits"
                };
                for attr in attrs.iter().copied().filter(read) {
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
                let freeform = value(&all, "freeform").is_some_and(|f| f.trim() == "true");
                for node in &edge.nodes {
                    if seen.insert(&node.name) {
                        node_settings(&node.name, &scope.node, each);
                    }
                }
                for pair in edge.nodes.windows(2) {
                    each(Seen::Edge(&pair[0].name, &pair[1].name, conditioned, freeform));
                }
            }
        }
    }
}

/// What a node's attributes, its own and those of its scope, say to this program
fn node_settings<'a>(id: &'a str, all: &[&'a Attr], each: &mut impl FnMut(Seen<'a>)) {
    let last = |key: &str| all.iter().rev().find(|a| a.key == key).copied();
    for key in ["version", "max_visits", RETRY_TARGETS[0], RETRY_TARGETS[1]] {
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
        std::fs::create_dir_all(workflows.join("prompts")).unwrap();
        std::fs::write(workflows.join("prompts/mine.md"), "Build {{ inputs.ticket }}").unwrap();
        std::fs::write(workflows.join("by-file.dot"), "digraph F { a [prompt=\"@prompts/mine.md\"] }").unwrap();

        let quick = find(dir.path(), "Quick Ticket").unwrap();
        assert_eq!((quick.source, quick.text.contains("Mine")), (Source::Repo(workflows), true));
        assert_eq!(find(dir.path(), "special").unwrap().name, "copy");
        assert_eq!(find(dir.path(), "by-file").unwrap().name, "by-file");
        assert_eq!(find(dir.path(), "thorough-ticket").unwrap().source, Source::Bundled);
        let refused = |name: &str| find(dir.path(), name).unwrap_err();
        assert!(
            refused("plain").starts_with("workflow plain takes no ticket; there are by-file, copy, quick-ticket, ")
        );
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
        for (node, n) in [("b", 1), ("c", 2)] {
            let dead = format!("{DEAD_END_PREFIX}{n}");
            assert!(adapted.contains(&format!("\"{node}\" -> {dead}\n    {dead} -> \"exit\"\n")), "{adapted}");
        }
        assert!(!adapted.contains(&format!("{DEAD_END_PREFIX}3")));
    }

    #[test]
    fn keeps_the_run_s_graph_off_what_is_hung_on() {
        let text = "digraph W {\n  graph [max_node_visits=2, retry_target=a]\n  start [shape=Mdiamond]\n  \
                    exit [shape=Msquare]\n  a [script=x]\n  b [script=y, max_visits=5]\n  \"u/c\" [script=z]\n  \
                    start -> a -> b\n  b -> exit [condition=\"outcome=succeeded\"]\n  \
                    \"u/c\" -> exit [condition=\"outcome=succeeded\"]\n}\n";
        let housed = BTreeSet::from(["u/c".to_string()]);
        let (adapted, extras) = adapted_housed(&own(text), &housed).unwrap();
        // the graph's limit on the others, the own one stays, and nothing on what is hung on
        assert!(adapted.contains("graph [\"x.max_node_visits\"=2, retry_target=a]"), "{adapted}");
        for node in ["start", "exit", "a"] {
            assert!(adapted.contains(&format!("    \"{node}\" [max_visits=\"2\"]")), "{adapted}");
        }
        assert!(!adapted.contains("\"b\" [max_visits") && !adapted.contains("\"u/c\" [max_visits"));
        assert_eq!(extras.limits, BTreeSet::from(["b".to_string()]));
        // where no edge leads on: the graph's retry target for its own, not for what is hung on
        let retry = format!("[label=\"{RETRY}\"]");
        assert!(adapted.contains(&format!("    agent_fab_no_edge_1 -> \"a\" {retry}")), "{adapted}");
        assert!(!adapted.contains(&format!("agent_fab_no_edge_2 -> \"a\" {retry}")), "{adapted}");
        // without a workflow hung on, all is as before
        let (plain, _) = super::adapted(&own(text)).unwrap();
        assert!(plain.contains("graph [max_node_visits=2, retry_target=a]") && !plain.contains("max_visits=\"2\""));
    }

    #[test]
    fn hangs_on_an_update_with_its_own_models_and_values_that_are_no_templates() {
        let run = "digraph W {\n  graph [model_stylesheet=\"* { model: parent/m; }\"]\n  start [shape=Mdiamond]\n  \
                   exit [shape=Msquare]\n  start -> exit\n}\n";
        let update = "digraph U {\n  graph [model_stylesheet=\"#fix { model: child/m; }\"]\n  \
                      start [shape=Mdiamond]\n  exit [shape=Msquare]\n  fix [prompt=\"Fix {{ inputs.task }}\"]\n  \
                      look [prompt=\"Look\"]\n  say [shape=parallelogram, script=\"echo {{ inputs.task }}\"]\n  \
                      start -> fix -> look -> say -> exit\n}\n";
        let path = std::path::Path::new("w.dot");
        let mut model = crate::workflow::load(run, path, &[]).unwrap().workflow.unwrap();
        let loaded = crate::workflow::load(update, std::path::Path::new("u.dot"), &[]);
        assert!(crate::workflow::attach_update(&mut model, std::path::Path::new("u.dot"), loaded).is_empty());
        let inputs = serde_json::json!({ "task": "a {{ x }}" }).as_object().cloned().unwrap();
        let context = serde_json::json!({ "update_base": "main" }).as_object().cloned().unwrap();
        let attach = Attach { workflow: &model, house: "update", inputs: &inputs, context: &context };
        let (text, house) = with_house(run, &attach, None).unwrap();
        // the update's stylesheet is applied as it is copied in, and the run's is not its nodes'
        let own = |model: Option<&str>| Model { model: model.map(String::from), ..Model::default() };
        assert_eq!(house.models.get("update/fix"), Some(&own(Some("child/m"))));
        assert_eq!(house.models.get("update/look"), Some(&own(None)));
        // a value with a placeholder is put in once, also in a script
        assert!(text.contains(r#""prompt"="Fix {% raw %}a {{ x }}{% endraw %}""#), "{text}");
        assert!(text.contains(r#""script"="echo {% raw %}'a {{ x }}'{% endraw %}""#), "{text}");
    }

    #[test]
    fn ends_a_run_at_a_node_of_any_name() {
        let text = "digraph Q {\n  done [shape=Msquare, label=\"}\"]\n  \"run \\\"all\\\" tests\" [script=\"x\"] /* } */\n  \
                    start -> \"run \\\"all\\\" tests\"\n  \"run \\\"all\\\" tests\" -> done [condition=\"outcome=succeeded\"]\n}\n\
                    // after the graph: }\n";
        let (adapted, _) = adapted(&own(text)).unwrap();
        let dead = format!("{DEAD_END_PREFIX}1");
        let added =
            format!("    \"run \\\"all\\\" tests\" -> {dead}\n    {dead} -> \"done\"\n}}\n// after the graph: }}\n");
        assert!(adapted.ends_with(&added), "{adapted}");
        frontend_attractor::dot::parse("q.dot", &adapted).unwrap();
        let text = "digraph {\n  # }\n a [x=\"{\", y=\"\\\"}\"] // }\n/* } */}";
        assert_eq!(closing_brace(text), Some(text.len() - 1));
        // # is a comment only at the start of a line, as Petri reads it
        assert_eq!(closing_brace("digraph { # }\n}"), Some(12));
    }

    #[test]
    fn refuses_what_agent_fab_refuses() {
        let with = |graph: &str, node: &str| {
            let text = format!(
                "digraph W {{\n  graph [{graph}]\n  exit [shape=Msquare]\n  a [{node}]\n  start -> a -> exit\n}}\n"
            );
            adapted(&own(&text)).map(|(_, extras)| extras)
        };
        assert_eq!(with("budget=\"1h30m\"", "").unwrap_err(), "budget \"1h30m\" is not a duration (e.g. 20m, 1h)");
        assert_eq!(with("budget=\"0\"", "").unwrap_err(), "budget \"0\" is not a duration (e.g. 20m, 1h)");
        assert_eq!(with("budget_steer=maybe", "").unwrap_err(), "Graph attribute budget_steer must be true or false");
        assert_eq!(with("goal=x", "version=\"yes\"").unwrap_err(), "\"a\": version must be true or false");
        // whatever the case, as agent-fab reads it
        let extras = with("budget=\"5m\", budget_steer=\" TRUE \"", "version=False").unwrap();
        assert_eq!((extras.budget_ms, extras.budget_steer, extras.versions.len()), (Some(300_000), true, 0));
        assert!(with("goal=x", "version=\"True\"").unwrap().versions.contains("a"));
        let lost = own("digraph L {\n  exit [shape=Msquare]\n  start -> a\n  start -> exit\n}\n");
        assert_eq!(adapted(&lost).unwrap_err(), "Node \"a\" has no outgoing edge");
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
