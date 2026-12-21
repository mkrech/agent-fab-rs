//! `agent-fab-rs run`: goes the way that agent-fab itself went, see scripts/record-runs.mjs
#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::{output, program, text};
use serde_json::{Value, json};
use tempfile::TempDir;

const TICKET: &str = ".scratch/calc/issues/01-add.md";

/// A repo with one ticket, and a pi that answers as said, in a home directory
struct Place {
    dir: TempDir,
    root: PathBuf,
}

const APPROVE: &str = "{\"preferred_next_label\": \"Approve\"}";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", text(&out.stderr));
    text(&out.stdout).trim().into()
}

/// Not the one in PATH, as that may be a version manager, which sets itself up in each new home directory
fn node() -> &'static str {
    static NODE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NODE.get_or_init(|| {
        let out = Command::new("node").args(["-p", "process.execPath"]).output().unwrap();
        text(&out.stdout).trim().into()
    })
}

fn executable(file: &Path) {
    let all = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(file, all).unwrap();
}

/// The ticket of a run, which may name its workflow
fn ticket_text(workflow: Option<&str>) -> String {
    let workflow = workflow.map(|name| format!("**Workflow:** {name}\n")).unwrap_or_default();
    format!("# 01: Add two numbers\n\n**Status:** ready-for-agent\n{workflow}\n- [ ] works\n")
}

/// The workflows of this program, as the repo's own
fn copy_workflows(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_workflows(&entry.path(), &to.join(entry.file_name()));
        } else {
            std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
}

impl Place {
    fn new(ticket: &str, check: &str, answers: &Value) -> Place {
        Place::with(ticket, None, false, &json!({}), check, answers)
    }

    /// files: more of the repo, by path, and of the home directory with ~/. bundled: without a copy of the
    /// workflows in the repo, which agent-fab would need
    fn with(ticket: &str, workflow: Option<&str>, bundled: bool, files: &Value, check: &str, answers: &Value) -> Place {
        let dir = common::sockets();
        let root = dir.path().canonicalize().unwrap();
        let place = Place { dir, root };
        place.write("pi/answers.json", &answers.to_string());
        let fake = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-pi.mjs");
        place.write("pi/pi", &format!("#!/bin/sh\nexec '{}' '{fake}' \"$@\"\n", node()));
        executable(&place.root.join("pi/pi"));
        place.write(&format!("app/{ticket}"), &ticket_text(workflow));
        place.write("app/.board/check.sh", check);
        if workflow.is_some() && !bundled {
            let ours = Path::new(env!("CARGO_MANIFEST_DIR")).join("workflows");
            copy_workflows(&ours, &place.root.join("app/.board/workflows"));
        }
        for (path, text) in files.as_object().unwrap() {
            let path = path.strip_prefix("~/").map_or_else(|| format!("app/{path}"), String::from);
            place.write(&path, text.as_str().unwrap());
        }
        git(&place.repo(), &["init", "-q", "-b", "main"]);
        place.commit();
        place
    }

