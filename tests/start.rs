//! agent-fab-rs serve starts the run of a ticket as agent-fab's daemon does, in the setups of
//! tests/fixtures/starts.json, as scripts/record-starts.mjs recorded them in tests/fixtures/started.json: the
//! answers to start_ticket, the run as the daemon gives it when it ended and as it wrote it when it stopped,
//! and its commits. The runs are those of tests/fixtures/runs.json, with the same fake pi.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const BIN: &str = env!("CARGO_BIN_EXE_agent-fab-rs");

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn fixture(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixtures().join(name)).unwrap()).unwrap()
}

fn which(program: &str) -> PathBuf {
    let found = Command::new("sh").args(["-c", &format!("command -v {program}")]).output().unwrap();
    PathBuf::from(String::from_utf8(found.stdout).unwrap().trim()).canonicalize().unwrap()
}

/// The socket of a repo's board, as agent-fab names it
fn socket_of(repo: &Path, dir: &Path) -> PathBuf {
    let base = repo.file_name().unwrap().to_string_lossy();
    let name: String =
        base.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).take(24).collect();
    let hash: String =
        Sha256::digest(repo.to_string_lossy().as_bytes()).iter().take(5).map(|b| format!("{b:02x}")).collect();
    dir.join(format!("{name}-{hash}.sock"))
}

struct Place {
    _dir: tempfile::TempDir,
    root: PathBuf,
    app: PathBuf,
    env: Vec<(String, String)>,
    socket: PathBuf,
}

impl Place {
    fn command(&self, argv: &[&str]) -> Command {
        let mut command = Command::new(BIN);
        command.args(argv).current_dir(&self.app).env_clear().envs(self.env.iter().map(|(k, v)| (k, v)));
        command
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git").args(args).current_dir(&self.app).env_clear().envs(self.env.clone()).output();
        let out = out.unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }
}

/// As the recorder makes it: the setup's tickets and files, committed, and the scenario's fake pi
fn place(setup: &Value, scenarios: &Value) -> Place {
    let dir = tempfile::Builder::new().prefix("fab-s-").tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let write = |path: &str, text: &str| {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write(
        "gitconfig",
        "[user]\n\tname = Ann\n\temail = ann@example.com\n[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n",
    );
    std::fs::create_dir(root.join("home")).unwrap();
    std::fs::create_dir(root.join("bin")).unwrap();
    std::os::unix::fs::symlink(which("git"), root.join("bin/git")).unwrap();
    // not the one in PATH, which may be a version manager that sets itself up in each new home directory
    let node = Command::new("node").args(["-p", "process.execPath"]).output().unwrap();
    let node = String::from_utf8(node.stdout).unwrap();
    std::os::unix::fs::symlink(node.trim(), root.join("bin/node")).unwrap();
    let path = |p: &str| root.join(p).to_string_lossy().into_owned();
    let mut env: Vec<(String, String)> = vec![
        ("HOME".into(), path("home")),
        ("GIT_CONFIG_GLOBAL".into(), path("gitconfig")),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("PATH".into(), format!("{}:{}", path("bin"), std::env::var("PATH").unwrap_or_default())),
        ("TZ".into(), "UTC".into()),
        ("AGENT_FAB_SOCKET_DIR".into(), path("s")),
        ("AGENT_FAB_PI".into(), fixtures().join("fake-pi.mjs").to_string_lossy().into_owned()),
        ("FAKE_PI".into(), path("pi")),
        ("AGENT_FAB_IDLE_MINUTES".into(), "0".into()),
    ];
    for (name, value) in setup["env"].as_object().into_iter().flatten() {
        env.retain(|(n, _)| n != name);
        env.push((name.clone(), value.as_str().unwrap().into()));
    }
    let scenario = setup["scenario"].as_str().map(|name| {
        scenarios.as_array().unwrap().iter().find(|s| s["name"] == name).unwrap_or_else(|| panic!("no scenario {name}"))
    });
    let answers = setup.get("answers").or(scenario.map(|s| &s["answers"])).cloned().unwrap_or(json!([]));
    write("pi/answers.json", &answers.to_string());
    std::fs::create_dir(root.join("app")).unwrap();
    if let Some(scenario) = scenario {
        let workflow = scenario["workflow"].as_str().map(|w| format!("**Workflow:** {w}\n")).unwrap_or_default();
        let ticket = format!("# 01: Add two numbers\n\n**Status:** ready-for-agent\n{workflow}\n- [ ] works\n");
        write(&format!("app/{}", scenario["ticket"].as_str().unwrap()), &ticket);
        write("app/.board/check.sh", scenario["check"].as_str().unwrap());
        for (file, text) in scenario["files"].as_object().into_iter().flatten() {
            let file = file.strip_prefix("~/").map_or(format!("app/{file}"), |home| format!("home/{home}"));
            write(&file, text.as_str().unwrap());
        }
    }
    if setup["workflows"] != false {
        std::fs::create_dir_all(root.join("app/.board")).unwrap();
        // into what the scenario put there already, as the recorder's cpSync does
        std::fs::create_dir_all(root.join("app/.board/workflows")).unwrap();
        let copied = Command::new("cp")
            .arg("-R")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("workflows/."))
            .arg(root.join("app/.board/workflows"))
            .status();
        assert!(copied.unwrap().success());
    }
    for (file, text) in setup["files"].as_object().into_iter().flatten() {
        write(&format!("app/{file}"), text.as_str().unwrap());
    }
    let app = root.join("app");
    let place = Place { socket: socket_of(&app, &root.join("s")), _dir: dir, root: root.clone(), app, env };
    place.git(&["init", "-q", "-b", "main"]);
    place.git(&["add", "-A"]);
    place.git(&["commit", "-q", "--allow-empty", "-m", "first"]);
    for (file, text) in setup["uncommitted"].as_object().into_iter().flatten() {
        write(&format!("app/{file}"), text.as_str().unwrap());
    }
    place
}

