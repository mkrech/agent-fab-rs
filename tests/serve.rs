//! agent-fab-rs serve and stop do what agent-fab's do, in the places of tests/fixtures/daemons.json, as
//! scripts/record-daemons.mjs recorded them in tests/fixtures/served.json: what they say, the answers to
//! each request, and the board's files after the daemon stopped.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const BIN: &str = env!("CARGO_BIN_EXE_agent-fab-rs");

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn hostname() -> String {
    let mut name = [0u8; 256];
    // SAFETY: the buffer is as long as said
    unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) };
    let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
    String::from_utf8_lossy(&name[..end]).into_owned()
}

/// The socket of a repo's board, as agent-fab names it
fn socket_of(repo: &Path, dir: &Path) -> PathBuf {
    let base = repo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // one _ per UTF-16 unit, as agent-fab's regex replaces, and "repo" for a name of none
    let name: String = base
        .encode_utf16()
        .map(|unit| match u8::try_from(unit).map(char::from) {
            Ok(c) if c.is_ascii_alphanumeric() || "._-".contains(c) => c,
            _ => '_',
        })
        .take(24)
        .collect();
    let name = if name.is_empty() { "repo".into() } else { name };
    let hash: String =
        Sha256::digest(repo.to_string_lossy().as_bytes()).iter().take(5).map(|b| format!("{b:02x}")).collect();
    dir.join(format!("{name}-{hash}.sock"))
}

struct Place {
    _dir: tempfile::TempDir,
    /// As git names it: /private/var on macOS, where the temporary directory is /var
    root: PathBuf,
    env: Vec<(String, String)>,
    cwd: PathBuf,
    socket: PathBuf,
    /// Somebody else who listens on the socket
    _live: Option<UnixListener>,
}

impl Place {
    fn root(&self) -> PathBuf {
        self.root.clone()
    }

    /// Who listened besides stops, and takes the socket away, as Node does
    fn close(&mut self) {
        if self._live.take().is_some() {
            let _ = std::fs::remove_file(&self.socket);
        }
    }

    fn command(&self, argv: &[String], cwd: &Path) -> Command {
        let mut command = Command::new(BIN);
        command.args(argv).current_dir(cwd).env_clear().envs(self.env.iter().map(|(k, v)| (k, v)));
        command
    }
}

fn place(setup: &Value) -> Place {
    let dir = tempfile::Builder::new().prefix("fab-d-").tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("home")).unwrap();
    std::fs::write(
        root.join("gitconfig"),
        "[user]\n\tname = Ann\n\temail = ann@example.com\n[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n",
    )
    .unwrap();
    std::fs::create_dir(root.join("bin")).unwrap();
    let git = Command::new("sh").args(["-c", "command -v git"]).output().unwrap();
    let git = PathBuf::from(String::from_utf8(git.stdout).unwrap().trim()).canonicalize().unwrap();
    std::os::unix::fs::symlink(&git, root.join("bin/git")).unwrap();
    let path = |p: &str| root.join(p).to_string_lossy().into_owned();
    let mut env: Vec<(String, String)> = vec![
        ("HOME".into(), path("home")),
        ("GIT_CONFIG_GLOBAL".into(), path("gitconfig")),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("PATH".into(), path("bin")),
        ("TZ".into(), "UTC".into()),
        ("AGENT_FAB_SOCKET_DIR".into(), path("s")),
    ];
    for (name, value) in setup["env"].as_object().into_iter().flatten() {
        env.retain(|(n, _)| n != name);
        env.push((name.clone(), value.as_str().unwrap().into()));
    }
    let app = root.join("app");
    std::fs::create_dir(&app).unwrap();
    for args in [&["init", "-q", "-b", "main"][..], &["commit", "-q", "--allow-empty", "-m", "first"]] {
        let done = Command::new(&git).args(args).current_dir(&app).env_clear().envs(env.clone()).status().unwrap();
        assert!(done.success());
    }
    if let Some(exclude) = setup["exclude"].as_str() {
        std::fs::write(app.join(".git/info/exclude"), exclude).unwrap();
    }
    for (file, text) in setup["files"].as_object().into_iter().flatten() {
        let file = app.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text.as_str().unwrap().replace("@ROOT@", &root.to_string_lossy())).unwrap();
    }
    for (name, file) in [("lock", "lock"), ("guard", "lock.takeover")] {
        let holder = match &setup[name] {
            Value::Null | Value::Bool(false) => continue,
            Value::Bool(true) => json!({ "pid": 99999999, "host": "@HOST@", "startedAt": 0 }),
            other => other.clone(),
        };
        let text = match holder {
            Value::String(text) => text,
            mut holder => {
                holder["host"] = json!(holder["host"].as_str().unwrap().replace("@HOST@", &hostname()));
                format!("{holder}\n")
            }
        };
        let path = app.join(".board").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        if let Some(age) = setup[format!("{name}Age")].as_u64() {
            let past = SystemTime::now() - Duration::from_secs(age);
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(past).unwrap();
        }
    }
    let socket = socket_of(&app, &root.join("s"));
    if setup["socket"].is_string() {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(root.join("s")).unwrap();
    }
    if setup["socket"] == "stale" {
        std::fs::write(&socket, "").unwrap();
    }
    let live = (setup["socket"] == "live").then(|| UnixListener::bind(&socket).unwrap());
    let cwd = root.join(setup["cwd"].as_str().unwrap_or("app"));
    Place { _dir: dir, root, env, cwd, socket, _live: live }
}