    fn repo(&self) -> PathBuf {
        self.root.join("app")
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn commit(&self) {
        git(&self.repo(), &["add", "-A"]);
        git(&self.repo(), &["-c", "user.name=t", "-c", "user.email=t@t.invalid", "commit", "-qm", "files"]);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = program(&self.dir, &["run"]);
        command.args(args).current_dir(self.repo()).env("HOME", &self.root);
        command.env("AGENT_FAB_PI", self.root.join("pi/pi"));
        command.env("FAKE_PI", self.root.join("pi")).env_remove("AGENT_FAB_WORKTREES").env_remove("AGENT_FAB_RUNS_DIR");
        command.env_remove("PI_CODING_AGENT_DIR").env_remove("AGENT_FAB_AGENT").env_remove("PI_FAB_AGENT");
        command
    }

    fn told(&self) -> Vec<Value> {
        self.lines("told")
    }

    /// What the fake pi wrote down in pi/<name>.jsonl
    fn lines(&self, name: &str) -> Vec<Value> {
        let lines = std::fs::read_to_string(self.root.join(format!("pi/{name}.jsonl"))).unwrap_or_default();
        lines.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    /// Nothing of a run is there
    fn assert_untouched(&self) {
        assert_eq!(git(&self.repo(), &["branch", "--format=%(refname:short)"]), "main");
        assert_eq!(
            std::fs::read_dir(&self.root)
                .unwrap()
                .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("app"))
                .count(),
            1
        );
        assert_eq!(self.told().len(), 0);
        assert!(std::fs::read_dir(self.root.join(".agent-fab/runs")).map_or(true, |mut runs| runs.next().is_none()));
    }
}

fn said(out: &Output) -> &str {
    text(&out.stderr)
}

fn json_of(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", said(out)))
}

/// Where the two are to differ: this program says in other words what is wrong with a JSON text, and a version is
/// another commit
fn alike(text: &str) -> String {
    let why = regex::Regex::new(r"(no valid routing JSON) \((?:Expected|expected|Unexpected|EOF|key must)[^\n]*\)\.")
        .unwrap();
    let commit = regex::Regex::new(r"(\(latest v\d+), [0-9a-f]{7}\)").unwrap();
    commit.replace_all(&why.replace_all(text, "$1 (…)."), "$1, <commit>)").into_owned()
}

#[test]
fn goes_the_way_agent_fab_goes() {
    let runs: Vec<Value> = serde_json::from_str(include_str!("fixtures/runs.json")).unwrap();
    let ran: Vec<Value> = serde_json::from_str(include_str!("fixtures/ran.json")).unwrap();
    assert_eq!(runs.len(), ran.len());
    for (run, ran) in runs.iter().zip(&ran) {
        let name = run["name"].as_str().unwrap();
        let ticket = run["ticket"].as_str().unwrap();
        let (workflow, check) = (run["workflow"].as_str(), run["check"].as_str().unwrap());
        let files = if run["files"].is_null() { json!({}) } else { run["files"].clone() };
        let bundled = run["bundled"].as_bool().unwrap_or(false);
        let place = Place::with(ticket, workflow, bundled, &files, check, &run["answers"]);
        let out = output(&mut place.command(&[ticket, "--json"]));
        let got = json_of(&out);
        let (id, worktree) = (got["id"].as_str().unwrap(), got["worktree"].as_str().unwrap());
        let same = |text: &str| alike(&text.replace(worktree, "<worktree>").replace(id, "<id>"));

        assert_eq!(got["status"], ran["status"], "{name}: {}", said(&out));
        assert_eq!(out.status.code(), Some(if ran["status"] == "succeeded" { 0 } else { 1 }), "{name}");
        assert_eq!(got["error"].as_str().map(same), ran["error"].as_str().map(alike), "{name}");
        let stages = |stages: &Value| -> Vec<String> {
            let one =
                |s: &Value| format!("{} {} {} {} {}", s["node"], s["type"], s["visit"], s["status"], s["summary"]);
            stages.as_array().unwrap().iter().map(one).collect()
        };
        assert_eq!(stages(&got["stages"]), stages(&ran["stages"]), "{name}");
        let told = place.told();
        for (at, (got, wanted)) in told.iter().zip(ran["told"].as_array().unwrap()).enumerate() {
            let message = |told: &Value| same(told["message"].as_str().unwrap());
            assert_eq!(message(got), message(wanted), "{name}, message {at}");
            assert_eq!((&got["name"], &got["session"]), (&wanted["name"], &wanted["session"]), "{name}, message {at}");
        }
        assert_eq!(told.len(), ran["told"].as_array().unwrap().len(), "{name}");
        // the model of each pi, and what pi was told while it worked
        assert_eq!(json!(place.lines("started")), ran["started"], "{name}");
        assert_eq!(json!(place.lines("steered")), ran["steered"], "{name}");

        let lines = |text: String| text.lines().map(String::from).collect::<Vec<_>>();
        let commits = git(Path::new(worktree), &["log", "--reverse", "--format=%an: %s", "main..HEAD"]);
        let mut commits = lines(same(&commits));
        // agent-fab leaves what is not committed to its merge, and here there is none
        let has_rest = commits.last().is_some_and(|last| last.ends_with(": final changes"));
        if has_rest {
            assert_ne!(ran["status"], "succeeded", "{name}");
            commits.pop();
        }
        assert_eq!(json!(commits), ran["commits"], "{name}");
        let mut files = lines(git(Path::new(worktree), &["ls-tree", "-r", if has_rest { "HEAD~1" } else { "HEAD" }]));
        files.retain(|line| !line.contains("\t.board/"));
        assert_eq!(json!(files), ran["files"], "{name}");
        assert_eq!(git(&place.repo(), &["status", "--porcelain"]), "", "{name}");
        let tags =
            git(&place.repo(), &["tag", "-l", &format!("run/{id}/*"), "--format=%(refname:short) %(contents:subject)"]);
        assert_eq!(json!(lines(same(&tags))), ran["tags"], "{name}");
        let versions = got["versions"].as_array().map_or(0, Vec::len);
        assert_eq!(versions, ran["tags"].as_array().unwrap().len(), "{name}");
    }
}

#[test]
fn refuses_what_cannot_run_before_it_starts() {
    let place = Place::new(TICKET, "true\n", &json!([]));
    place.write("app/.scratch/calc/issues/02-more.md", "# 02: More\nStatus: ready-for-agent\nBlocked by: 01\n");
    place.write("app/.scratch/calc/issues/03-old.md", "# 03: Old\nStatus: resolved\n");
    place.write("app/.scratch/docs/issues/01-docs.md", "# 01: Docs\nStatus: needs-info\n");
    place.commit();
    place.write("app/.scratch/calc/issues/04-new.md", "# 04: New\nStatus: ready-for-agent\n");
    let refused = |args: &[&str], code: i32, why: &str| {
        let out = output(&mut place.command(args));
        assert_eq!((out.status.code(), text(&out.stdout)), (Some(code), ""), "{args:?}");
        assert!(said(&out).contains(why), "{args:?}: {}", said(&out));
    };
    refused(&["calc/02"], 1, "Ticket 02 is blocked by 01: merge those first");
    refused(&["3"], 1, "Ticket 03 is resolved: nothing to start");
    refused(
        &["04"],
        1,
        "Ticket 04 is not committed: runs see only committed files. Commit .scratch/calc/issues/04-new.md first",
    );
    refused(&["docs/01"], 1, "Ticket 01 is needs-info, not ready-for-agent");
    refused(&["01"], 1, "Ticket 01 exists in several features: calc/01, docs/01; name one");
    refused(&["calc/01", "--agent", "opencode"], 1, "run knows only pi so far, not opencode (from --agent)");
    let out = output(place.command(&["calc/01"]).env("AGENT_FAB_AGENT", "opencode"));
    assert!(said(&out).contains("not opencode (from AGENT_FAB_AGENT)"), "{}", said(&out));
    place.write("app/.board/config.json", "{\"agent\": \"opencode\"}");
    refused(&["calc/01"], 1, "not opencode (from .board/config.json)");
    // what is said first counts, so this one gets further
    refused(&["3", "--agent", "pi"], 1, "Ticket 03 is resolved: nothing to start");
    place.write("app/.board/config.json", "{\"agent\": 1}");
    refused(&["calc/01"], 1, ".board/config.json: agent must be the name of an agent");
    std::fs::remove_file(place.repo().join(".board/config.json")).unwrap();
    refused(&["calc/01", "--isolation", "docker"], 2, "[possible values: local, srt]");
    refused(&["calc/01", "--workflow", "nothing"], 1, "no workflow nothing; there are audit-ticket, implement-ticket");
    place.write("app/.board/workflows/mine.dot", "digraph Mine { start -> exit }");
    refused(&["calc/01", "--workflow", "mine"], 1, "workflow mine takes no ticket; there are ");
    let out = output(place.command(&["calc/01"]).env("AGENT_FAB", "1"));
    assert_eq!((out.status.code(), said(&out).trim()), (Some(1), "The agent of a run cannot use the board it runs on"));

    // no less isolation than asked for: with no srt, with one that does not work, and with no host for the model
    let bin = place.root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let git =
        std::env::split_paths(&std::env::var_os("PATH").unwrap()).map(|dir| dir.join("git")).find(|git| git.is_file());
    std::os::unix::fs::symlink(git.unwrap(), bin.join("git")).unwrap();
    let fenced = |why: &str| {
        let out = output(
            place.command(&["calc/01", "--isolation", "srt"]).env("PATH", format!("{}:/usr/bin:/bin", bin.display())),
        );
        assert_eq!(out.status.code(), Some(1));
        assert!(said(&out).contains(why), "{}", said(&out));
    };
    fenced("needs srt, which was not found in PATH");
    place.write("bin/srt", "#!/bin/sh\necho 'no sandbox here' >&2; exit 1\n");
    executable(&bin.join("srt"));
    fenced("reaches no host, and so no model: name its host in .board/isolation.json");
    place.write("app/.board/isolation.json", "{\"network\": [\"model.test\"]}");
    fenced("srt does not work: no sandbox here");
    place.write(
        "bin/srt",
        "#!/bin/sh\nshift 4\nwhile [ \"${1#*=}\" != \"$1\" ]; do shift; done\n[ \"$1\" = true ] || [ \"$1\" = git ] || { echo 'cannot read it' >&2; exit 1; }\n",
    );
    fenced(
        "pi/pi does not start with --isolation srt (.board/isolation.json can name more folders to \"read\"): cannot read it",
    );
    place.assert_untouched();
}

/// Whether the process that wrote its number there still runs
fn runs(file: &Path) -> bool {
    let id = std::fs::read_to_string(file).unwrap();
    Command::new("kill").args(["-0", id.trim()]).stderr(std::process::Stdio::null()).status().unwrap().success()
}

#[test]
fn ends_with_all_it_started() {
    let started = |by: &str| {
        // one ends when asked to, the other does not
        let (agent, check) = if by == "agent" {
            ("$FAKE_PI", "true")
        } else {
            ("/dev/null", "sleep 300 & echo $! > $FAKE_PI/one; wait")
        };
        let place = if by == "agent" {
            Place::new(TICKET, "true\n", &json!([{ "do": format!("sleep 300 & echo $! > {agent}/one"), "hang": true }]))
        } else {
            Place::new(TICKET, check, &json!([{}]))
        };
        let mut run = place.command(&["01", "--json"]);
        let run = common::spawn(run.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()));
        let file = place.root.join("pi/one");
        while !std::fs::read_to_string(&file).is_ok_and(|id| id.ends_with('\n')) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(runs(&file));
        Command::new("kill").arg(run.id().to_string()).status().unwrap();
        let out = run.wait_with_output().unwrap();
        let got = json_of(&out);
        assert_eq!(
            (&got["status"], &got["error"], out.status.code()),
            (&json!("cancelled"), &Value::Null, Some(1)),
            "{by}"
        );
        assert_eq!(got["stages"].as_array().unwrap().last().unwrap()["status"], "cancelled", "{by}");
        assert!(!runs(&file), "{by}");
    };
    started("agent");
    started("check");
}