/// Sends a request on a connection of its own, and gives the answer
fn ask(socket: &Path, request: &Value) -> Value {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    stream.write_all(format!("{request}\n").as_bytes()).unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap_or_else(|_| panic!("no answer to {request}: {line:?}"))
}

fn ended(child: &mut Child) -> Value {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code().map_or(json!("signal"), |code| json!(code));
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            return json!("hung");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// serve in the place, once it listens
fn serve(place: &Place) -> Child {
    let mut child =
        place.command(&["serve"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while UnixStream::connect(&place.socket).is_err() {
        assert!(child.try_wait().unwrap().is_none() && Instant::now() < deadline, "serve did not listen");
        std::thread::sleep(Duration::from_millis(20));
    }
    child
}

/// Until the run is at this node, or has this status, or else has ended; for a minute at most
/// calls: the board's answers so far, which say why when it does not get there
fn until(place: &Place, id: &str, node: Option<&str>, status: Option<&str>, calls: &[Value]) {
    for tries in 0.. {
        let list = ask(&place.socket, &json!({ "id": 2, "method": "list" }));
        let run = list["result"].as_array().unwrap().iter().find(|r| r["id"] == id).cloned();
        // one that waits for an answer runs on
        let there = run.is_some_and(|run| match (node, status) {
            (Some(node), _) => run["node"] == node && run["status"] == "running",
            (None, Some(status)) => run["status"] == status,
            (None, None) => run["status"] != "running" && run["status"] != "waiting",
        });
        if there {
            break;
        }
        if tries >= 600 {
            let run = ask(&place.socket, &json!({ "id": 3, "method": "run", "params": { "run": id } }));
            panic!("run {id} did not get to {node:?} / {status:?}: {list}\n{run}\nanswers: {calls:?}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // until pi has been asked, or what the board notes of an ended run, its diff and base, is there
    std::thread::sleep(Duration::from_millis(1000));
}

/// What a setup gives, as the recorder has it
fn started(setup: &Value, scenarios: &Value) -> Value {
    let place = place(setup, scenarios);
    let mut child = serve(&place);
    let mut answers = vec![];
    let mut ids: Vec<String> = vec![];
    for ticket in setup["start"].as_array().unwrap() {
        let answer = ask(&place.socket, &json!({ "id": 1, "method": "start_ticket", "params": { "ticket": ticket } }));
        if let Some(id) = answer["result"]["run"]["id"].as_str() {
            ids.push(id.into());
        }
        answers.push(answer);
    }
    // what is done to the first run after its start: wait for a node or status, a board call, a commit on the
    // base, a restart
    let mut calls = vec![];
    // the commits on the base, whose hashes differ from time to time
    let mut bases: Vec<String> = vec![];
    for step in setup["steps"].as_array().into_iter().flatten() {
        let (node, status) = (step["node"].as_str(), step["status"].as_str());
        if node.is_some() || status.is_some() {
            until(&place, &ids[0], node, status, &calls);
        }
        // the question the run asks now
        let asked = || {
            let run = ask(&place.socket, &json!({ "id": 5, "method": "run", "params": { "run": ids[0] } }));
            run["result"]["run"]["pending"]["id"].clone()
        };
        if step["look"] == true {
            calls.push(ask(&place.socket, &json!({ "id": 5, "method": "run", "params": { "run": ids[0] } })));
        }
        if let Some(Value::Object(answer)) = step.get("answer") {
            // run: null for none
            let mut params = json!({ "run": ids[0] });
            for (key, value) in answer {
                params[key] = value.clone();
            }
            if params["run"].is_null() {
                params.as_object_mut().unwrap().shift_remove("run");
            }
            if params["question"] == "<question>" {
                params["question"] = asked();
            }
            calls.push(ask(&place.socket, &json!({ "id": 6, "method": "answer", "params": params })));
        }
        if let Some(name) = step["call"].as_str() {
            let question = asked();
            let given = step["args"].as_array().cloned().unwrap_or_else(|| vec![json!("<run>")]);
            let args: Vec<Value> = given
                .into_iter()
                .map(|a| match a.as_str() {
                    Some("<run>") => json!(ids[0]),
                    Some("<question>") => question.clone(),
                    _ => a,
                })
                .collect();
            let params = json!({ "name": name, "args": args });
            calls.push(ask(&place.socket, &json!({ "id": 4, "method": "call", "params": params })));
        }
        if let Some(base) = step["base"].as_object() {
            // a commit on the base branch, in the repo itself
            for (path, text) in base["files"].as_object().unwrap() {
                let file = place.app.join(path);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, text.as_str().unwrap()).unwrap();
            }
            place.git(&["add", "-A"]);
            place.git(&["commit", "-q", "-m", base["message"].as_str().unwrap()]);
            bases.push(place.git(&["rev-parse", "HEAD"]).trim().to_string());
        }
        if step["restart"] == true {
            place.command(&["stop"]).output().unwrap();
            ended(&mut child);
            child = serve(&place);
        }
    }
    let mut details = vec![];
    for id in ids.iter().filter(|_| setup["stopped"] != true) {
        until(&place, id, None, None, &calls);
        details.push(ask(&place.socket, &json!({ "id": 3, "method": "run", "params": { "run": id } })));
    }
    place.command(&["stop"]).output().unwrap();
    let code = ended(&mut child);
    let mut saved = Map::new();
    let dir = place.app.join(".board/runs");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        let text = std::fs::read_to_string(dir.join(&name)).unwrap();
        saved.insert(name, serde_json::from_str(&text).unwrap());
    }
    let commits: Vec<Value> = ids
        .iter()
        .map(|id| {
            let log = place.git(&["log", "--reverse", "--format=%an: %s", &format!("main..run/{id}")]);
            json!(log.lines().filter(|l| !l.is_empty()).collect::<Vec<_>>())
        })
        .collect();
    let mut result = json!({ "name": setup["name"], "code": code, "answers": answers });
    if setup.get("steps").is_some() {
        result["calls"] = calls.into();
    }
    result["details"] = details.into();
    result["saved"] = saved.into();
    result["commits"] = commits.into();
    // what pi was told, and told while it worked
    if setup.get("steps").is_some() {
        let lines = |name: &str| -> Vec<Value> {
            let text = std::fs::read_to_string(place.root.join("pi").join(name)).unwrap_or_default();
            text.lines().filter(|l| !l.is_empty()).map(|l| serde_json::from_str(l).unwrap()).collect()
        };
        let (told, steered, dialogs) = (lines("told.jsonl"), lines("steered.jsonl"), lines("dialogs.jsonl"));
        result["pi"] = json!({ "told": told, "steered": steered, "dialogs": dialogs });
    }
    let mut result = normal(&result, &Taken { root: &place.root.to_string_lossy(), ids: &ids, bases: &bases }, None);
    // by their ids, which are random
    if let Some(Value::Object(saved)) = result.get_mut("saved") {
        saved.sort_keys();
    }
    result
}

/// What normal takes out: the place, the ids of the runs, the commits on the base
struct Taken<'a> {
    root: &'a str,
    ids: &'a [String],
    bases: &'a [String],
}

/// What differs from place to place and time to time, as the recorder takes it out
fn normal(value: &Value, taken: &Taken, key: Option<&str>) -> Value {
    let Taken { root, ids, bases } = *taken;
    const TIMES: [&str; 8] =
        ["createdAt", "updatedAt", "startedAt", "endedAt", "finishedAt", "activeSince", "at", "checkedAt"];
    const DURATIONS: [&str; 4] = ["activeMs", "elapsedMs", "internal.elapsed_min", "internal.remaining_min"];
    let text = |t: &str| {
        let t = ids
            .iter()
            .enumerate()
            .fold(t.replace(root, "<root>"), |t, (n, id)| t.replace(id.as_str(), &format!("<id{n}>")));
        // pi's session, named by the fake pi's process
        let t = match t.strip_suffix(".jsonl").and_then(|s| s.rsplit_once('/')) {
            Some((dir, pid)) if !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) => {
                format!("{dir}/<pid>.jsonl")
            }
            _ => t,
        };
        // a base commit by its hash, short or long
        static HASH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b[0-9a-f]{7,40}\b").unwrap());
        HASH.replace_all(&t, |found: &regex::Captures| match bases.iter().position(|b| b.starts_with(&found[0])) {
            Some(n) => format!("<base{n}>"),
            None => found[0].to_string(),
        })
        .into_owned()
    };
    match (value, key) {
        (Value::Number(_), Some(key)) if TIMES.contains(&key) => json!("<time>"),
        (Value::Number(_), Some(key)) if DURATIONS.contains(&key) => json!("<ms>"),
        (Value::String(_), Some("commit")) => json!("<commit>"),
        (Value::String(t), _) if uuid(t) => json!("<uuid>"),
        (Value::String(t), _) => json!(text(t)),
        (Value::Array(items), _) => Value::Array(items.iter().map(|v| normal(v, taken, None)).collect()),
        (Value::Object(fields), _) => {
            Value::Object(fields.iter().map(|(k, v)| (text(k), normal(v, taken, Some(k)))).collect())
        }
        (other, _) => other.clone(),
    }
}

/// Whether it is a random UUID, as randomUUID gives it
fn uuid(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    let hex = |p: &str| p.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12])
        && parts.iter().all(|p| hex(p))
        && parts[2].starts_with('4')
        && parts[3].starts_with(['8', '9', 'a', 'b'])
}

