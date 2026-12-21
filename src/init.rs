//! agent-fab init: sets a repo up for agent-fab step by step, as agent-fab does it
//! (src/board/setup.ts and check-template.ts), with its questions and words:
//!
//! 1. a git repo with a first commit, made when there is none (with a skeleton for an empty directory)
//! 2. agent-fab's workflows in .board/workflows/ and a .board/check.sh for the project's stack, with
//!    ruff for Python if wanted
//! 3. the repo's agent in .board/config.json
//! 4. check.sh shown
//! 5. .board/ committed, and nothing else
//!
//! Every question has a default. With --yes it takes them all without asking; without a terminal
//! and without --yes it neither makes a repo nor commits.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::workflow::validate::AGENTS;
use crate::{Outcome, bundled, exit, node};

const STACKS: [&str; 3] = ["node", "python", "plain"];
const CONFIG_FILE: &str = ".board/config.json";

/// What answers the questions
trait Ask {
    fn confirm(&mut self, question: &str, yes: bool) -> bool;
    fn choose(&mut self, question: &str, options: &[&'static str], default: &'static str) -> &'static str;
}

/// Every default, for --yes
struct Defaults;

impl Ask for Defaults {
    fn confirm(&mut self, _question: &str, yes: bool) -> bool {
        yes
    }

    fn choose(&mut self, _question: &str, _options: &[&'static str], default: &'static str) -> &'static str {
        default
    }
}

/// The person at the terminal; an empty answer takes the default. The end of the input (Ctrl-D) stops init
/// as Ctrl-C does, where agent-fab waits on for ever. An answer that is not UTF-8 is read as Node does
struct Terminal;

impl Terminal {
    fn ask(question: &str) -> String {
        print!("{question}");
        let _ = std::io::stdout().flush();
        let mut line = vec![];
        loop {
            match std::io::stdin().lock().read_until(b'\n', &mut line) {
                // a signal: the line goes on
                Err(why) if why.kind() == std::io::ErrorKind::Interrupted => continue,
                Ok(0) | Err(_) if line.is_empty() => {
                    println!();
                    std::process::exit(exit::FAILED.into());
                }
                _ => return crate::workflow::trim(&String::from_utf8_lossy(&line)).to_string(),
            }
        }
    }
}

impl Ask for Terminal {
    fn confirm(&mut self, question: &str, yes: bool) -> bool {
        loop {
            let options = if yes { "[Y/n]" } else { "[y/N]" };
            let answer = Self::ask(&format!("  ? {question} {options} "));
            match answer.to_lowercase().as_str() {
                "" => return yes,
                "y" | "yes" | "j" | "ja" => return true,
                "n" | "no" | "nein" => return false,
                _ => {}
            }
        }
    }

    fn choose(&mut self, question: &str, options: &[&'static str], default: &'static str) -> &'static str {
        loop {
            let list: Vec<String> = options
                .iter()
                .enumerate()
                .map(|(i, o)| format!("{}) {o}{}", i + 1, if *o == default { " (default)" } else { "" }))
                .collect();
            let answer = Self::ask(&format!("  ? {question}\n    {}: ", list.join("  ")));
            if answer.is_empty() {
                return default;
            }
            // as agent-fab looks up options[Number(answer) - 1]
            let index = js_number(&answer).map(|n| n - 1.0).filter(|i| i.fract() == 0.0 && *i >= 0.0);
            if let Some(option) = index.and_then(|i| options.get(i as usize)) {
                return option;
            }
            if let Some(option) = options.iter().find(|o| **o == answer.to_lowercase()) {
                return option;
            }
        }
    }
}

/// A text as JS Number() reads it, for a text without space around it that is not empty: None for NaN
fn js_number(text: &str) -> Option<f64> {
    let radix =
        |prefix: [&str; 2], radix| {
            let digits = text.strip_prefix(prefix[0]).or_else(|| text.strip_prefix(prefix[1]))?;
            let valid = !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix));
            // as a float: many digits are no error for JS
            Some(valid.then(|| {
                digits.chars().fold(0.0, |n, c| n * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0)))
            }))
        };
    for (prefix, base) in [(["0x", "0X"], 16), (["0o", "0O"], 8), (["0b", "0B"], 2)] {
        if let Some(number) = radix(prefix, base) {
            return number;
        }
    }
    match text {
        "Infinity" | "+Infinity" => return Some(f64::INFINITY),
        "-Infinity" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    // Rust also takes inf and NaN, which JS does not
    let decimal = text.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'));
    decimal.then(|| text.parse().ok()).flatten()
}

