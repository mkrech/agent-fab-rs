//! What a run asks the person, as agent-fab's runner asks it (src/engine/runner.ts): at a human gate, where
//! the answer chooses the way on, and for the dialogs of pi's extensions. The board shows the question, and
//! the answer comes from there; a run without the daemon has nobody to ask.

use runtime::ir::Outcome;
use runtime::steps::{Step, StepCtx};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::journal::{Journal, now_ms};
use super::routing::Directive;
use super::steps::{End, OnFailure, Run, Trouble, Way, cancelled, no_run, run_of};
use crate::workflow::select::shortcut;

pub struct HumanStep;

/// A gate as Petri gives it, from its edges
#[derive(Deserialize)]
pub struct HumanConfig {
    node: String,
    label: String,
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    freeform_target: Option<String>,
    /// human.default_choice, where it goes when the time is up
    #[serde(default)]
    default_choice: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(flatten)]
    failure: OnFailure,
}

#[derive(Deserialize)]
struct Choice {
    label: String,
    to: String,
}

/// An option of a gate, as agent-fab's buildGate makes it of an edge
struct Option_ {
    key: Option<String>,
    text: String,
    label: String,
}

#[async_trait::async_trait]
impl Step for HumanStep {
    const NAME: &'static str = "attractor/human";
    type Config = HumanConfig;

    async fn run(&self, config: HumanConfig, mut ctx: StepCtx) -> Outcome {
        let Some(run) = run_of(&ctx) else { return no_run() };
        let mut state = run.state.lock().await;
        let begun = run.begin(&mut state, &config.node, "human");
        let ended = gate(&run, &config, &mut ctx, &state.journal, begun.at).await;
        let told = run.finish(&mut state, &config.node, begun, ended, Map::new());
        // a gate that fails takes no edge without a condition: the run ends there unless one with a condition
        // leads on, as agent-fab's select has it
        let exits = config.failure.exits();
        let told = config.failure.applied(told, &mut state.journal);
        state.dead_end = matches!(told.status, runtime::ir::Status::Failure(_)) && !exits;
        run.changed(&state.journal);
        told
    }
}