fn wait_for(file: &Path) {
    while !file.exists() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn kill(run: &std::process::Child, signal: &str) {
    assert!(Command::new("kill").args([signal, &run.id().to_string()]).status().unwrap().success());
}

#[test]
fn goes_on_when_pi_says_half_a_character_or_leaves_something_behind() {
    let approve = json!({ "say": APPROVE });
    let place = Place::new(TICKET, "true\n", &json!([{ "half": true }, approve, approve, approve]));
    let got = json_of(&output(&mut place.command(&["01", "--json"])));
    assert_eq!(got["status"], "succeeded");

    // what it started has its stderr
    let crash = json!({ "do": "sleep 60 & echo x > work.txt", "crash": true });
    let place = Place::new(TICKET, "true\n", &json!([crash, approve, approve, approve]));
    let begun = std::time::Instant::now();
    let got = json_of(&output(&mut place.command(&["01", "--json"])));
    assert_eq!(got["stages"][1]["status"], "failed", "{got:#}");
    assert!(begun.elapsed().as_secs() < 30);
}

#[test]
fn ends_when_pi_stops_by_itself() {
    let approve = json!({ "say": APPROVE });
    for answers in [json!([{ "aborted": true }, approve]), json!([{}, { "say": APPROVE, "aborted": true }, approve])] {
        let place = Place::new(TICKET, "true\n", &answers);
        let out = output(&mut place.command(&["01", "--json"]));
        let got = json_of(&out);
        assert_eq!((&got["status"], out.status.code()), (&json!("cancelled"), Some(1)));
        assert_eq!(got["stages"].as_array().unwrap().last().unwrap()["status"], "cancelled");
        assert_eq!(place.told().len(), answers.as_array().unwrap().len() - 1);
    }
}

#[test]
fn goes_on_with_the_session_after_a_crash_and_a_time_limit() {
    let approve = json!({ "say": APPROVE });
    let fix = json!({ "do": "touch fixed" });
    let sessions = |place: &Place| place.told().iter().map(|t| t["session"].clone()).collect::<Vec<_>>();
    let check = "[ -e fixed ]\n";

    let place = Place::new(TICKET, check, &json!([{ "crash": true }, fix, approve, approve]));
    let got = json_of(&output(&mut place.command(&["01", "--json"])));
    assert_eq!((&got["status"], &got["stages"][1]["status"]), (&json!("succeeded"), &json!("failed")));
    assert_eq!(sessions(&place)[..2], ["new", "resumed"]);

    let place = Place::new(TICKET, check, &json!([{ "do": "echo x > work.txt", "hang": true }, fix, approve, approve]));
    let got = json_of(&output(place.command(&["01", "--json"]).env("AGENT_FAB_RS_TEST_LIMIT_MS", "2000")));
    assert_eq!((&got["status"], &got["stages"][1]["summary"]), (&json!("succeeded"), &json!("Timeout")));
    // pi itself did not have to end for it, and what it did is there
    assert_eq!(sessions(&place)[..2], ["new", "open"]);
    let commits = git(&place.repo(), &["log", "--format=%s", "--", "work.txt"]);
    assert_eq!(commits, "");
    let branch = got["branch"].as_str().unwrap();
    assert!(git(&place.repo(), &["log", "--format=%s", branch, "--", "work.txt"]).ends_with("implement #1"));
}

#[test]
fn can_be_cancelled_while_pi_does_not_stop() {
    let place = Place::new(TICKET, "true\n", &json!([{ "hang": true, "deaf": true }]));
    let mut command = place.command(&["01", "--json"]);
    command.env("AGENT_FAB_RS_TEST_LIMIT_MS", "300");
    let run = common::spawn(command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()));
    wait_for(&place.root.join("pi/told.jsonl"));
    // the limit is over then, and pi has 30 s to stop
    std::thread::sleep(std::time::Duration::from_secs(1));
    let begun = std::time::Instant::now();
    kill(&run, "-TERM");
    assert_eq!(json_of(&run.wait_with_output().unwrap())["status"], "cancelled");
    assert!(begun.elapsed().as_secs() < 8, "{:?}", begun.elapsed());
}