/// One line of what it does, at once
fn log(line: &str) {
    // nobody there to read it is no failure
    let _ = writeln!(std::io::stdout(), "{line}");
}

/// git in the directory; its error with the command, as agent-fab words it
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let ran = Command::new("git").args(args).current_dir(dir).output();
    let failed = |why: String| format!("git {}: {}", args.join(" "), why.trim());
    match ran {
        Ok(ran) if ran.status.success() => Ok(String::from_utf8_lossy(&ran.stdout).into_owned()),
        Ok(ran) => {
            let stderr = String::from_utf8_lossy(&ran.stderr).into_owned();
            Err(failed(if stderr.trim().is_empty() {
                format!("Command failed: git {}", args.join(" "))
            } else {
                stderr
            }))
        }
        Err(why) => Err(failed(node::spawn_error(&why, "spawn", "git"))),
    }
}

fn top_level(dir: &Path) -> Option<PathBuf> {
    git(dir, &["rev-parse", "--show-toplevel"]).ok().map(|top| PathBuf::from(top.trim()))
}

/// Commit with the author git has; agent-fab's only when there is none, without changing the config
fn commit(repo: &Path, message: &str, paths: Option<&[&str]>, allow_empty: bool) -> Result<(), String> {
    let author = git(repo, &["config", "user.name"]).is_ok() && git(repo, &["config", "user.email"]).is_ok();
    let mut args: Vec<&str> = vec![];
    if !author {
        args.extend(["-c", "user.name=agent-fab", "-c", "user.email=agent-fab@localhost"]);
    }
    args.extend(["commit", "-q", "--no-verify"]);
    if allow_empty {
        args.push("--allow-empty");
    }
    args.extend(["-m", message]);
    if let Some(paths) = paths {
        args.extend(["--only", "--"]);
        args.extend(paths);
    }
    git(repo, &args).map(|_| ())
}

/// A file written as agent-fab writes it; it copies its workflow files, so it names its own copy, too, where
/// they cannot be written
fn write(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|why| node::file_error(&why, "open", path))
}

fn mkdir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|why| node::file_error(&why, "mkdir", dir))
}

fn skeleton(dir: &Path, stack: &str) -> Result<(), String> {
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    write(&dir.join("README.md"), &format!("# {name}\n\nProject run with agent-fab.\n"))?;
    let (ignore, project) = match stack {
        "python" => (
            "__pycache__/\n*.pyc\n.venv/\n.pytest_cache/\n",
            Some((
                "pyproject.toml",
                format!("[project]\nname = \"{name}\"\nversion = \"0.0.0\"\nrequires-python = \">=3.10\"\n"),
            )),
        ),
        "node" => {
            let package = serde_json::json!({
                "name": name, "version": "0.0.0", "private": true, "type": "module", "scripts": { "test": "node --test" }
            });
            let text = format!("{}\n", serde_json::to_string_pretty(&package).unwrap_or_default());
            ("node_modules/\n", Some(("package.json", text)))
        }
        _ => ("", None),
    };
    write(&dir.join(".gitignore"), ignore)?;
    if let Some((file, text)) = project {
        write(&dir.join(file), &text)?;
    }
    Ok(())
}

