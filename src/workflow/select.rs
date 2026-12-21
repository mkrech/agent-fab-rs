//! Which edge a stage takes, and why, as agent-fab says it (src/workflow/select.ts and the evaluation in
//! condition.ts). The engine takes the edge it picks, and the board shows its reason.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use super::condition::Condition;
use super::{Edge, Workflow, text, trim};
use crate::node::js_number as number;

pub struct Selection {
    /// Where the run goes; none where it ends
    pub next: Option<String>,
    /// The edge it takes there; none for a retry target
    pub edge: Option<Edge>,
    /// How the stage counts: a failure that on_failure=succeed lets go on is a success
    pub status: String,
    pub reason: String,
}

fn stringify(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.as_f64().map_or_else(|| n.to_string(), crate::node::number_text),
        Some(other) => other.to_string(),
    }
}

struct Scope<'a> {
    outcome: &'a str,
    label: Option<&'a str>,
    context: &'a Map<String, Value>,
}

impl Scope<'_> {
    fn resolve(&self, key: &str) -> Option<Value> {
        match key {
            "outcome" => Some(self.outcome.into()),
            "preferred_label" => Some(self.label.unwrap_or_default().into()),
            _ => match key.strip_prefix("context.") {
                Some(rest) if !self.context.contains_key(key) => self.context.get(rest).cloned(),
                _ => self.context.get(key).cloned(),
            },
        }
    }

    fn holds(&self, condition: &Condition) -> bool {
        match condition {
            Condition::Or(items) => items.iter().any(|item| self.holds(item)),
            Condition::And(items) => items.iter().all(|item| self.holds(item)),
            Condition::Not(item) => !self.holds(item),
            Condition::Truthy(key) => match self.resolve(key) {
                Some(Value::Array(items)) => !items.is_empty(),
                value => !matches!(stringify(value.as_ref()).as_str(), "" | "false" | "0"),
            },
            Condition::Compare { key, op, value: expected } => {
                let actual = self.resolve(key);
                compare(op, actual.as_ref(), expected)
            }
        }
    }
}

fn compare(op: &str, actual: Option<&Value>, expected: &str) -> bool {
    let a = stringify(actual);
    match op {
        "=" | "!=" => {
            let equal = match (number(&a), number(expected)) {
                (Some(na), Some(ne)) if !a.is_empty() && !expected.is_empty() => na == ne,
                _ => a == expected,
            };
            (op == "=") == equal
        }
        "contains" => match actual {
            Some(Value::Array(items)) => items.iter().any(|item| stringify(Some(item)) == expected),
            _ => a.contains(expected),
        },
        "matches" => regex::Regex::new(expected).is_ok_and(|re| re.is_match(&a)),
        _ => {
            let (Some(na), Some(ne)) = (number(&a), number(expected)) else { return false };
            if a.is_empty() {
                return false;
            }
            match op {
                ">" => na > ne,
                "<" => na < ne,
                ">=" => na >= ne,
                _ => na <= ne,
            }
        }
    }
}

fn weight(edge: &Edge) -> i64 {
    let value = text(&edge.attrs, "weight").unwrap_or_default();
    let value = trim(&value);
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return 0;
    }
    value.parse().unwrap_or(0)
}

/// The highest weight, then the smallest target
fn best<'a>(edges: impl Iterator<Item = &'a Edge>) -> Option<&'a Edge> {
    edges.fold(None, |best: Option<&Edge>, edge| match best {
        Some(b) if (weight(b), std::cmp::Reverse(&b.to)) >= (weight(edge), std::cmp::Reverse(&edge.to)) => Some(b),
        _ => Some(edge),
    })
}

/// Whether two labels are the same to agent-fab: without a shortcut such as [A], A) or A -, whatever the case
pub fn same_label(a: &str, b: &str) -> bool {
    shortcut(a).1.to_lowercase() == shortcut(b).1.to_lowercase()
}

