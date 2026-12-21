//! What agent-fab says of a workflow (src/workflow/validate.ts): Fabro's rules and agent-fab's limits,
//! in its order and words

use std::collections::{HashSet, VecDeque};

use indexmap::IndexMap;

use super::{Edge, Node, Workflow, boolean, duration, text};

pub struct Diagnostic {
    pub error: bool,
    pub message: String,
    /// 0 when it is of no line
    pub line: usize,
}

impl Diagnostic {
    pub fn error(message: impl Into<String>, line: usize) -> Diagnostic {
        Diagnostic { error: true, message: message.into(), line }
    }

    pub fn warning(message: impl Into<String>, line: usize) -> Diagnostic {
        Diagnostic { error: false, message: message.into(), line }
    }
}

/// What the check says, in the order it says it
#[derive(Default)]
struct Says(Vec<Diagnostic>);

impl Says {
    fn error(&mut self, message: String, line: usize) {
        self.0.push(Diagnostic::error(message, line));
    }

    fn warning(&mut self, message: String, line: usize) {
        self.0.push(Diagnostic::warning(message, line));
    }
}

const FIDELITIES: [&str; 6] = ["full", "compact", "truncate", "summary:high", "summary:medium", "summary:low"];
const SUPPORTED: [&str; 8] =
    ["start", "exit", "agent", "prompt", "command", "human", "conditional", "stack.manager_loop"];
const PHASES: [&str; 3] = ["plan", "work", "verify"];
const RETRY_TARGETS: [&str; 2] = ["retry_target", "fallback_retry_target"];
/// agent-fab's own attributes for pi's extensions, skills and MCP
pub const PI_RESOURCES: [&str; 3] = ["pi.extensions", "pi.skills", "pi.mcp"];

pub fn workflow(workflow: &Workflow) -> Vec<Diagnostic> {
    let mut says = Says::default();
    let nodes: Vec<&Node> = workflow.nodes.values().collect();
    let starts: Vec<&Node> = nodes.iter().copied().filter(|n| n.kind == "start").collect();
    let exits = nodes.iter().filter(|n| n.kind == "exit").count();
    if starts.len() != 1 {
        says.error(format!("Exactly one start node required (shape=Mdiamond), found: {}", starts.len()), 0);
    }
    if exits != 1 {
        says.error(format!("Exactly one exit node required (shape=Msquare), found: {exits}"), 0);
    }
    for (id, line) in &workflow.undeclared {
        says.error(format!("Node \"{id}\" is used in an edge but never declared"), *line);
    }
    let kind = |id: &str| workflow.nodes.get(id).map(|n| n.kind);
    for edge in &workflow.edges {
        let (from, to, line) = (&edge.from, &edge.to, edge.line);
        if kind(to) == Some("start") {
            says.error(format!("Edge {from} -> {to}: the start node must not have incoming edges"), line);
        }
        if kind(from) == Some("exit") {
            says.error(format!("Edge {from} -> {to}: the exit node must not have outgoing edges"), line);
        }
        if let Some(why) = &edge.condition_error {
            says.error(why.clone(), line);
        }
        for id in edge.condition.iter().flat_map(|c| c.label_nodes()) {
            if !workflow.nodes.contains_key(&id) {
                says.error(format!("Edge {from} -> {to}: internal.label.{id} names no node of this workflow"), line);
            }
        }
        if let Some(fidelity) = text(&edge.attrs, "fidelity").filter(|f| !FIDELITIES.contains(&f.as_str())) {
            says.error(format!("Unknown fidelity \"{fidelity}\""), line);
        }
        if boolean(&edge.attrs, "loop_restart") == Some(true) {
            says.warning(format!("loop_restart is ignored in v1 ({from} -> {to})"), line);
        }
    }
    reachable(workflow, starts.first().copied(), &mut says);
    for node in &nodes {
        node_diagnostics(workflow, node, &mut says);
    }
    graph_diagnostics(workflow, &nodes, &mut says);
    says.0
}