/// executeHuman: asks, and the answer is the way on
async fn gate(
    run: &Run,
    config: &HumanConfig,
    ctx: &mut StepCtx,
    journal: &Journal,
    at: usize,
) -> Result<End, Trouble> {
    if run.watcher.is_none() {
        return Ok(End::failed("Nobody can answer a gate here: start the ticket in the daemon", "no answer"));
    }
    // none of an edge with a condition, such as outcome=failed for a timeout. Petri offers them, too, by their
    // label or else where they lead
    let ways = run.edges.get(&config.node).map(Vec::as_slice).unwrap_or_default();
    let mut conditioned: Vec<&Way> = ways.iter().filter(|way| way.conditioned).collect();
    let mut has_condition = |choice: &&Choice| {
        let label = |way: &Way| if way.label.is_empty() { way.to.clone() } else { way.label.clone() };
        let found = conditioned.iter().position(|way| way.to == choice.to && label(way) == choice.label);
        found.map(|at| conditioned.remove(at)).is_some()
    };
    let options: Vec<Option_> = config
        .choices
        .iter()
        .filter(|c| !has_condition(c))
        .map(|c| {
            let (key, text) = shortcut(&c.label);
            Option_ { key, text, label: c.label.clone() }
        })
        .collect();
    let mut question = json!({ "id": uuid(), "kind": "gate", "nodeId": config.node, "title": config.label });
    question["options"] = options
        .iter()
        .map(|o| {
            let mut option = Map::new();
            if let Some(key) = &o.key {
                option.insert("key".into(), key.as_str().into());
            }
            option.insert("text".into(), o.text.as_str().into());
            option.insert("value".into(), o.label.as_str().into());
            Value::Object(option)
        })
        .collect();
    question["freeform"] = config.freeform_target.is_some().into();
    question["createdAt"] = crate::node::number_value(now_ms());
    if let Some((details, format)) = details(journal, at) {
        question["details"] = details.into();
        question["detailsFormat"] = format.into();
    }
    let answer = tokio::select! {
        answer = run.ask_person(journal, at, question, config.timeout_ms) => answer,
        () = cancelled(ctx) => return Err(Trouble::Cancelled),
    };
    let mut context = Map::new();
    let prefix = format!("human.gate.{}", config.node);
    context.insert(format!("{prefix}.question"), config.label.as_str().into());
    let ended = |verdict: Directive, summary: String, context: Map<String, Value>| End {
        verdict,
        summary: Some(summary),
        context,
    };
    let succeeded = |label: Option<String>, next: Vec<String>| Directive {
        outcome: Some("succeeded".into()),
        label,
        next,
        ..Default::default()
    };
    let failed = |why: &str, summary: &str, context: Map<String, Value>| {
        let mut end = End::failed(why, summary);
        end.context = context;
        end
    };
    let Some(answer) = answer else {
        return Ok(match &config.default_choice {
            Some(fallback) => {
                context.insert("human.gate.selected".into(), "timeout".into());
                ended(succeeded(None, vec![fallback.clone()]), format!("Timeout → {fallback}"), context)
            }
            None => failed("No answer (timeout)", "Timeout", context),
        });
    };
    if answer["cancelled"] == true {
        return Ok(failed("Gate cancelled", "cancelled", context));
    }
    let note = answer["text"].as_str().map(str::trim).filter(|t| !t.is_empty());
    let chosen = answer.get("value").is_some();
    let option = match (chosen, note) {
        (true, _) => options.iter().find(|o| answer["value"].as_str() == Some(o.label.as_str())),
        (false, Some(note)) => matches(&options, note),
        (false, None) => None,
    };
    if let Some(option) = option {
        let selected = option.key.clone().unwrap_or_else(|| option.text.clone());
        context.insert("human.gate.selected".into(), selected.into());
        context.insert("human.gate.label".into(), option.label.as_str().into());
        context.insert(format!("{prefix}.label"), option.label.as_str().into());
        context.insert(format!("{prefix}.answer"), option.label.as_str().into());
        let mut summary = option.label.clone();
        if let Some(note) = note.filter(|_| chosen) {
            context.insert("human.gate.text".into(), note.into());
            context.insert(format!("{prefix}.answer"), format!("{}: {note}", option.label).into());
            summary = format!("{} – \"{note}\"", option.label);
        }
        return Ok(ended(succeeded(Some(option.label.clone()), vec![]), summary, context));
    }
    if let (Some(note), Some(to)) = (note, &config.freeform_target) {
        context.insert("human.gate.selected".into(), "freeform".into());
        context.insert("human.gate.text".into(), note.into());
        context.insert(format!("{prefix}.answer"), note.into());
        return Ok(ended(succeeded(None, vec![to.clone()]), format!("\"{note}\""), context));
    }
    Ok(failed("Answer matches no option", "invalid answer", context))
}

/// The option that a text names: its shortcut, its text or its label, whatever the case (matchOption)
fn matches<'a>(options: &'a [Option_], text: &str) -> Option<&'a Option_> {
    let (upper, lower) = (text.to_uppercase(), text.to_lowercase());
    options
        .iter()
        .find(|o| o.key.as_deref() == Some(upper.as_str()))
        .or_else(|| options.iter().find(|o| o.text.to_lowercase() == lower))
        .or_else(|| options.iter().find(|o| o.label.to_lowercase() == lower))
}

/// What the person reads beside a gate's question: the output of the command before it, else the last answer of
/// an agent, as agent-fab shows them
fn details(journal: &Journal, at: usize) -> Option<(String, &'static str)> {
    let mut before = journal.stages.iter().enumerate().rev().filter(|(i, _)| *i != at).map(|(_, stage)| stage);
    let text = |key: &str| journal.context.get(key).map(|v| crate::node::js_string(Some(v))).unwrap_or_default();
    let last_agent = before.clone().find(|stage| matches!(stage.kind, "agent" | "prompt"));
    let (details, format) = match (before.find(|stage| stage.kind != "human"), last_agent) {
        (Some(command), _) if command.kind == "command" => (text("command.output"), "text"),
        (_, Some(agent)) => (text(&format!("response.{}", agent.node)), "markdown"),
        _ => return None,
    };
    (!details.is_empty()).then_some((details, format))
}

