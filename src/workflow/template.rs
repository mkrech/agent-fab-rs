//! The placeholders in a goal, prompt, script and model_stylesheet, as agent-fab puts them in
//! (src/workflow/template.ts): {{ goal }}, {{ inputs.NAME }}, and {{ context.KEY }} in the inputs that the
//! update maps. No filters, loops or conditions. A run of this program has no vars, so {{ vars.NAME }} is
//! unbound, as in a run of agent-fab without them.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

/// What a template can name
#[derive(Default)]
pub struct Scope<'a> {
    pub goal: Option<&'a str>,
    pub inputs: Option<&'a Map<String, Value>>,
    /// Only for the inputs of a workflow hung on
    pub context: Option<&'a Map<String, Value>>,
}

static PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{\s*([A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_\-]*)?)\s*\}\}").unwrap());

fn lookup(name: &str, scope: &Scope) -> Option<String> {
    if name == "goal" {
        return scope.goal.map(String::from);
    }
    let (space, key) = name.split_once('.')?;
    let value = match space {
        "inputs" => scope.inputs?.get(key),
        "context" => scope.context?.get(key),
        // vars among them, which a run of this program has none of
        _ => None,
    };
    match value? {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

/// The text with its placeholders put in, each quoted so where it says; the names of those it does not know
/// make the error, as agent-fab's TemplateError says it
pub fn render(text: &str, scope: &Scope, quote: Option<fn(&str) -> String>) -> Result<String, String> {
    let mut missing: Vec<String> = vec![];
    let out = PLACEHOLDER.replace_all(text, |found: &regex::Captures| match lookup(&found[1], scope) {
        Some(value) => quote.map_or_else(|| value.clone(), |quote| quote(&value)),
        None => {
            if !missing.iter().any(|name| name == &found[1]) {
                missing.push(found[1].to_string());
            }
            found[0].to_string()
        }
    });
    match missing.is_empty() {
        true => Ok(out.into_owned()),
        false => Err(format!("Unbound variables: {}", missing.join(", "))),
    }
}

/// A string for Python, as agent-fab's pythonQuote writes it: JSON's strings are Python's, too
pub fn python_quote(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// One argument for sh, in single quotes
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn puts_in_what_it_knows_as_agent_fab_does() {
        let inputs = json!({ "ticket": "a'b.md", "n": 2 }).as_object().cloned().unwrap();
        let scope = Scope { goal: Some("Do it"), inputs: Some(&inputs), context: None };
        let said = |text: &str| render(text, &scope, None);
        assert_eq!(said("{{goal}}: {{ inputs.ticket }} {{ inputs.n }}").unwrap(), "Do it: a'b.md 2");
        assert_eq!(render("cat {{ inputs.ticket }}", &scope, Some(shell_quote)).unwrap(), r"cat 'a'\''b.md'");
        assert_eq!(render("open({{ inputs.ticket }})", &scope, Some(python_quote)).unwrap(), r#"open("a'b.md")"#);
        assert_eq!(
            said("{{ vars.x }} {{ context.y }} {{ vars.x }}").unwrap_err(),
            "Unbound variables: vars.x, context.y"
        );
        // not a placeholder as agent-fab reads one
        assert_eq!(said("{{ a.b.c }} {{ 1x }}").unwrap(), "{{ a.b.c }} {{ 1x }}");
    }
}