/// Every node that the start leads to, by edges and retry targets
fn reachable(workflow: &Workflow, start: Option<&Node>, says: &mut Says) {
    let Some(start) = start else { return };
    let mut seen = HashSet::from([start.id.as_str()]);
    let mut queue = VecDeque::from([start.id.as_str()]);
    while let Some(id) = queue.pop_front() {
        let targets = workflow.outgoing(id).map(|edge| edge.to.as_str());
        let node = workflow.nodes.get(id);
        let retries = RETRY_TARGETS.iter().filter_map(|key| node?.attrs.get(*key).map(|v| v.text.as_str()));
        for target in targets.chain(retries).collect::<Vec<_>>() {
            if !seen.contains(target)
                && let Some((target, _)) = workflow.nodes.get_key_value(target)
            {
                seen.insert(target);
                queue.push_back(target);
            }
        }
    }
    for node in workflow.nodes.values().filter(|node| !seen.contains(node.id.as_str())) {
        says.error(format!("Node \"{}\" is not reachable from the start", node.id), node.line);
    }
}

fn node_diagnostics(workflow: &Workflow, node: &Node, says: &mut Says) {
    let (id, line) = (&node.id, node.line);
    if let Some(kind) = &node.unknown_type {
        says.error(format!("Unknown node type \"{kind}\" on \"{id}\""), line);
        return;
    }
    if !SUPPORTED.contains(&node.kind) {
        says.error(format!("Node type \"{}\" ({id}) is not supported in agent-fab v1", node.kind), line);
    }
    let attr = |key: &str| text(&node.attrs, key);
    let (prompt, script) = (node.attrs.contains_key("prompt"), node.attrs.contains_key("script"));
    if prompt && script {
        says.error(format!("\"{id}\" has both prompt and script; only one of them is allowed"), line);
    }
    if node.llm() && !prompt {
        says.error(format!("LLM node \"{id}\" needs a prompt attribute"), line);
    }
    if node.kind == "command" && !script {
        says.error(format!("Command node \"{id}\" needs a script attribute"), line);
    }
    if script && attr("language").as_deref() != Some("python") {
        let quoted = super::text::placeholders_in_shell_quotes(&attr("script").unwrap_or_default());
        if !quoted.is_empty() {
            let names: Vec<String> = quoted.iter().map(|name| format!("{{{{ {name} }}}}")).collect();
            says.warning(
                format!(
                    "\"{id}\": {} stands inside quotes in the script. agent-fab quotes placeholder values itself; \
                     inside '…' or \"…\" that no longer protects, so $(…) in the value would run. Remove the quotes \
                     around the placeholder (e.g. spec={{{{ inputs.spec }}}}).",
                    names.join(", ")
                ),
                line,
            );
        }
    }
    let edges: Vec<&Edge> = workflow.outgoing(id).collect();
    if node.kind != "exit" && edges.is_empty() {
        says.error(format!("Node \"{id}\" has no outgoing edge"), line);
    }
    if node.kind == "conditional"
        && !node.attrs.contains_key("import")
        && (edges.len() < 2 || !edges.iter().any(|e| e.condition_text.is_some()))
    {
        says.error(format!("Conditional node \"{id}\" needs several outgoing edges with conditions"), line);
    }
    if node.kind == "human" {
        let choices: Vec<&&Edge> = edges.iter().filter(|e| !e.freeform && e.condition_text.is_none()).collect();
        if choices.is_empty() && !edges.iter().any(|e| e.freeform) {
            says.error(format!("Human gate \"{id}\" needs at least one option (edge label) or a freeform edge"), line);
        }
        // an empty label is none, as for agent-fab
        for edge in choices.iter().filter(|e| e.label.as_deref().is_none_or(str::is_empty)) {
            let message = format!("Edge {} -> {} at the human gate has no label", edge.from, edge.to);
            says.warning(message, edge.line);
        }
    }
    let fidelity = attr("fidelity");
    if let Some(f) = fidelity.as_ref().filter(|f| !FIDELITIES.contains(&f.as_str())) {
        says.error(format!("Unknown fidelity \"{f}\" on \"{id}\""), line);
    }
    if attr("thread_id").is_some()
        && fidelity.or_else(|| text(&workflow.attrs, "default_fidelity")).as_deref() != Some("full")
    {
        says.error(format!("\"{id}\": thread_id requires fidelity=\"full\""), line);
    }
    for key in RETRY_TARGETS {
        if let Some(target) = attr(key).filter(|t| !workflow.nodes.contains_key(t)) {
            says.error(format!("{key} \"{target}\" on \"{id}\" does not exist"), line);
        }
    }
    if let Some(phase) = attr("phase").filter(|p| !PHASES.contains(&p.as_str())) {
        says.error(format!("Unknown phase \"{phase}\" on \"{id}\" (allowed: plan, work, verify)"), line);
    }
    if let Some(schema) = attr("output_schema").filter(|s| s != "routing") {
        says.error(format!("\"{id}\": output_schema=\"{schema}\" is not supported in v1, only \"routing\""), line);
    }
    if attr("backend").as_deref() == Some("acp") {
        says.error(format!("\"{id}\": backend=\"acp\" is not supported (pi is the backend)"), line);
    }
    if attr("selection").as_deref() == Some("random") {
        says.warning(format!("\"{id}\": selection=\"random\" is treated deterministically in v1"), line);
    }
    if attr("version").is_some() && boolean(&node.attrs, "version").is_none() {
        says.error(format!("\"{id}\": version must be true or false"), line);
    }
    if boolean(&node.attrs, "version") == Some(true) && matches!(node.kind, "human" | "conditional" | "start" | "exit")
    {
        says.warning(format!("\"{id}\": version=true only has an effect on agent, prompt and command nodes"), line);
    }
    if attr("pi.mcp").is_some() && boolean(&node.attrs, "pi.mcp").is_none() {
        says.error(format!("\"{id}\": pi.mcp must be true or false"), line);
    }
    if !node.llm() && attr("agent").is_some() {
        says.warning(format!("\"{id}\": agent only applies to agent and prompt nodes"), line);
    }
    if !node.llm() && PI_RESOURCES.iter().any(|key| node.attrs.contains_key(*key)) {
        says.warning(format!("\"{id}\": pi.extensions/pi.skills/pi.mcp only apply to agent and prompt nodes"), line);
    }
    if node.kind == "stack.manager_loop" {
        says.error(
            format!(
                "\"{id}\": sub-workflows with shape=house are no longer supported since agent-fab 0.8.0. To reuse \
                 another workflow, import it: {id} [import=\"file.dot\"]; for a PR/MR at the end use \
                 pull_request=true or p on the board"
            ),
            line,
        );
    }
    if boolean(&node.attrs, "goal_gate") == Some(true)
        && attr("retry_target").is_none_or(|t| t.is_empty())
        && text(&workflow.attrs, "retry_target").is_none_or(|t| t.is_empty())
    {
        says.error(format!("Goal gate \"{id}\" needs a retry_target (on the node or the graph)"), line);
    }
}