/// The project's kind, by its files
fn stack_of(repo: &Path) -> &'static str {
    let has = |name: &str| repo.join(name).exists();
    let test_py = || {
        std::fs::read_dir(repo).into_iter().flatten().flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with("test_") && name.ends_with(".py") && name.len() >= "test_.py".len()
        })
    };
    if has("package.json") {
        "node"
    } else if has("uv.lock") {
        "python-uv"
    } else if has("pyproject.toml") || has("setup.py") || has("requirements.txt") || test_py() {
        "python"
    } else if has("Cargo.toml") {
        "rust"
    } else if has("go.mod") {
        "go"
    } else {
        "unknown"
    }
}

fn python(stack: &str) -> bool {
    matches!(stack, "python" | "python-uv")
}

/// Whether any line of the text matches
fn any_line(text: &str, matches: impl Fn(&str) -> bool) -> bool {
    text.split('\n').any(matches)
}

/// "errors": agent-fab's choice, real errors only; "project": the rules that the project has set itself,
/// which --select would overrule
fn ruff_rules(repo: &Path) -> &'static str {
    if repo.join("ruff.toml").exists() || repo.join(".ruff.toml").exists() {
        return "project";
    }
    let pyproject = std::fs::read_to_string(repo.join("pyproject.toml")).unwrap_or_default();
    let own = |line: &str| {
        let rest = line.trim_start_matches(crate::workflow::space);
        rest.strip_prefix("[tool.ruff").is_some_and(|rest| rest.starts_with([']', '.']))
    };
    if any_line(&pyproject, own) { "project" } else { "errors" }
}

fn ruff_args(rules: &str) -> Vec<&'static str> {
    if rules == "errors" { vec!["check", "--select", "E9,F", "."] } else { vec!["check", "."] }
}

fn ruff_command(stack: &str, rules: &str) -> String {
    format!("{}ruff {}", if stack == "python-uv" { "uv run " } else { "" }, ruff_args(rules).join(" "))
}

/// The ruff that a run's checks would find: the one on the PATH, or with uv the one the project locks (a
/// run's worktree gets its own .venv). The file is the one there is here to try it with
fn find_ruff(repo: &Path, stack: &str) -> (bool, Option<PathBuf>) {
    let locked = stack == "python-uv"
        && any_line(&std::fs::read_to_string(repo.join("uv.lock")).unwrap_or_default(), |l| l == "name = \"ruff\"");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).filter(|d| !d.as_os_str().is_empty()).collect();
    if locked {
        dirs.push(repo.join(".venv").join("bin"));
    }
    let file = dirs.into_iter().map(|dir| dir.join("ruff")).find(|file| file.exists());
    (locked || file.is_some(), file)
}

/// How many places ruff reports in the code there is, or why it could not check it
fn try_ruff(ruff: &Path, repo: &Path, rules: &str) -> Result<usize, String> {
    let mut args = ruff_args(rules);
    args.extend(["--no-cache", "--output-format", "json"]);
    let ran = Command::new(ruff).args(&args).current_dir(repo).output();
    let ran = match ran {
        Ok(ran) => ran,
        Err(why) => return Err(node::spawn_error(&why, "spawnSync", &ruff.display().to_string())),
    };
    if let Ok(Value::Array(found)) = serde_json::from_slice(&ran.stdout) {
        return Ok(found.len());
    }
    let stderr = String::from_utf8_lossy(&ran.stderr);
    let lines: Vec<&str> = stderr.split('\n').map(crate::workflow::trim).filter(|l| !l.is_empty()).take(3).collect();
    let status = ran.status.code().map_or("null".into(), |c| c.to_string());
    Err(if lines.is_empty() { format!("exit {status}") } else { lines.join(" · ") })
}