/// The places where two values differ, with their paths
fn differ(path: &str, want: &Value, got: &Value, found: &mut Vec<String>) {
    match (want, got) {
        (Value::Object(a), Value::Object(b)) => {
            let keys_a: Vec<&String> = a.keys().collect();
            let keys_b: Vec<&String> = b.keys().collect();
            if keys_a != keys_b {
                found.push(format!("{path}: keys\n  agent-fab: {keys_a:?}\n  here:      {keys_b:?}"));
            }
            for (k, v) in a {
                if let Some(other) = b.get(k) {
                    differ(&format!("{path}.{k}"), v, other, found);
                }
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (n, (x, y)) in a.iter().zip(b).enumerate() {
                differ(&format!("{path}[{n}]"), x, y, found);
            }
        }
        _ if want == got => {}
        _ => found.push(format!("{path}\n  agent-fab: {want}\n  here:      {got}")),
    }
}

#[test]
fn starts_tickets_as_agent_fab_does() {
    let setups = fixture("starts.json");
    let scenarios = fixture("runs.json");
    let recorded = fixture("started.json");
    let only = std::env::var("START_ONLY").ok();
    let mut wrong = vec![];
    for (setup, want) in setups["setups"].as_array().unwrap().iter().zip(recorded.as_array().unwrap()) {
        if only.as_deref().is_some_and(|only| !setup["name"].as_str().unwrap().contains(only)) {
            continue;
        }
        let got = started(setup, &scenarios);
        // to look at what this program did: START_DUMP=<file>
        if let Ok(file) = std::env::var("START_DUMP") {
            std::fs::write(file, serde_json::to_string_pretty(&got).unwrap()).unwrap();
        }
        differ(setup["name"].as_str().unwrap(), want, &got, &mut wrong);
    }
    let shown: Vec<&String> = wrong.iter().take(60).collect();
    assert!(
        wrong.is_empty(),
        "{} differ:\n\n{}",
        wrong.len(),
        shown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n\n")
    );
}
