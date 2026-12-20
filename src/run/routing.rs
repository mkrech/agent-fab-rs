//! The verdict in an agent's answer: the last JSON object in it with at least one of the known fields.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

const FIELDS: [&str; 5] =
    ["outcome", "preferred_next_label", "failure_reason", "suggested_next_ids", "context_updates"];
pub const OUTCOMES: [&str; 4] = ["succeeded", "failed", "partially_succeeded", "skipped"];

/// Where an object with one of the fields as its first begins
static START: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r#"\{{\s*"(?:{})"\s*:"#, FIELDS.join("|"))).unwrap());

#[derive(Debug, Default, PartialEq)]
pub struct Directive {
    pub outcome: Option<String>,
    pub label: Option<String>,
    pub next: Vec<String>,
    pub reason: Option<String>,
    pub context: Map<String, Value>,
}

#[derive(Debug, PartialEq)]
pub enum Missing {
    /// No object that was meant as one
    Absent,
    /// What was meant as one is no JSON
    Invalid(String),
    /// A field has a wrong value
    Wrong(String),
}

impl Missing {
    pub fn why(&self) -> Option<&str> {
        match self {
            Missing::Absent => None,
            Missing::Invalid(why) | Missing::Wrong(why) => Some(why),
        }
    }
}

pub fn directive(text: &str) -> Result<Directive, Missing> {
    let completed = completed(text);
    let candidates = objects(text).into_iter().chain(completed.as_deref());
    for candidate in candidates.collect::<Vec<_>>().into_iter().rev() {
        if let Ok(Value::Object(object)) = serde_json::from_str(candidate)
            && FIELDS.iter().any(|field| object.contains_key(*field))
        {
            return read(object).map_err(Missing::Wrong);
        }
    }
    let last = START.find_iter(text).last().map(|found| &text[found.start()..]);
    match last.map(|text| serde_json::from_str::<Value>(text.trim_end_matches(is_end))) {
        Some(Err(why)) => Err(Missing::Invalid(why.to_string())),
        _ => Err(Missing::Absent),
    }
}

fn is_end(c: char) -> bool {
    c.is_whitespace() || c == '`'
}

fn read(mut object: Map<String, Value>) -> Result<Directive, String> {
    let mut text = |key: &str| match object.remove(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(format!("{key} must be a string")),
    };
    let wrong_outcome = || format!("outcome must be one of {}", OUTCOMES.join(", "));
    let outcome = text("outcome").map_err(|_| wrong_outcome())?;
    if outcome.as_deref().is_some_and(|o| !OUTCOMES.contains(&o)) {
        return Err(wrong_outcome());
    }
    let label = text("preferred_next_label")?.filter(|l| !l.is_empty());
    let reason = text("failure_reason")?.filter(|r| !r.is_empty());
    let next = match object.remove("suggested_next_ids") {
        None => vec![],
        Some(ids) => serde_json::from_value(ids).map_err(|_| "suggested_next_ids must be an array of strings")?,
    };
    let context = match object.remove("context_updates") {
        None => Map::new(),
        Some(Value::Object(updates)) => updates,
        Some(_) => return Err("context_updates must be an object".into()),
    };
    Ok(Directive { outcome, label, next, reason, context })
}

/// All balanced {...}, in the order of their ends. A line break in a "string" means that the quote was prose:
/// what was open until there is dropped
fn objects(text: &str) -> Vec<&str> {
    let (mut found, mut open) = (vec![], vec![]);
    let (mut in_string, mut escaped) = (false, false);
    for (at, c) in text.char_indices() {
        if in_string {
            match c {
                '\n' | '\r' => {
                    (in_string, escaped) = (false, false);
                    open.clear();
                }
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' if !open.is_empty() => in_string = true,
            '{' => open.push(at),
            '}' => found.extend(open.pop().map(|start| &text[start..=at])),
            _ => {}
        }
    }
    found
}

/// The object at the end whose last closing brackets are missing, with them: models forget one after a nested
/// object. Only when the text ends with a closing bracket, as otherwise it was cut off
fn completed(text: &str) -> Option<String> {
    let text = text.trim_end_matches(is_end);
    if !text.ends_with(['}', ']']) {
        return None;
    }
    START.find_iter(text).find_map(|found| {
        let text = &text[found.start()..];
        let mut open = vec![];
        let (mut in_string, mut escaped) = (false, false);
        for c in text.chars() {
            match c {
                _ if escaped => escaped = false,
                '\\' if in_string => escaped = true,
                '"' => in_string = !in_string,
                _ if in_string => {}
                '{' => open.push('}'),
                '[' => open.push(']'),
                _ if open.last() == Some(&c) => {
                    open.pop();
                    if open.is_empty() {
                        return None;
                    }
                }
                _ => {}
            }
        }
        let completed = text.chars().chain(open.into_iter().rev()).collect::<String>();
        (!in_string && serde_json::from_str::<Value>(&completed).is_ok()).then_some(completed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_last_verdict() {
        let label = |text: &str| directive(text).unwrap().label;
        let changes = Some("Changes".to_string());
        assert_eq!(
            label("{\"preferred_next_label\":\"Approve\"} no:\n```json\n{\"preferred_next_label\": \"Changes\"}\n```"),
            changes
        );
        // prose with a quote and a bracket before it
        assert_eq!(label("expected { near \"foo\nand {\"preferred_next_label\": \"Changes\"}"), changes);
        // the last bracket is missing
        let noted =
            directive("{\"preferred_next_label\": \"Changes\", \"context_updates\": {\"review_notes\": \"a {b\"}")
                .unwrap();
        assert_eq!((noted.label, noted.context["review_notes"].as_str()), (changes, Some("a {b")));
    }

    #[test]
    fn says_what_is_wrong_with_one() {
        assert_eq!(directive("looks good { x }"), Err(Missing::Absent));
        assert_eq!(
            directive(r#"{"outcome": "fine"}"#).unwrap_err().why().map(|w| &w[..22]),
            Some("outcome must be one of")
        );
        assert_eq!(
            directive(r#"{"context_updates": 3}"#),
            Err(Missing::Wrong("context_updates must be an object".into()))
        );
        assert!(matches!(directive(r#"{"outcome": succeeded}"#), Err(Missing::Invalid(_))));
    }
}