/// Whether the new check.sh of a Python project runs ruff, and with which rules. Yes by default when it is
/// installed: a check.sh that calls a ruff that is not there fails every run
fn ask_for_ruff(repo: &Path, stack: &str, ask: Option<&mut dyn Ask>) -> Option<&'static str> {
    let (installed, file) = find_ruff(repo, stack);
    let rules = ruff_rules(repo);
    if !installed {
        log("  ruff, a linter for Python, is not installed (brew install ruff, or uv tool install ruff)");
    }
    let which = if rules == "errors" { "real errors only, no style rules" } else { "with the project's own settings" };
    let question = format!("Run ruff in the checks ({which})?");
    let wanted = match ask {
        Some(ask) => ask.confirm(&question, installed),
        None => installed,
    };
    if !wanted {
        return None;
    }
    if !installed {
        log("  the checks fail until ruff is installed");
    }
    let found = file.map_or(Ok(0), |file| try_ruff(&file, repo, rules));
    let command = ruff_command(stack, rules);
    match found {
        Err(why) => log(&format!(
            "  ruff could not check the code, so the checks will fail until that is solved ({command}): {why}"
        )),
        Ok(0) => {}
        Ok(found) => log(&format!(
            "  ruff reports {found} place(s) in the code there is: fix them before the first run ({command}), or that run has to"
        )),
    }
    Some(rules)
}

const HEADER: &str = "#!/bin/sh
# Checks for agent-fab runs (runs in the run's worktree). Adapt and commit.
# Convention: fails if tests fail or no tests are found;
# with AGENT_FAB_ALLOW_NO_TESTS=1 (or PI_FAB_ALLOW_NO_TESTS=1) missing tests are allowed.
set -e
";

const ALLOWED: &str = r#""${AGENT_FAB_ALLOW_NO_TESTS:-${PI_FAB_ALLOW_NO_TESTS:-0}}" = 1"#;

fn ruff_lines(stack: &str, rules: Option<&str>) -> String {
    let Some(rules) = rules else { return String::new() };
    let what = if rules == "errors" {
        "real errors only (syntax, unknown names, unused imports and variables), no style rules"
    } else {
        "with the project's own settings"
    };
    format!("# ruff: {what}\n{}\n", ruff_command(stack, rules))
}

/// For Python: pytest when it is there, else unittest; and when it finds no test
fn python_check(py: &str, prepare: &str) -> String {
    format!(
        r#"{HEADER}{prepare}
if {py} -c 'import pytest' 2>/dev/null; then
  set +e; {py} -m pytest -q; rc=$?; set -e
  # pytest: exit 5 = no tests found
  if [ $rc = 5 ] && [ {ALLOWED} ]; then exit 0; fi
  exit $rc
fi
dir=.
if [ -d tests ]; then dir=tests; fi
set +e; out=$({py} -m unittest discover -s "$dir" -v 2>&1); rc=$?; set -e
printf '%s\n' "$out"
if printf '%s\n' "$out" | grep -q '^Ran 0 tests'; then
  if [ {ALLOWED} ]; then exit 0; fi
  echo "FAIL: no tests found"
  exit 1
fi
exit $rc
"#
    )
}

/// The .board/check.sh for the stack; a Python project's runs ruff before the tests, with these rules
fn check_template(stack: &str, ruff: Option<&str>) -> String {
    match stack {
        // node --test is green without a test file: that counts as no tests found, as for pytest
        "node" => format!(
            r#"{HEADER}# node --test without test files is green: detect "0 tests" in the TAP or spec summary
# (other reporters, e.g. dot or junit: adapt the pattern; Jest/Vitest fail without tests anyway)
set +e; out=$(npm test 2>&1); rc=$?; set -e
printf '%s\n' "$out"
# colours (FORCE_COLOR, e.g. under node --test in a terminal) would hide the summary from grep
esc=$(printf '\033')
if printf '%s\n' "$out" | sed "s/$esc\[[0-9;]*m//g" | grep -Eq '^(# tests 0|ℹ tests 0)$'; then
  if [ {ALLOWED} ]; then exit 0; fi
  echo "FAIL: no tests found"
  exit 1
fi
exit $rc
"#
        ),
        "python-uv" => python_check("uv run python", &format!("uv sync --locked\n{}", ruff_lines(stack, ruff))),
        "python" => python_check("python3", &ruff_lines(stack, ruff)),
        "rust" => format!("{HEADER}cargo build --all-targets\ncargo test\n"),
        "go" => format!("{HEADER}go vet ./...\ngo test ./...\n"),
        _ => format!("{HEADER}echo \"FAIL: no stack detected: adapt .board/check.sh (build, lint, tests)\"\nexit 1\n"),
    }
}

