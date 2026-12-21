//! init does in each place what agent-fab's does there (tests/fixtures/inited.json, recorded with
//! scripts/record-inits.mjs): the same lines, exit code, files, commits and git status. Each place has a
//! home, a git config and a PATH of its own, with a ruff that answers as told. Where answers are typed,
//! it runs in a terminal of its own, which shows what it asks and what is typed.

#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Map, Value, json};

/// What a ruff answers, by what it is told to be (as scripts/record-inits.mjs makes it)
fn ruff(kind: &str) -> &'static str {
    match kind {
        "clean" => "echo '[]'",
        "dirty" => r#"echo '[{"code":"F401"},{"code":"F841"},{"code":"E999"}]'"#,
        "broken" => "echo 'ruff failed' >&2\necho '  cause: Failed to parse pyproject.toml' >&2\nexit 2",
        "noexec" => "echo '[]'",
        _ => panic!("no ruff {kind}"),
    }
}

fn executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn git_path() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap();
    std::env::split_paths(&path)
        .map(|dir| dir.join("git"))
        .find(|git| git.exists())
        .expect("git")
        .canonicalize()
        .unwrap()
}

/// The place as the setup has it: its environment and where the call is made from
fn place(root: &Path, setup: &Value) -> (Vec<(String, String)>, PathBuf) {
    let home = root.join("home");
    std::fs::create_dir(&home).unwrap();
    let author = if setup["author"] == false { "" } else { "[user]\n\tname = Ann\n\temail = ann@example.com\n" };
    std::fs::write(root.join("gitconfig"), format!("{author}[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n"))
        .unwrap();
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    if setup["nogit"] != true {
        std::os::unix::fs::symlink(git_path(), bin.join("git")).unwrap();
    }
    if let Some(kind) = setup["ruff"].as_str() {
        executable(&bin.join("ruff"), &format!("#!/bin/sh\n{}\n", ruff(kind)));
        if kind == "noexec" {
            std::fs::set_permissions(bin.join("ruff"), std::fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
    let mut env = vec![
        ("HOME".to_string(), home.display().to_string()),
        ("GIT_CONFIG_GLOBAL".into(), root.join("gitconfig").display().to_string()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        // nothing but its own: no ruff of the machine
        ("PATH".into(), bin.display().to_string()),
    ];
    for (name, value) in setup["env"].as_object().into_iter().flatten() {
        env.push((name.clone(), value.as_str().unwrap().into()));
    }
    let app = root.join("app");
    for (path, text) in setup["files"].as_object().into_iter().flatten() {
        let file = app.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text.as_str().unwrap()).unwrap();
        if path.ends_with("/bin/ruff") {
            executable(&file, text.as_str().unwrap());
        }
    }
    if let Some(kind) = setup["git"].as_str() {
        std::fs::create_dir_all(&app).unwrap();
        let git = |args: &[&str]| {
            let ran = Command::new("git").args(args).current_dir(&app).env_clear().envs(env.clone()).output().unwrap();
            assert!(ran.status.success(), "{args:?}: {}", String::from_utf8_lossy(&ran.stderr));
        };
        git(&["init", "-q", "-b", "main"]);
        if kind == "commit" {
            git(&["add", "-A"]);
            git(&[
                "-c",
                "user.name=Setup",
                "-c",
                "user.email=setup@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "Before",
            ]);
        }
    }
    let cwd = root.join(setup["cwd"].as_str().unwrap_or(""));
    std::fs::create_dir_all(&cwd).unwrap();
    (env, cwd)
}

fn walk(dir: &Path, under: &str, bundled: &Path, files: &mut Map<String, Value>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if under.is_empty() { name.clone() } else { format!("{under}/{name}") };
        if under.is_empty() && name == ".git" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            walk(&path, &rel, bundled, files);
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let own = rel.strip_prefix(".board/workflows/").map(|rel| bundled.join(rel));
        let shown = if own.is_some_and(|own| std::fs::read_to_string(own).is_ok_and(|own| own == text)) {
            "<bundled>".to_string()
        } else {
            text
        };
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        files.insert(rel, if mode & 0o111 != 0 { json!({ "executable": shown }) } else { json!(shown) });
    }
}

/// The place after the call: its files (agent-fab's own workflow files as <bundled>), commits and status
fn after(root: &Path) -> Value {
    let app = root.join("app");
    let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("workflows");
    let mut files = Map::new();
    if app.exists() {
        walk(&app, "", &bundled, &mut files);
    }
    let git = |args: &[&str]| {
        let ran = Command::new("git")
            .args(args)
            .current_dir(&app)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stderr(Stdio::null())
            .output()
            .unwrap();
        ran.status.success().then(|| String::from_utf8_lossy(&ran.stdout).into_owned())
    };
    let repo = app.join(".git").exists();
    let commits =
        repo.then(|| git(&["log", "--format=%an <%ae> %s", "--name-only"]).unwrap_or_default().trim().to_string());
    let status = repo.then(|| git(&["status", "--porcelain", "--untracked-files=all"]).unwrap());
    json!({ "left": files, "commits": commits, "status": status })
}

/// A question that waits for its answer: what the terminal shows ends so
const ASKS: &str = r"(\] |: )$";

/// What the program shows in a terminal of its own, where each answer is typed once it asks, and its exit
/// code: as scripts/record-inits.mjs runs agent-fab
fn in_a_terminal(command: &mut Command, typed: &[&[u8]]) -> (String, i32) {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let here = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    // the program would hold the terminal open itself
    rustix::io::fcntl_setfd(&here, rustix::io::FdFlags::CLOEXEC).unwrap();
    grantpt(&here).unwrap();
    unlockpt(&here).unwrap();
    let name = ptsname(&here, Vec::new()).unwrap().into_string().unwrap();
    let there = std::fs::File::options().read(true).write(true).open(name).unwrap();
    let mut here = std::fs::File::from(here);
    command.stdin(there.try_clone().unwrap()).stdout(there.try_clone().unwrap()).stderr(there);
    let mut child = command.spawn().unwrap();
    // ours of the other end, or it would never end
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let asks = regex::bytes::Regex::new(ASKS).unwrap();
    let mut answers = typed.iter();
    let (mut shown, mut chunk) = (vec![], [0; 4096]);
    loop {
        // the end, or an error on Linux once the other end is closed
        match here.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => shown.extend_from_slice(&chunk[..read]),
        }
        if asks.is_match(&shown) {
            let Some(answer) = answers.next() else {
                let _ = child.kill();
                panic!("asks more than {typed:?}:\n{}", String::from_utf8_lossy(&shown));
            };
            here.write_all(&[answer, &b"\n"[..]].concat()).unwrap();
        }
    }
    let code = child.wait().unwrap().code().unwrap_or(-1);
    // as scripts/record-inits.mjs has them: the lines without \r
    (String::from_utf8_lossy(&shown).replace('\r', ""), code)
}

fn init(env: &[(String, String)], cwd: &Path, argv: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agent-fab-rs"));
    command.args(argv).current_dir(cwd).env_clear().envs(env.iter().cloned());
    command
}

#[test]
fn does_what_agent_fab_does() {
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inited.json")).unwrap();
    let inited: Vec<Value> = serde_json::from_str(&text).unwrap();
    let mut differ = vec![];
    for setup in &inited {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (env, cwd) = place(&root, setup);
        let strings = |list: &Value| -> Vec<String> {
            list.as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect()
        };
        let run = |argv: &Value| {
            let argv = strings(argv);
            let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
            init(&env, &cwd, &argv).stdin(Stdio::null()).output().unwrap()
        };
        for argv in setup["before"].as_array().into_iter().flatten() {
            run(argv);
        }
        let here = |text: &str| text.replace(&root.display().to_string(), "<dir>");
        let (out, err, code) = if setup["typed"].is_array() {
            let (argv, typed) = (strings(&setup["argv"]), strings(&setup["typed"]));
            let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
            let typed: Vec<&[u8]> = typed.iter().map(String::as_bytes).collect();
            let (shown, code) = in_a_terminal(init(&env, &cwd, &argv).env("TERM", "dumb"), &typed);
            (shown, String::new(), Some(code))
        } else {
            let ran = run(&setup["argv"]);
            let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
            (text(&ran.stdout), text(&ran.stderr), ran.status.code())
        };
        let mut got = after(&root);
        got["out"] = json!(here(&out));
        got["err"] = json!(here(&err));
        got["code"] = json!(code);
        for key in ["out", "err", "code", "left", "commits", "status"] {
            if got[key] != setup[key] {
                differ.push(format!(
                    "{}: {key}\n--- agent-fab\n{}\n--- agent-fab-rs\n{}",
                    setup["name"],
                    serde_json::to_string_pretty(&setup[key]).unwrap(),
                    serde_json::to_string_pretty(&got[key]).unwrap()
                ));
            }
        }
    }
    assert!(differ.is_empty(), "{} of {} differ:\n{}", differ.len(), inited.len(), differ.join("\n\n"));
}

/// Where agent-fab waits for ever, or shows the answer otherwise: Ctrl-D stops init, and an answer that is
/// not UTF-8 is asked again
#[test]
fn stops_at_ctrl_d_and_asks_again_for_what_is_not_utf8() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (env, cwd) = place(&root, &json!({ "files": { "a.txt": "a\n" } }));
    let (shown, code) = in_a_terminal(&mut init(&env, &cwd, &["init", "app"]), &[b"", b"\x04"]);
    assert!(shown.contains("Commit them as the first commit? [Y/n] "), "{shown}");
    assert_eq!(code, 1, "{shown}");
    assert!(!root.join("app/.git").exists(), "{shown}");
    let (shown, code) = in_a_terminal(&mut init(&env, &cwd, &["init", "app"]), &[b"j\xe4", b"n"]);
    assert_eq!(shown.matches("Create one there? [Y/n] ").count(), 2, "{shown}");
    assert!(shown.ends_with("  nothing changed.\n"), "{shown}");
    assert_eq!(code, 1);
}