/// Sends the text on a connection of its own and waits for so many lines
fn ask(socket: &Path, text: &str, lines: usize) -> Vec<String> {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(text.as_bytes()).unwrap();
    let mut read = BufReader::new(stream);
    (0..lines)
        .map(|_| {
            let mut line = String::new();
            read.read_line(&mut line).unwrap_or_else(|e| panic!("no answer to {text}: {e}"));
            line.trim_end_matches('\n').to_string()
        })
        .collect()
}

/// Waits until the daemon listens on its socket, or has ended, or 20 s are gone: whether it listens
fn listening(child: &mut Child, socket: &Path) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    while UnixStream::connect(socket).is_err() {
        if Instant::now() > deadline || child.try_wait().unwrap().is_some() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Its exit code, or the signal it ended by, as Node names it
fn ended(child: &mut Child) -> Value {
    use std::os::unix::process::ExitStatusExt;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return match (status.code(), status.signal()) {
                (Some(code), _) => json!(code),
                (_, Some(libc::SIGINT)) => json!("SIGINT"),
                (_, Some(libc::SIGTERM)) => json!("SIGTERM"),
                (_, signal) => json!(format!("signal {signal:?}")),
            };
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            return json!("hung");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The board's files after: the runs as they were written, the lock, the exclude, the socket
fn after(place: &Place) -> Value {
    let board = place.root().join("app/.board");
    let mut runs = serde_json::Map::new();
    let mut names: Vec<_> =
        std::fs::read_dir(board.join("runs")).into_iter().flatten().flatten().map(|e| e.file_name()).collect();
    names.sort();
    for name in names {
        let text = std::fs::read_to_string(board.join("runs").join(&name)).unwrap();
        runs.insert(name.to_string_lossy().into_owned(), json!(text));
    }
    json!({
        "runs": runs,
        "lock": board.join("lock").exists(),
        "guard": board.join("lock.takeover").exists(),
        "exclude": std::fs::read_to_string(place.root().join("app/.git/info/exclude")).unwrap(),
        "socket": place.socket.exists(),
    })
}

/// What differs from place to place and time to time, as scripts/record-daemons.mjs takes it out
struct Normal {
    root: String,
    socket: String,
    host: String,
}

impl Normal {
    fn text(&self, text: &str) -> String {
        text.replace(&self.socket, "<socket>").replace(&self.root, "<root>").replace(&self.host, "<host>")
    }

    fn log(&self, text: &str) -> String {
        let time = regex::Regex::new(r"(?m)^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z ").unwrap();
        let pid = regex::Regex::new(r"\(PID \d+\)").unwrap();
        pid.replace_all(&time.replace_all(&self.text(text), "<time> "), "(PID <pid>)").into_owned()
    }

    fn answer(&self, line: &str) -> String {
        let mut text = self.text(line);
        if text.contains("\"protocol\":") {
            for (pattern, with) in [
                (r#""pid":\d+"#, r#""pid":"<pid>""#),
                (r#""startedAt":\d+"#, r#""startedAt":"<startedAt>""#),
                (r#""version":"[^"]*""#, r#""version":"<version>""#),
            ] {
                text = regex::Regex::new(pattern).unwrap().replace(&text, with).into_owned();
            }
        }
        // the order of the runs is that of the files in their directory, which is the file system's
        let runs = regex::Regex::new(r#"^(\{"id":\d+,"result":|\{"event":"runs","runs":)(\[.*\])\}$"#).unwrap();
        if let Some(found) = runs.captures(&text).filter(|_| text.contains("\"column\"")) {
            // serde_json reads no half character (\ud83d), which JSON.parse keeps: as text meanwhile
            let mut list: Vec<Value> = serde_json::from_str(&found[2].replace("\\ud", "\\\\ud")).unwrap();
            list.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
            let list = serde_json::to_string(&list).unwrap().replace("\\\\ud", "\\ud");
            text = format!("{}{list}}}", &found[1]);
        }
        text
    }
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect()).unwrap_or_default()
}

/// What serve and stop did in the place of the setup, as served.json has it
fn served(setup: &Value, requests: &[Value]) -> Value {
    let mut place = place(setup);
    let argv = if setup["argv"].is_array() { strings(&setup["argv"]) } else { vec!["serve".into()] };
    let mut child = place
        .command(&argv, &place.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let take = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            pipe.read_to_string(&mut text).unwrap();
            text
        })
    };
    let stdout = take(Box::new(child.stdout.take().unwrap()));
    let stderr = take(Box::new(child.stderr.take().unwrap()));
    let mut answers = vec![];
    let mut stop = None;
    if let Some(end) = setup["end"].as_str() {
        listening(&mut child, &place.socket);
        let wanted: Vec<&Value> = match &setup["requests"] {
            Value::Bool(true) => requests.iter().collect(),
            Value::Array(some) => some.iter().map(|i| &requests[i.as_u64().unwrap() as usize]).collect(),
            _ => vec![],
        };
        for request in wanted {
            answers.push(ask(
                &place.socket,
                request["send"].as_str().unwrap(),
                request["lines"].as_u64().unwrap() as usize,
            ));
        }
        match end {
            "stop" => {
                let ran = place.command(&["stop".into()], &place.root().join("app")).output().unwrap();
                stop = Some(json!({
                    "stdout": String::from_utf8_lossy(&ran.stdout),
                    "stderr": String::from_utf8_lossy(&ran.stderr),
                    "code": ran.status.code(),
                }));
            }
            "SIGTERM" | "SIGINT" => {
                let signal = if end == "SIGTERM" { libc::SIGTERM } else { libc::SIGINT };
                // SAFETY: a signal to the child this started
                unsafe { libc::kill(child.id() as libc::pid_t, signal) };
            }
            _ => {}
        }
    }
    let code = ended(&mut child);
    place.close();
    let normal = Normal {
        root: place.root().to_string_lossy().into_owned(),
        socket: place.socket.to_string_lossy().into_owned(),
        host: hostname(),
    };
    let mut after = after(&place);
    for (_, text) in after["runs"].as_object_mut().unwrap() {
        *text = json!(normal.text(text.as_str().unwrap()));
    }
    after["exclude"] = json!(normal.text(after["exclude"].as_str().unwrap()));
    let mut result = json!({
        "name": setup["name"],
        "code": code,
        "stdout": normal.text(&stdout.join().unwrap()),
        "stderr": normal.log(&stderr.join().unwrap()),
        "answers": answers.iter().map(|lines| lines.iter().map(|l| normal.answer(l)).collect::<Vec<_>>()).collect::<Vec<_>>(),
        "after": after,
    });
    if let Some(mut stop) = stop {
        for name in ["stdout", "stderr"] {
            stop[name] = json!(normal.text(stop[name].as_str().unwrap()));
        }
        result["stop"] = stop;
    }
    result
}

#[test]
fn does_what_agent_fab_does() {
    let setups = fixture("daemons.json");
    let requests = setups["requests"].as_array().unwrap();
    let recorded = fixture("served.json");
    let mut differ = vec![];
    for (setup, wanted) in setups["setups"].as_array().unwrap().iter().zip(recorded.as_array().unwrap()) {
        let got = served(setup, requests);
        if &got != wanted {
            eprintln!("{}:\n  agent-fab:    {wanted}\n  agent-fab-rs: {got}", setup["name"]);
            differ.push(setup["name"].to_string());
        }
    }
    assert!(
        differ.is_empty(),
        "{} of {} differ: {}",
        differ.len(),
        recorded.as_array().unwrap().len(),
        differ.join(", ")
    );
}

#[test]
fn says_what_it_does_not_do_yet() {
    let place = place(&json!({}));
    let mut child = place.command(&["serve".into()], &place.cwd).stderr(Stdio::null()).spawn().unwrap();
    assert!(listening(&mut child, &place.socket), "serve did not listen: {}", ended(&mut child));
    let answer = ask(&place.socket, "{\"id\":1,\"method\":\"backlog\"}\n{\"id\":2,\"method\":\"shutdown\"}\n", 2);
    assert_eq!(answer[0], r#"{"id":1,"error":{"message":"backlog is not in agent-fab-rs yet"}}"#);
    assert_eq!(answer[1], r#"{"id":2,"result":true}"#);
    assert_eq!(ended(&mut child), json!(0));
}

#[test]
fn leaves_alone_what_it_cannot_write_back_whole() {
    // an empty board gets no .board/runs, as agent-fab makes it only to write a run
    let empty = place(&json!({}));
    let mut child = empty.command(&["serve".into()], &empty.cwd).stderr(Stdio::null()).spawn().unwrap();
    assert!(listening(&mut child, &empty.socket), "serve did not listen: {}", ended(&mut child));
    ask(&empty.socket, "{\"id\":1,\"method\":\"shutdown\"}\n", 1);
    assert_eq!(ended(&mut child), json!(0));
    assert!(!empty.root.join("app/.board/runs").exists());
    // a run deeper than it reads is listed, and its file stays as it was
    let deep = format!("{}1{}", "[".repeat(80), "]".repeat(80));
    let run = format!(r#"{{"id":"cc0001","title":"deep","status":"running","history":[],"context":{{"a":{deep}}}}}"#);
    let saved = place(&json!({ "files": { ".board/runs/cc0001.json": run } }));
    let mut child = saved.command(&["serve".into()], &saved.cwd).stderr(Stdio::null()).spawn().unwrap();
    assert!(listening(&mut child, &saved.socket), "serve did not listen: {}", ended(&mut child));
    let answer = ask(&saved.socket, "{\"id\":1,\"method\":\"list\"}\n{\"id\":2,\"method\":\"shutdown\"}\n", 2);
    assert!(answer[0].contains(r#""id":"cc0001""#) && answer[0].contains(r#""status":"interrupted""#), "{}", answer[0]);
    assert_eq!(ended(&mut child), json!(0));
    assert_eq!(std::fs::read_to_string(saved.root.join("app/.board/runs/cc0001.json")).unwrap(), run);
}