/// agent-fab's workflows into .board/workflows and a check.sh; what is there already stays as it is
fn install(repo: &Path, ruff: Option<&str>) -> Result<(), String> {
    let target = repo.join(".board").join("workflows");
    let (mut created, mut kept) = (0, 0);
    for (name, text) in bundled::FILES {
        let to = target.join(name);
        mkdir(to.parent().unwrap_or(&target))?;
        // a repo set up before .dot has the same workflow as .fabro: that one stays
        let fabro = name.strip_suffix(".dot").map(|stem| target.join(format!("{stem}.fabro")));
        if to.exists() || fabro.is_some_and(|f| f.exists()) {
            kept += 1;
        } else {
            write(&to, text)?;
            created += 1;
        }
    }
    let kept_note = if kept > 0 { format!(", {kept} kept (exist already)") } else { String::new() };
    log(&format!("  .board/workflows/: {created} file(s) created{kept_note}"));
    let check = repo.join(".board").join("check.sh");
    if check.exists() {
        log("  .board/check.sh: kept (exists already)");
        return Ok(());
    }
    let stack = stack_of(repo);
    write_executable(&check, &check_template(stack, ruff))?;
    let what = if stack == "unknown" { "an unknown stack, adapt it" } else { stack };
    log(&format!(
        "  .board/check.sh: created (template for {what}{})",
        if ruff.is_some() { ", with ruff" } else { "" }
    ));
    Ok(())
}

fn write_executable(path: &Path, text: &str) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o755);
    let mut file = options.open(path).map_err(|why| node::file_error(&why, "open", path))?;
    file.write_all(text.as_bytes()).map_err(|why| node::file_error(&why, "write", path))
}

/// The agent in the repo's .board/config.json, as agent-fab reads it: none without the file, and why
/// the file is wrong. One that cannot be read is wrong, too; one that is not UTF-8 is read as Node does
fn config_agent(repo: &Path) -> Result<Option<String>, String> {
    let file = repo.join(CONFIG_FILE);
    let invalid = |why: String| format!("{} is not valid JSON: {why}", file.display());
    let text = match std::fs::read(&file) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(why) => return Err(invalid(node::unreadable(&file, &why))),
    };
    let data = node::json_parse(&text).map_err(invalid)?;
    let Value::Object(data) = data else {
        return Err(format!("{} must hold a JSON object, e.g. {{\"agent\": \"opencode\"}}", file.display()));
    };
    let agent = match data.get("agent") {
        None => None,
        Some(Value::String(agent)) if !crate::workflow::trim(agent).is_empty() => {
            Some(crate::workflow::trim(agent).to_string())
        }
        Some(_) => return Err(format!("{}: agent must be the name of an agent, e.g. \"opencode\"", file.display())),
    };
    if data.get("zebra").is_some_and(|zebra| !zebra.is_boolean()) {
        return Err(format!("{}: zebra must be true or false", file.display()));
    }
    Ok(agent)
}

/// Its arguments as agent-fab reads them, and the agent from --agent or AGENT_FAB_AGENT to propose
pub fn init(args: &[String], agent: Option<String>) -> Outcome {
    let usage = |note: String| Outcome { out: String::new(), notes: vec![note], code: exit::USAGE };
    let (mut dir, mut stack, mut yes) = (None, None, false);
    for arg in args {
        if arg == "-y" || arg == "--yes" {
            yes = true;
        } else if let Some(named) = arg.strip_prefix("--").and_then(|s| STACKS.iter().find(|stack| **stack == s)) {
            stack = Some(*named);
        } else if arg.starts_with('-') {
            return usage(format!("Unknown option for init: {arg} (see agent-fab --help)"));
        } else if let Some(first) = &dir {
            return usage(format!("init takes one directory, got {first} and {arg}"));
        } else {
            dir = Some(arg.clone());
        }
    }
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let setup = Setup { stack, yes, interactive, agent };
    let dir = dir.map_or_else(|| std::env::current_dir().unwrap_or_default(), PathBuf::from);
    match setup.run(&dir) {
        Ok(code) => Outcome { out: String::new(), notes: vec![], code },
        Err(why) => Outcome { out: String::new(), notes: vec![why], code: exit::FAILED },
    }
}