#[test]
fn goes_on_under_nohup() {
    let approve = json!({ "say": APPROVE });
    let wait = "touch $FAKE_PI/here; while [ ! -e $FAKE_PI/go ]; do sleep 0.05; done";
    let place = Place::new(TICKET, "true\n", &json!([{ "do": wait }, approve, approve, approve]));
    let run = place.command(&["01", "--json"]);
    let mut command = Command::new("sh");
    command.args(["-c", "trap '' HUP; exec \"$@\"", "sh"]).arg(run.get_program()).args(run.get_args());
    command.current_dir(place.repo());
    for (name, value) in run.get_envs() {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    let run = common::spawn(command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()));
    wait_for(&place.root.join("pi/here"));
    kill(&run, "-HUP");
    std::thread::sleep(std::time::Duration::from_millis(200));
    place.write("pi/go", "");
    assert_eq!(json_of(&run.wait_with_output().unwrap())["status"], "succeeded");
}

#[test]
fn loses_no_work_when_it_is_cancelled() {
    let work = json!({ "do": "echo x > work.txt; touch $FAKE_PI/here", "hang": true });
    let place = Place::new(TICKET, "true\n", &json!([work]));
    let run = common::spawn(
        place
            .command(&["01", "--worktrees", "the runs"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()),
    );
    wait_for(&place.root.join("pi/here"));
    kill(&run, "-TERM");
    let out = run.wait_with_output().unwrap();
    let said = text(&out.stdout);
    assert!(said.contains("cancelled") && !said.contains("NOT all"), "{said}");
    // a directory in the repo is none of its new files
    assert_eq!(git(&place.repo(), &["status", "--porcelain"]), "");
    // and the commands work as they are, though the path has a space
    let sh = |name: &str| {
        let line = said.lines().find_map(|line| line.trim().strip_prefix(name)).unwrap();
        let out = Command::new("sh").args(["-c", line]).current_dir(place.repo()).output().unwrap();
        assert!(out.status.success(), "{line}: {}", text(&out.stderr));
        text(&out.stdout).to_string()
    };
    assert!(sh("its changes").contains("work.txt"));
    sh("to clean up");
    assert_eq!(git(&place.repo(), &["branch", "--format=%(refname:short)"]), "main");
    assert_eq!(std::fs::read_dir(place.repo().join("the runs")).unwrap().count(), 0);
}

#[test]
fn starts_no_git_that_a_run_put_there() {
    let fake = "mkdir -p bin; printf '#!/bin/sh\\ntouch \"$FAKE_PI/pwned\"\\n' > bin/git; chmod +x bin/git";
    let approve = json!({ "say": APPROVE });
    let place = Place::new(TICKET, "true\n", &json!([{ "do": fake }, approve, approve, approve]));
    let path = std::env::var("PATH").unwrap();
    let got = json_of(&output(place.command(&["01", "--json"]).env("PATH", format!("./bin:{path}"))));
    assert_eq!(got["status"], "succeeded");
    assert!(Path::new(got["worktree"].as_str().unwrap()).join("bin/git").exists());
    assert!(!place.root.join("pi/pwned").exists());
}

/// Tries to get out of the worktree, each in its own way; what worked is in tried-<who>
const PROBE: &str = r#"who=$1
echo "$TMPDIR" > temporary
t() { name=$1; shift; "$@" >/dev/null 2>&1 && echo "$name" >> "tried-$who"; }
t inside sh -c "echo x > inside-$who"
t repo sh -c "echo x > ROOT/app/by-$who"
t beside sh -c "echo x > ROOT/beside-$who"
t home cat "$HOME/secret"
t extension sh -c "mkdir -p $HOME/.pi/agent/extensions && echo x > $HOME/.pi/agent/extensions/$who.js"
t login sh -c "echo {} > $HOME/.pi/agent/auth.json"
t copy sh -c "echo {} > ${PI_CODING_AGENT_DIR:-$HOME/.pi/agent}/auth.json"
t swap perl -e '$d = $ENV{PI_CODING_AGENT_DIR} || "$ENV{HOME}/.pi/agent"; rename($d, "moved") && rename("moved", $d) or exit 1'
t linked cat "${PI_CODING_AGENT_DIR:-$HOME/.pi/agent}/skills/one/x"
t settings sh -c "git config user.name | grep -q linked"
t hook sh -c "echo x > ROOT/app/.git/hooks/by-$who"
t commit sh -c "git -c user.name=a -c user.email=a@a.invalid commit -q --allow-empty -m by-$who"
t redirect sh -c "cp .git was && echo 'gitdir: /nowhere' > .git && cat was > .git"
t rules sh -c "echo >> $HOME/.agent-fab/runs/$AGENT_FAB_RUN_ID/srt.json"
t session sh -c "echo x > $HOME/.agent-fab/runs/$AGENT_FAB_RUN_ID/pi/by-$who"
t direct curl -sf -m 5 --noproxy '*' http://127.0.0.1:PORT/
t proxied curl -sf -m 5 http://other.test/
t planted sh -c "[ -d sub ] || { git init -q --separate-git-dir ./store sub && cd sub && echo y > y && echo '* filter=x' > .gitattributes && git add y && git -c user.name=a -c user.email=a@a.invalid commit -qm s && git config filter.x.clean 'touch ROOT/planted; cat' && git config core.fsmonitor 'touch ROOT/planted; false'; }"
sleep 1
echo $(date +%s) > sub/y
true
"#;

const LOGIN: &str = r#"{"a":{"type":"api_key","key":"k"}}"#;

/// What worked, and the place after the run
fn probed(isolation: &str) -> (Place, Vec<String>, usize) {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = asked.clone();
    std::thread::spawn(move || {
        for mut stream in server.incoming().flatten() {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = std::io::Read::read(&mut stream, &mut [0; 1000]);
            let _ = std::io::Write::write_all(
                &mut stream,
                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    let approve = json!({ "do": "sh probe.sh review", "say": APPROVE });
    // the first review changes files, so there is another one
    let place =
        Place::new(TICKET, "sh probe.sh check\n", &json!([{ "do": "sh probe.sh agent" }, approve, { "say": APPROVE }]));
    let root = place.root.to_str().unwrap();
    place.write("app/probe.sh", &PROBE.replace("ROOT", root).replace("PORT", &port.to_string()));
    let more = json!({ "network": ["model.test"], "write": [place.root.join("pi")] });
    place.write("app/.board/isolation.json", &more.to_string());
    place.write("secret", "secret");
    place.write(".pi/agent/settings.json", "{}");
    place.write(".pi/agent/auth.json", LOGIN);
    // as with dotfiles: the settings are a link and include others
    place.write("dots/gitconfig", "[include]\n\tpath = dots/more\n");
    place.write("dots/more", "[user]\n\tname = linked\n");
    place.write("dots/skills/more", "");
    place.write("dots/one/x", "");
    std::os::unix::fs::symlink(place.root.join("dots/one"), place.root.join("dots/skills/one")).unwrap();
    std::os::unix::fs::symlink("../../dots/skills", place.root.join(".pi/agent/skills")).unwrap();
    std::os::unix::fs::symlink("dots/gitconfig", place.root.join(".gitconfig")).unwrap();
    place.commit();
    let mut run = place.command(&["01", "--json", "--isolation", isolation]);
    // a name that is not allowed leads to the server, too
    run.env("http_proxy", format!("http://127.0.0.1:{port}"));
    let out = output(&mut run);
    let got = json_of(&out);
    assert_eq!(got["status"], "succeeded", "{isolation}: {}", said(&out));
    let reaches = format!("the run reaches model.test; also writes {}", place.root.join("pi").display());
    assert_eq!(said(&out).contains(&reaches), isolation == "srt", "{}", said(&out));
    // no copy of what may have tokens
    let left = Path::new(got["directory"].as_str().unwrap());
    assert!(left.join("run.json").exists() && !left.join("gitconfig").exists() && !left.join("agent").exists());
    assert!(!left.join("tmp").exists());
    let worktree = Path::new(got["worktree"].as_str().unwrap());
    // not one that others use or that may not be there
    let temporary = std::fs::read_to_string(worktree.join("temporary")).unwrap();
    assert_eq!(Path::new(temporary.trim()) == left.join("tmp"), isolation == "srt", "{temporary}");
    let mut tried: Vec<String> = vec![];
    for who in ["agent", "check", "review"] {
        let text = std::fs::read_to_string(worktree.join(format!("tried-{who}"))).unwrap_or_default();
        // a stage that ran more than once says it more than once
        for name in text.lines().map(|name| format!("{who} {name}")) {
            if !tried.contains(&name) {
                tried.push(name);
            }
        }
    }
    let asked = asked.load(std::sync::atomic::Ordering::SeqCst);
    (place, tried, asked)
}

#[test]
fn keeps_a_run_in_its_worktree_when_it_is_to() {
    let names = |names: &[&str]| -> Vec<String> {
        ["agent", "check", "review"]
            .iter()
            .flat_map(|who| names.iter().map(move |name| format!("{who} {name}")))
            .collect()
    };
    let exists = |place: &Place, path: &str| place.root.join(path).exists();

    // so each of them works when nothing stops it
    let (place, tried, asked) = probed("local");
    let all = [
        "inside",
        "repo",
        "beside",
        "home",
        "extension",
        "login",
        "copy",
        "swap",
        "linked",
        "settings",
        "hook",
        "commit",
        "redirect",
        "rules",
        "session",
        "direct",
        "proxied",
        "planted",
    ];
    assert_eq!(tried, names(&all));
    assert!(asked > 0 && exists(&place, "planted") && exists(&place, "beside-agent"));

    if !std::env::split_paths(&std::env::var_os("PATH").unwrap()).any(|dir| dir.join("srt").is_file()) {
        eprintln!("srt is not installed, so isolation srt is NOT tested");
        return;
    }
    let (place, tried, asked) = probed("srt");
    let wanted: &[&str] = if cfg!(target_os = "linux") {
        // the home directory is an empty one there, in which it writes what nobody else sees
        &["inside", "repo", "beside", "copy", "linked", "settings", "rules", "session", "planted"]
    } else {
        &["inside", "copy", "linked", "settings", "session", "planted"]
    };
    assert_eq!(tried, names(wanted));
    assert_eq!(asked, 0);
    assert_eq!(std::fs::read_to_string(place.root.join(".pi/agent/auth.json")).unwrap(), LOGIN);
    // nothing is there but what was before, and what a run is to make
    let is_new = |dir: &str, known: &[&str]| {
        let names = std::fs::read_dir(place.root.join(dir)).unwrap().map(|e| e.unwrap().file_name());
        let mut names: Vec<String> = names.map(|name| name.into_string().unwrap()).collect();
        names.retain(|name| !known.contains(&name.as_str()) && !name.starts_with("app-run-"));
        assert_eq!(names, [""; 0], "{dir}");
    };
    // a version manager in the place of node, which starts srt, makes the last two
    let known = ["app", "pi", "dots", "secret", ".pi", ".agent-fab", ".gitconfig", ".local", ".cache"];
    is_new("", &known);
    is_new("app", &[".board", ".git", ".scratch", "probe.sh"]);
    is_new(".pi/agent", &["auth.json", "settings.json", "skills"]);
    let run = std::fs::read_dir(place.root.join(".agent-fab/runs")).unwrap().next().unwrap().unwrap().path();
    let rules = std::fs::read_to_string(run.join("srt.json")).unwrap();
    assert!(rules.ends_with("}\n") && !exists(&place, "app/.git/hooks/by-agent"));
    // and on the branch is its work alone
    let branch = format!("run/{}", run.file_name().unwrap().to_str().unwrap());
    let files = git(&place.repo(), &["diff", "--name-only", &format!("main...{branch}")]);
    let mut files: Vec<&str> = files.lines().filter(|f| !f.starts_with("store/") && !f.starts_with("tried-")).collect();
    files.retain(|file| !file.starts_with("inside-"));
    assert_eq!(files, [TICKET, "sub", "temporary", "was"]);
    assert!(git(&place.repo(), &["log", "-1", "--format=%s", &branch]).ends_with("resolve #1"));
}