fn graph_diagnostics(workflow: &Workflow, nodes: &[&Node], says: &mut Says) {
    let attrs = &workflow.attrs;
    for key in RETRY_TARGETS {
        if let Some(target) = text(attrs, key).filter(|t| !workflow.nodes.contains_key(t)) {
            says.error(format!("Graph {key} \"{target}\" does not exist"), 0);
        }
    }
    if let Some(f) = text(attrs, "default_fidelity").filter(|f| !FIDELITIES.contains(&f.as_str())) {
        says.error(format!("Unknown default_fidelity \"{f}\""), 0);
    }
    let not_boolean = |key: &str| text(attrs, key).is_some() && boolean(attrs, key).is_none();
    if not_boolean("pi.mcp") {
        says.error("Graph attribute pi.mcp must be true or false".into(), 0);
    }
    let budget = text(attrs, "budget");
    if let Some(budget) = budget.as_ref().filter(|b| duration(b).is_none_or(|ms| ms == 0.0)) {
        says.error(format!("budget \"{budget}\" is not a duration (e.g. 20m, 1h)"), 0);
    }
    for key in ["pull_request", "delivery", "update", "budget_steer"] {
        if not_boolean(key) {
            says.error(format!("Graph attribute {key} must be true or false"), 0);
        }
    }
    let budget_keys = |edge: &Edge| {
        edge.condition_text
            .as_deref()
            .is_some_and(|c| c.contains("internal.remaining_min") || c.contains("internal.budget_exhausted"))
    };
    if budget.is_none() && workflow.edges.iter().any(budget_keys) {
        says.warning("Conditions use internal.remaining_min/budget_exhausted, but the graph has no budget".into(), 0);
    }
    // the nodes of a thread share one session of pi: the resources of the first one count
    let mut threads: IndexMap<String, Vec<String>> = IndexMap::new();
    for node in nodes {
        if let Some(thread) = thread_of(node) {
            let key: Vec<String> = PI_RESOURCES.iter().map(|k| text(&node.attrs, k).unwrap_or_default()).collect();
            threads.entry(thread).or_default().push(key.join("|"));
        }
    }
    for (thread, keys) in threads {
        if keys.iter().collect::<HashSet<_>>().len() > 1 {
            says.warning(
                format!(
                    "Thread \"{thread}\": nodes have different pi.extensions/pi.skills/pi.mcp; the setting of the \
                     first executed node applies"
                ),
                0,
            );
        }
    }
    if let Some(sheet) = text(attrs, "model_stylesheet").filter(|s| !s.contains("{{"))
        && let Err(why) = super::text::stylesheet(&sheet)
    {
        says.error(why, 0);
    }
}