struct Setup {
    /// The skeleton for a new, empty repo
    stack: Option<&'static str>,
    yes: bool,
    /// Whether there is a terminal to ask
    interactive: bool,
    /// The agent to propose
    agent: Option<String>,
}

/// a/./b/../c as a/c, from the current directory, as Node's path.resolve gives it
fn resolved(dir: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in std::env::current_dir().unwrap_or_default().join(dir).components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

impl Setup {
    fn run(&self, dir: &Path) -> Result<u8, String> {
        let can_ask = self.yes || self.interactive;
        let mut ask: Box<dyn Ask> = if self.yes || !self.interactive { Box::new(Defaults) } else { Box::new(Terminal) };
        let dir = resolved(dir);
        let shown = dir.display();

        log("1. Git repository");
        let repo = match dir.exists().then(|| top_level(&dir)).flatten() {
            Some(repo) => {
                let of = if repo != dir { format!(" (the repo of {shown})") } else { String::new() };
                log(&format!("  found: {}{of}", repo.display()));
                if git(&repo, &["rev-parse", "--verify", "HEAD"]).is_err() {
                    let question = "The repo has no commit yet. Commit the files that are there as the first commit?";
                    if !can_ask || !ask.confirm(question, true) {
                        log(
                            "  agent-fab needs at least one commit. Commit something first, then run agent-fab init again.",
                        );
                        return Ok(exit::FAILED);
                    }
                    git(&repo, &["add", "-A"])?;
                    commit(&repo, "init", None, true)?;
                    log("  created the first commit");
                }
                repo
            }
            None => {
                if !can_ask {
                    log(&format!(
                        "  no git repository in {shown}. Run agent-fab init in a terminal to create one, or pass --yes."
                    ));
                    return Ok(exit::FAILED);
                }
                if !ask.confirm(&format!("No git repository in {shown}. Create one there?"), true) {
                    log("  nothing changed.");
                    return Ok(exit::FAILED);
                }
                mkdir(&dir)?;
                let empty =
                    std::fs::read_dir(&dir).map_err(|why| node::file_error(&why, "scandir", &dir))?.next().is_none();
                let mut stack = None;
                if empty {
                    let question = "Project type for the skeleton (project file, README, .gitignore)";
                    stack = Some(self.stack.unwrap_or_else(|| ask.choose(question, &STACKS, "plain")));
                } else if !ask.confirm("The directory has files. Commit them as the first commit?", true) {
                    log("  nothing changed.");
                    return Ok(exit::FAILED);
                }
                git(&dir, &["init", "-q", "-b", "main"])?;
                if let Some(stack) = stack {
                    skeleton(&dir, stack)?;
                }
                git(&dir, &["add", "-A"])?;
                commit(&dir, "init", None, false)?;
                let what = stack.map_or(", existing files".into(), |stack| format!(", {stack} skeleton"));
                log(&format!("  created: {shown} (branch main{what}, first commit)"));
                dir.clone()
            }
        };

        log("2. agent-fab files");
        let stack = stack_of(&repo);
        let ruff = if !repo.join(".board").join("check.sh").exists() && python(stack) {
            ask_for_ruff(&repo, stack, if can_ask { Some(ask.as_mut()) } else { None })
        } else {
            None
        };
        install(&repo, ruff)?;

        log("3. Agent");
        let agent = match config_agent(&repo) {
            Ok(agent) => agent,
            Err(why) => {
                log(&format!("  {why}: fix or delete it, then run agent-fab init again."));
                return Ok(exit::FAILED);
            }
        };
        if repo.join(CONFIG_FILE).exists() {
            let which = agent.map(|a| format!(", agent {a}")).unwrap_or_default();
            log(&format!("  {CONFIG_FILE}: kept (exists already{which})"));
        } else {
            let agents: Vec<&'static str> = AGENTS.iter().map(|a| a.id).collect();
            let proposed =
                self.agent.as_deref().and_then(|a| agents.iter().find(|known| **known == a)).unwrap_or(&"pi");
            let question = "Coding agent for this repo's runs (--agent and AGENT_FAB_AGENT still win)";
            let agent = if can_ask { ask.choose(question, &agents, proposed) } else { proposed };
            let config = serde_json::to_string_pretty(&serde_json::json!({ "agent": agent })).unwrap_or_default();
            write(&repo.join(CONFIG_FILE), &format!("{config}\n"))?;
            log(&format!(
                "  {CONFIG_FILE}: created (agent {agent}; change it there, the daemon reads it when it starts)"
            ));
        }

        let check = repo.join(".board").join("check.sh");
        log("4. .board/check.sh: every run's checks call it; it fails without tests. Adapt it to your project:");
        log("  ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄");
        let text = std::fs::read(&check).map_err(|why| node::unreadable(&check, &why))?;
        for line in String::from_utf8_lossy(&text).trim_end_matches(crate::workflow::space).split('\n') {
            log(&format!("  {line}"));
        }
        log("  ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄");

        log("5. Commit");
        git(&repo, &["add", "--", ".board"])?;
        let staged = !git(&repo, &["diff", "--cached", "--name-only", "--", ".board"])?.trim().is_empty();
        if !staged {
            log("  nothing new in .board/ to commit.");
        } else if can_ask && ask.confirm("Commit .board/ now? Runs only see committed files.", true) {
            commit(&repo, "Set up agent-fab", Some(&[".board"]), false)?;
            log("  committed .board/ (only .board/, nothing else in the repo).");
        } else {
            log("  not committed. Before the first run: git add .board && git commit -m \"Set up agent-fab\"");
        }

        log("");
        log("Ready. Next:");
        log(&format!("  agent-fab {}", repo.display()));
        log("      open the board (n: new ticket, s: start it)");
        log("  pi install npm:agent-fab");
        log("      optional: see and answer the board from pi");
        Ok(exit::OK)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_numbers_as_js_does() {
        // what Number() gives for each, from node
        let numbers = [
            ("1", Some(1.0)),
            ("02", Some(2.0)),
            ("+2", Some(2.0)),
            ("2.0", Some(2.0)),
            ("2.", Some(2.0)),
            ("0x2", Some(2.0)),
            ("0X2", Some(2.0)),
            ("0b10", Some(2.0)),
            ("0o2", Some(2.0)),
            ("1e0", Some(1.0)),
            ("2e-0", Some(2.0)),
            (".2e1", Some(2.0)),
            ("-1", Some(-1.0)),
            ("1.5", Some(1.5)),
            ("Infinity", Some(f64::INFINITY)),
            ("inf", None),
            ("NaN", None),
            ("1_0", None),
            ("1n", None),
            ("٢", None),
            ("0x", None),
            ("+0x2", None),
            ("00x2", None),
            ("2e", None),
            (".", None),
        ];
        for (text, number) in numbers {
            assert_eq!(js_number(text), number, "{text}");
        }
    }

    #[test]
    fn reads_a_config_that_is_not_utf8_as_node_does() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir(repo.path().join(".board")).unwrap();
        std::fs::write(repo.path().join(CONFIG_FILE), b"{\"agent\": \" opencode\", \"note\": \"caf\xe9\"}").unwrap();
        assert_eq!(config_agent(repo.path()), Ok(Some("opencode".into())));
        std::fs::remove_file(repo.path().join(CONFIG_FILE)).unwrap();
        assert_eq!(config_agent(repo.path()), Ok(None));
    }
}