/// The shortcut of a label, such as A of [A], A) or A -, in capitals, and its text without it: parseAccelerator
/// in agent-fab's src/workflow/human.ts
pub fn shortcut(label: &str) -> (Option<String>, String) {
    static SHORTCUT: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        // \w of JavaScript: ASCII only, where \s is not
        [r"^\[([0-9A-Za-z_])\]\s*(.*)$", r"^([0-9A-Za-z_])\)\s*(.*)$", r"^([0-9A-Za-z_])\s+-\s+(.*)$"]
            .map(|re| Regex::new(re).unwrap())
    });
    let label = label.trim();
    let found = SHORTCUT.iter().find_map(|re| {
        let found = re.captures(label)?;
        Some((found.get(1)?.as_str().to_uppercase(), found.get(2)?.as_str().trim().to_string()))
    });
    found.map_or_else(|| (None, label.into()), |(key, text)| (Some(key), text))
}

pub fn select_next(
    workflow: &Workflow,
    node: &str,
    status: &str,
    label: Option<&str>,
    suggested: &[String],
    context: &Map<String, Value>,
) -> Selection {
    let edges: Vec<&Edge> = workflow.outgoing(node).collect();
    let human = workflow.nodes.get(node).is_some_and(|n| n.kind == "human");
    let found = |edge: &Edge, status: &str, reason: String| {
        Some(Selection { next: Some(edge.to.clone()), edge: Some(edge.clone()), status: status.into(), reason })
    };
    let choose = |status: &str, fallback: bool| -> Option<Selection> {
        let scope = Scope { outcome: status, label, context };
        let matching = edges.iter().copied().filter(|e| e.condition.as_ref().is_some_and(|c| scope.holds(c)));
        if let Some(edge) = best(matching) {
            return found(edge, status, format!("condition {}", edge.condition_text.as_deref().unwrap_or_default()));
        }
        if let Some(label) = label.filter(|label| !label.is_empty()) {
            let by_label = edges.iter().copied().filter(|e| e.label.as_deref().is_some_and(|l| same_label(l, label)));
            if let Some(edge) = best(by_label) {
                return found(edge, status, format!("label \"{label}\""));
            }
        }
        for id in suggested {
            if let Some(edge) = best(edges.iter().copied().filter(|e| &e.to == id)) {
                return found(edge, status, format!("suggestion {id}"));
            }
        }
        if !fallback {
            return None;
        }
        let plain = best(edges.iter().copied().filter(|e| e.condition_text.is_none()));
        plain.and_then(|edge| found(edge, status, "edge without condition".into()))
    };
    let none =
        |status: &str, reason: &str| Selection { next: None, edge: None, status: status.into(), reason: reason.into() };
    if status != "failed" {
        return choose(status, true).unwrap_or_else(|| none(status, "no matching edge"));
    }
    if let Some(selection) = choose("failed", false) {
        return selection;
    }
    // the nodes of the update take nothing from the run's graph (graphAttrs in agent-fab's model.ts)
    let graph = |key: &str| match workflow.nodes.get(node).is_some_and(|n| n.scope.is_some()) {
        true => None,
        false => text(&workflow.attrs, key),
    };
    let attr = |key: &str| {
        let own = workflow.nodes.get(node).and_then(|n| text(&n.attrs, key));
        own.or_else(|| graph(key))
    };
    let policy = match attr("on_failure").as_deref() {
        Some("exit") => "exit",
        Some("succeed") => "succeed",
        _ => "route",
    };
    if policy == "succeed" {
        return choose("succeeded", true).unwrap_or_else(|| none("succeeded", "no matching edge"));
    }
    if policy == "route" && !human {
        let plain = best(edges.iter().copied().filter(|e| e.condition_text.is_none()));
        if let Some(selection) = plain.and_then(|edge| found(edge, "failed", "edge without condition".into())) {
            return selection;
        }
    }
    let own = |key: &str| workflow.nodes.get(node).and_then(|n| text(&n.attrs, key));
    let targets =
        [own("retry_target"), own("fallback_retry_target"), graph("retry_target"), graph("fallback_retry_target")];
    if let Some(target) = targets.into_iter().flatten().find(|id| workflow.nodes.contains_key(id)) {
        return Selection {
            reason: format!("retry target {target}"),
            next: Some(target),
            edge: None,
            status: status.into(),
        };
    }
    none("failed", if policy == "exit" { "on_failure=exit" } else { "no edge for failed" })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn workflow(dot: &str) -> Workflow {
        super::super::load(dot, std::path::Path::new("w.dot"), &[]).unwrap().workflow.unwrap()
    }

    fn chosen(w: &Workflow, status: &str, label: Option<&str>, context: Value) -> (Option<String>, String) {
        let Value::Object(context) = context else { panic!() };
        let selection = select_next(w, "a", status, label, &[], &context);
        (selection.next, selection.reason)
    }

    #[test]
    fn chooses_as_agent_fab_does() {
        let w = workflow(
            r#"digraph G { start [shape=Mdiamond]; done [shape=Msquare]; a [shape=parallelogram, script="true"]
               start -> a
               a -> b [condition="n >= 2"]
               a -> c [condition="n = 0x2", weight=3]
               a -> d [label="[Y] Yes"]
               a -> done
               b -> done; c -> done; d -> done }"#,
        );
        // the heavier edge first; numbers as JavaScript reads them
        assert_eq!(chosen(&w, "succeeded", None, json!({ "n": "2" })), (Some("c".into()), "condition n = 0x2".into()));
        assert_eq!(chosen(&w, "succeeded", None, json!({ "n": 3 })), (Some("b".into()), "condition n >= 2".into()));
        assert_eq!(chosen(&w, "succeeded", Some("yes"), json!({})), (Some("d".into()), "label \"yes\"".into()));
        // a label is no condition; then the smallest target
        assert_eq!(chosen(&w, "succeeded", None, json!({})), (Some("d".into()), "edge without condition".into()));
        assert_eq!(chosen(&w, "failed", None, json!({})), (Some("d".into()), "edge without condition".into()));
    }

    #[test]
    fn ends_a_failure_without_an_edge() {
        let w = workflow(
            r#"digraph G { start [shape=Mdiamond]; done [shape=Msquare]; a [shape=parallelogram, script="true"]
               start -> a; a -> done [condition="outcome=succeeded"] }"#,
        );
        assert_eq!(chosen(&w, "failed", None, json!({})), (None, "no edge for failed".into()));
        let exits = workflow(
            r#"digraph G { start [shape=Mdiamond]; done [shape=Msquare]; a [shape=parallelogram, script="true", on_failure=exit]
               start -> a; a -> done [condition="outcome=succeeded"] }"#,
        );
        assert_eq!(chosen(&exits, "failed", None, json!({})), (None, "on_failure=exit".into()));
        assert_eq!(number(" 1e3 "), Some(1000.0));
        assert_eq!(number("inf"), None);
    }

    #[test]
    fn finds_a_shortcut_of_ascii_only() {
        // as agent-fab's parseAccelerator gives them
        let found = |label: &str| shortcut(label);
        assert_eq!(found("[Ä] Weiter"), (None, "[Ä] Weiter".into()));
        assert_eq!(found("Ü) Nein"), (None, "Ü) Nein".into()));
        assert_eq!(found("é - Oui"), (None, "é - Oui".into()));
        assert_eq!(found("[a] ok"), (Some("A".into()), "ok".into()));
        assert_eq!(found("b) Yes"), (Some("B".into()), "Yes".into()));
        assert_eq!(found("[x]\u{a0}Go"), (Some("X".into()), "Go".into()));
        assert!(!same_label("[Ä] Weiter", "Weiter"));
    }
}