/// The thread of an agent node whose session goes on: fidelity=full with a thread_id
fn thread_of(node: &Node) -> Option<String> {
    let full = node.kind == "agent" && text(&node.attrs, "fidelity").as_deref() == Some("full");
    if full { text(&node.attrs, "thread_id") } else { None }
}

/// An agent as the check sees it: its own attributes
pub struct Agent {
    pub id: &'static str,
    pub attrs: &'static [&'static str],
}

/// The agents agent-fab brings, pi first, which nodes without an agent get
pub const AGENTS: [Agent; 2] = [Agent { id: "pi", attrs: &PI_RESOURCES }, Agent { id: "opencode", attrs: &[] }];

/// What the agents of a workflow's nodes make of it: agents that are not there, threads over two
/// agents, and attributes of another agent than a node's own
pub fn agents(workflow: &Workflow, agents: &[Agent]) -> Vec<Diagnostic> {
    let mut out = vec![];
    let known: Vec<&str> = agents.iter().map(|a| a.id).collect();
    let mut threads: IndexMap<String, Vec<String>> = IndexMap::new();
    for node in workflow.nodes.values().filter(|n| n.llm()) {
        let Some(agent) = text(&node.attrs, "agent")
            .or_else(|| text(&workflow.attrs, "agent"))
            .or(known.first().map(|a| a.to_string()))
        else {
            continue;
        };
        if let Some(thread) = thread_of(node) {
            let used = threads.entry(thread).or_default();
            if !used.contains(&agent) {
                used.push(agent.clone());
            }
        }
        if !known.contains(&agent.as_str()) {
            let available = if known.is_empty() { "none".into() } else { known.join(", ") };
            out.push(Diagnostic::error(
                format!("\"{}\": unknown agent \"{agent}\" (available: {available})", node.id),
                node.line,
            ));
            continue;
        }
        for other in agents.iter().filter(|other| other.id != agent) {
            let foreign: Vec<&str> = other.attrs.iter().copied().filter(|key| node.attrs.contains_key(*key)).collect();
            if !foreign.is_empty() {
                let message = format!(
                    "\"{}\": {} only apply to agent={}; the node runs with {agent}",
                    node.id,
                    foreign.join(", "),
                    other.id
                );
                out.push(Diagnostic::warning(message, node.line));
            }
        }
    }
    // the nodes of a thread share one session, of one agent
    for (thread, used) in threads.into_iter().filter(|(_, used)| used.len() > 1) {
        let message = format!(
            "Thread \"{thread}\": nodes use different agents ({}); a thread is one session of one agent",
            used.join(", ")
        );
        out.push(Diagnostic::error(message, 0));
    }
    out
}