/// A dialog of one of pi's extensions as a question on the board: handleUiRequest in agent-fab's runner.ts
pub fn dialog(request: &Value, node: &str) -> Value {
    let method = request["method"].as_str().unwrap_or_default();
    let mut question = json!({ "id": uuid(), "kind": "extension", "agent": "pi", "nodeId": node });
    let title = request.get("title").filter(|t| !t.is_null());
    question["title"] = title.map_or_else(|| "Question from pi".into(), |t| crate::node::js_string(Some(t))).into();
    // as they come, when they are anything: an empty one is left out
    if let Some(message) = request.get("message").filter(|m| crate::node::truthy(Some(m))) {
        question["message"] = message.clone();
    }
    if let Some(prefill) = request.get("prefill").filter(|p| crate::node::truthy(Some(p))) {
        question["details"] = prefill.clone();
    }
    question["options"] = match method {
        "select" => {
            let options = request["options"].as_array().cloned().unwrap_or_default();
            let text = |o: &Value| crate::node::js_string(Some(o));
            options.iter().map(|o| json!({ "text": text(o), "value": text(o) })).collect()
        }
        "confirm" => {
            json!([{ "key": "Y", "text": "Yes", "value": "yes" }, { "key": "N", "text": "No", "value": "no" }])
        }
        _ => json!([]),
    };
    question["freeform"] = matches!(method, "input" | "editor").into();
    question["method"] = method.into();
    question["createdAt"] = crate::node::number_value(now_ms());
    question
}

/// What pi gets back for its dialog, from the answer; none when the time is up
pub fn dialog_reply(method: &str, answer: Option<&Value>) -> Value {
    let Some(answer) = answer.filter(|a| a["cancelled"] != true) else { return json!({ "cancelled": true }) };
    match method {
        "confirm" => json!({ "confirmed": answer["value"] == "yes" || answer["confirmed"] == true }),
        "select" => match answer.get("value") {
            Some(value) => json!({ "value": value }),
            None => json!({ "cancelled": true }),
        },
        _ => json!({ "value": answer["text"].as_str().unwrap_or_default() }),
    }
}

/// A random UUID, as randomUUID gives it
fn uuid() -> String {
    let mut bytes = [0u8; 16];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes)).is_err() {
        let seed = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), now_ms().to_bits());
        bytes[..8].copy_from_slice(&seed.to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(label: &str) -> Option_ {
        let (key, text) = shortcut(label);
        Option_ { key, text, label: label.into() }
    }

    #[test]
    fn finds_an_option_by_its_shortcut_text_or_label() {
        let options = [option("[A] Approve"), option("R) Redo"), option("Stop")];
        let found = |text: &str| matches(&options, text).map(|o| o.label.as_str());
        assert_eq!(found("a"), Some("[A] Approve"));
        assert_eq!(found("REDO"), Some("R) Redo"));
        assert_eq!(found("r) redo"), Some("R) Redo"));
        assert_eq!(found("stop"), Some("Stop"));
        assert_eq!(found("s"), None);
    }

    #[test]
    fn answers_a_dialog_as_agent_fab_does() {
        let reply = |method: &str, answer: Value| dialog_reply(method, Some(&answer));
        assert_eq!(dialog_reply("select", None), json!({ "cancelled": true }));
        assert_eq!(reply("confirm", json!({ "value": "yes" })), json!({ "confirmed": true }));
        assert_eq!(reply("confirm", json!({ "value": "no" })), json!({ "confirmed": false }));
        assert_eq!(reply("confirm", json!({ "confirmed": true })), json!({ "confirmed": true }));
        assert_eq!(reply("select", json!({ "text": "x" })), json!({ "cancelled": true }));
        assert_eq!(reply("select", json!({ "value": "big" })), json!({ "value": "big" }));
        assert_eq!(reply("input", json!({})), json!({ "value": "" }));
        assert_eq!(reply("editor", json!({ "cancelled": true })), json!({ "cancelled": true }));
    }

    #[test]
    fn asks_a_dialog_with_its_options() {
        let request = json!({ "method": "confirm", "message": "Really?", "prefill": "" });
        let question = dialog(&request, "a");
        assert_eq!(question["title"], "Question from pi");
        assert_eq!(question["options"][0], json!({ "key": "Y", "text": "Yes", "value": "yes" }));
        assert_eq!(question["freeform"], false);
        assert!(question.get("details").is_none());
        assert_eq!(question["message"], "Really?");
        let input = dialog(&json!({ "method": "input", "title": "Name", "prefill": "Ann", "message": "" }), "a");
        assert_eq!((input["freeform"].clone(), input["details"].clone()), (json!(true), json!("Ann")));
        assert!(input.get("message").is_none());
    }

    #[test]
    fn makes_random_uuids() {
        let (a, b) = (uuid(), uuid());
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
        assert!("89ab".contains(&a[19..20]));
    }
}
