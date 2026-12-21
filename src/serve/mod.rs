//! The daemon of a repo (serve) and its end (stop), as src/daemon.ts, src/control/server.ts and serve and
//! stop in bin/agent-fab.ts of agent-fab have them. It holds the repo's lock, serves the runs saved there on
//! the repo's socket to who asks, as agent-fab's daemon does, starts the run of a ticket (start_ticket) and
//! stops when told, on a signal or when idle, writing the runs back. What else changes something it does not
//! do yet: it says so to who asks for it.

mod calls;
mod live;
pub mod lock;
mod runs;
mod start;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{SignalKind, signal};

use crate::boards::{fab_env, socket_dir, socket_path};
use crate::client::{Client, Error};
use crate::node::{self, js_string, number_text};
use crate::run::Run;
use crate::workflow::{trim, validate::AGENTS};
use crate::{Outcome, exit, init, note};
use lock::now_ms;
use runs::Runs;

/// Of the protocol that agent-fab's clients speak; it counts up with what they may rely on
const PROTOCOL_VERSION: u32 = 2;
const DEFAULT_IDLE_MS: f64 = 10.0 * 60_000.0;
const IDLE_CHECK_MS: f64 = 30_000.0;
/// How often the runs are pushed to who subscribed at most, and how long a changed run waits to be saved
const PUSH_INTERVAL_MS: u64 = 250;
/// How long the runs may take to end when the daemon stops
const END_WAIT: Duration = Duration::from_secs(30);
/// What agent-fab's daemon does, and this one does not do yet
const NOT_YET: [&str; 13] = [
    "backlog",
    "create_ticket",
    "auto_list",
    "auto_preview",
    "auto_start",
    "auto_stop",
    "auto_resume",
    "auto_merge",
    "auto_deliver",
    "auto_discard",
    "subscribe_board",
    "watch_log",
    "unwatch_log",
];

/// What the command says on stderr, and its exit code
fn noted(note: String, code: u8) -> Outcome {
    Outcome { out: String::new(), notes: vec![note], code }
}

/// serve or stop, with what is left of the arguments once agent-fab's options are taken out of them; the
/// agent of --agent and of AGENT_FAB_AGENT is known. pi: the command of --pi
pub fn command(
    rest: &[String],
    agent: Option<String>,
    from_env: Option<String>,
    worktrees: Option<String>,
    pi: Option<String>,
) -> Outcome {
    let rest: Vec<&str> = rest.iter().map(String::as_str).filter(|a| *a != "--no-daemon").collect();
    let (command, args) = rest.split_first().map_or(("serve", &[][..]), |(c, args)| (*c, args));
    if args.len() > 1 {
        return noted(format!("Too many arguments: {} (see agent-fab --help)", args.join(" ")), exit::USAGE);
    }
    let repo = match find_repo(args.first().copied()) {
        Ok(repo) => repo,
        Err(why) => return noted(why, exit::FAILED),
    };
    if command == "stop" {
        return stop(&repo);
    }
    // --agent, then AGENT_FAB_AGENT, then the repo's .board/config.json, then pi
    let config = match init::config_agent(Path::new(&repo)) {
        Ok(config) => config,
        Err(why) => return noted(why, exit::USAGE),
    };
    let chosen = [(agent, "--agent"), (from_env, "AGENT_FAB_AGENT"), (config, ".board/config.json")]
        .into_iter()
        .find_map(|(agent, from)| agent.map(|agent| (agent, from)));
    let known: Vec<&str> = AGENTS.iter().map(|a| a.id).collect();
    if let Some((agent, from)) = chosen.as_ref().filter(|(agent, _)| !known.contains(&agent.as_str())) {
        return noted(format!("Unknown agent \"{agent}\" from {from} (available: {})", known.join(", ")), exit::USAGE);
    }
    let agent = chosen.map_or_else(|| known[0].to_string(), |(agent, _)| agent);
    // --pi, then AGENT_FAB_PI, then pi
    let pi = pi.or_else(|| fab_env("PI").and_then(|pi| pi.into_string().ok())).filter(|pi| !pi.is_empty());
    serve(&repo, &agent, worktrees.as_deref(), &pi.unwrap_or("pi".into()))
}

/// The top of the git repo of the directory, as agent-fab finds it; why not, otherwise
fn find_repo(dir: Option<&str>) -> Result<String, String> {
    let version = Command::new("git").arg("--version").output();
    let version = version.ok().filter(|v| v.status.success()).ok_or("git was not found in PATH")?;
    let found = regex::Regex::new(r"git version (\d+)\.(\d+)").ok().and_then(|re| {
        let text = String::from_utf8_lossy(&version.stdout).into_owned();
        let numbers = re.captures(&text)?;
        Some((numbers[1].parse::<f64>().ok()?, numbers[2].parse::<f64>().ok()?))
    });
    if let Some((major, minor)) = found.filter(|(major, minor)| *major < 2.0 || (*major == 2.0 && *minor < 38.0)) {
        return Err(format!(
            "agent-fab needs git ≥ 2.38 (for git merge-tree --write-tree), found {}.{}. Please update git.",
            number_text(major),
            number_text(minor)
        ));
    }
    let cwd = std::env::current_dir().map_err(|why| why.to_string())?;
    let dir = node::resolve(&cwd, dir.unwrap_or(""));
    let top = Command::new("git").args(["rev-parse", "--show-toplevel"]).current_dir(&dir).output();
    match top {
        Ok(top) if top.status.success() => Ok(trim(&String::from_utf8_lossy(&top.stdout)).to_string()),
        _ => {
            Err(format!("Not a git repo: {}\nTip: agent-fab init sets one up, or try agent-fab --demo", dir.display()))
        }
    }
}

/// A line of the daemon's log, on stderr
fn log(message: &str) {
    note(&format!("{} {message}", chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ")));
}

/// The lines that keep the board's state out of git, in the repo's info/exclude, as agent-fab adds them
/// when it takes the lock: without changing .gitignore. Not critical, so nothing is said when it fails
fn exclude(repo: &str, worktrees: Option<&str>) {
    let asked = Command::new("git").args(["rev-parse", "--git-path", "info/exclude"]).current_dir(repo).output();
    let Some(path) = asked.ok().filter(|a| a.status.success()).map(|a| String::from_utf8_lossy(&a.stdout).into_owned())
    else {
        return;
    };
    if trim(&path).is_empty() {
        return;
    }
    let file = node::resolve(Path::new(repo), trim(&path));
    if file.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_err()) {
        return;
    }
    let current = if file.exists() {
        match std::fs::read(&file) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(_) => return,
        }
    } else {
        String::new()
    };
    let mut wanted: Vec<String> = [
        "/.board/runs/",
        "/.board/sessions/",
        "/.board/auto/",
        "/.board/lock",
        "/.board/lock.takeover",
        "/.board/daemon.log",
    ]
    .map(String::from)
    .into();
    // a directory of worktrees inside the repo must not show up as untracked there
    if let Some(dir) = worktrees.filter(|d| !d.is_empty()) {
        let escape = |name: &str| {
            name.chars().fold(String::new(), |mut escaped, c| {
                if "\\*?[]!#".contains(c) {
                    escaped.push('\\');
                }
                escaped.push(c);
                escaped
            })
        };
        let inside = node::relative(Path::new(repo), &node::resolve(Path::new(repo), dir));
        let name = Path::new(repo).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if inside.is_empty() {
            wanted.push(format!("/{}-run-*/", escape(&name)));
        } else if !inside.starts_with("..") && !inside.starts_with('/') {
            wanted.push(format!("/{}/", inside.split('/').map(escape).collect::<Vec<_>>().join("/")));
        }
    }
    let lines: Vec<&str> = current.split('\n').collect();
    let missing: Vec<String> = wanted.into_iter().filter(|line| !lines.contains(&line.as_str())).collect();
    if missing.is_empty() {
        return;
    }
    let before = if current.ends_with('\n') || current.is_empty() { "" } else { "\n" };
    let file = std::fs::OpenOptions::new().append(true).create(true).open(&file);
    if let Ok(mut file) = file {
        use std::io::Write;
        let _ = file.write_all(format!("{before}{}\n", missing.join("\n")).as_bytes());
    }
}

/// The daemon in the foreground, until stop, SIGTERM, ^C or idle; its log on stderr
fn serve(repo: &str, agent: &str, worktrees: Option<&str>, pi: &str) -> Outcome {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build();
    match runtime {
        Ok(runtime) => runtime.block_on(daemon(repo, agent, worktrees, pi)),
        Err(why) => noted(why.to_string(), exit::FAILED),
    }
}

/// How long the daemon waits without an active run: AGENT_FAB_IDLE_MINUTES, 0 never; 10 minutes otherwise
fn idle() -> f64 {
    let minutes = fab_env("IDLE_MINUTES").filter(|m| !m.is_empty());
    let minutes = minutes.and_then(|m| node::js_number(&m.to_string_lossy())).filter(|m| m.is_finite());
    minutes.map_or(DEFAULT_IDLE_MS, |m| m * 60_000.0)
}

/// Is somebody listening on the socket? Not for a file left from a crash
fn listened(path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

/// The repo's socket, as agent-fab's: in a directory that only its owner may enter, for its owner alone
fn listen(repo: &str, path: &Path) -> Result<UnixListener, String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = path.parent().unwrap_or(Path::new("/"));
    let mkdir = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
    mkdir.map_err(|why| node::file_error(&why, "mkdir", dir))?;
    // some systems (BSD, macOS) ignore a socket's own mode on connect: the directory is what protects it
    if socket_dir().is_ok_and(|default| default == dir) {
        let chmod = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        chmod.map_err(|why| node::file_error(&why, "chmod", dir))?;
    }
    if path.exists() {
        // the lock keeps a second daemon away: one that listens here got past it
        if listened(path) {
            return Err(format!("Another agent-fab already serves {repo} ({})", path.display()));
        }
        std::fs::remove_file(path).map_err(|why| node::file_error(&why, "unlink", path))?;
    }
    let listener = UnixListener::bind(path).map_err(|why| node::listen_error(&why, path))?;
    let chmod = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    chmod.map_err(|why| node::file_error(&why, "chmod", path))?;
    Ok(listener)
}

/// A line to a client; with true, the daemon stops once it is written
type Line = (String, bool);

/// What the daemon serves, to each connection
struct Board {
    info: Value,
    /// Of the nodes without one; runs go to pi alone so far
    agent: String,
    /// The pi command
    pi: String,
    repo: String,
    board_dir: PathBuf,
    /// Where the worktrees of runs go, if not next to the repo
    worktrees: Option<String>,
    runs: Mutex<Runs>,
    /// The runs that run now
    active: Mutex<HashMap<String, Arc<Run>>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Tickets whose run is being started
    starting: Mutex<HashSet<String>>,
    /// Who gets the runs when they change
    subscribers: Mutex<Vec<tokio::sync::mpsc::UnboundedSender<Line>>>,
    /// Runs that changed and are not saved yet
    dirty: Mutex<HashSet<String>>,
    pulse: tokio::sync::Notify,
    shutting_down: AtomicBool,
    stop: tokio::sync::mpsc::UnboundedSender<String>,
}

impl Board {
    /// A run changed: it is saved and pushed soon
    fn touched(&self, id: &str) {
        self.dirty.lock().unwrap().insert(id.into());
        self.pulse.notify_one();
    }

    /// Saves a run now
    fn save(&self, id: &str) {
        self.dirty.lock().unwrap().remove(id);
        self.runs.lock().unwrap().save_one(&self.board_dir, id);
    }

    /// With an active run, one being started, or a client that follows the board, as agent-fab counts it
    fn is_busy(&self) -> bool {
        !self.active.lock().unwrap().is_empty()
            || !self.starting.lock().unwrap().is_empty()
            || !self.subscribers.lock().unwrap().is_empty()
    }
}

/// Saves what changed, and pushes the runs to who subscribed: at most every PUSH_INTERVAL_MS, and only when
/// they changed, as agent-fab does
async fn pulse(board: Arc<Board>) {
    let mut last = String::new();
    loop {
        board.pulse.notified().await;
        tokio::time::sleep(Duration::from_millis(PUSH_INTERVAL_MS)).await;
        if board.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        let dirty: Vec<String> = board.dirty.lock().unwrap().drain().collect();
        for id in dirty {
            board.runs.lock().unwrap().save_one(&board.board_dir, &id);
        }
        let event = node::stringify(&json!({ "event": "runs", "runs": board.runs.lock().unwrap().list() }));
        if event == last {
            continue;
        }
        last = event.clone();
        board.subscribers.lock().unwrap().retain(|s| s.send((event.clone(), false)).is_ok());
    }
}

async fn daemon(repo: &str, agent: &str, worktrees: Option<&str>, pi: &str) -> Outcome {
    let idle = idle();
    let board_dir = Path::new(repo).join(".board");
    // before the lock is taken: agent-fab, which hears them once it listens, ends on one that comes sooner
    let signals = [SignalKind::terminate(), SignalKind::interrupt(), SignalKind::hangup()].map(signal);
    let [Ok(mut term), Ok(mut int), Ok(mut hup)] = signals else {
        return noted("The daemon cannot hear signals".into(), exit::FAILED);
    };
    exclude(repo, worktrees);
    let lock = match lock::acquire(&board_dir) {
        Ok(lock) => lock,
        Err(why) => return noted(why, exit::FAILED),
    };
    let runs = Runs::load(&board_dir, now_ms());
    let listened = socket_dir().and_then(|dir| {
        let path = socket_path(repo, &dir);
        listen(repo, &path).map(|listener| (path, listener))
    });
    let (path, listener) = match listened {
        Ok(listened) => listened,
        Err(why) => {
            lock.release();
            return noted(why, exit::FAILED);
        }
    };
    let name = Path::new(repo).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let info = json!({
        "protocol": PROTOCOL_VERSION,
        "repo": repo,
        "repoName": name,
        "pid": std::process::id(),
        "startedAt": node::number_value(now_ms()),
        "demo": false,
        "version": env!("CARGO_PKG_VERSION"),
        "daemon": true,
        "agent": agent,
    });
    let (stop, mut stopped) = tokio::sync::mpsc::unbounded_channel();
    let board = Arc::new(Board {
        info,
        agent: agent.into(),
        pi: pi.into(),
        repo: repo.into(),
        board_dir: board_dir.clone(),
        worktrees: worktrees.map(String::from),
        runs: Mutex::new(runs),
        active: Mutex::default(),
        tasks: Mutex::default(),
        starting: Mutex::default(),
        subscribers: Mutex::default(),
        dirty: Mutex::default(),
        pulse: tokio::sync::Notify::new(),
        shutting_down: AtomicBool::new(false),
        stop,
    });
    tokio::spawn(pulse(board.clone()));
    log(&format!("serving {repo} on {} (PID {})", path.display(), std::process::id()));
    if let Some(holder) = &lock.took_over {
        note(&format!("Note: took over orphaned lock from PID {}.", number_text(holder.pid)));
    }
    let serving = tokio::spawn(accept(listener, board.clone()));
    // a closed terminal does not end the runs: that is what the daemon is for
    tokio::spawn(async move { while hup.recv().await.is_some() {} });
    let reason = tokio::select! {
        Some(reason) = stopped.recv() => reason,
        _ = term.recv() => "SIGTERM".into(),
        _ = int.recv() => "SIGINT".into(),
        () = idling(idle, board.clone()) => format!("idle for {} min", number_text((idle / 60_000.0 + 0.5).floor())),
    };
    log(&format!("stopping: {reason}"));
    // the active runs end, and count as interrupted: their state is kept as it was when the daemon stopped
    board.shutting_down.store(true, Ordering::SeqCst);
    // one wait for all: a run that is being started is there in a moment, and ends with the others
    let deadline = tokio::time::Instant::now() + END_WAIT;
    let started = tokio::time::timeout_at(deadline, async {
        while !board.starting.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    let _ = started.await;
    let active: Vec<(String, Arc<Run>)> = board.active.lock().unwrap().drain().collect();
    for (_, run) in &active {
        run.stop.notify_one();
    }
    let tasks: Vec<_> = board.tasks.lock().unwrap().drain(..).collect();
    let _ = tokio::time::timeout_at(deadline, async {
        for task in tasks {
            let _ = task.await;
        }
    })
    .await;
    let ids: Vec<String> = active.into_iter().map(|(id, _)| id).collect();
    let mut runs = board.runs.lock().unwrap();
    runs.interrupt(&ids, now_ms());
    runs.save(&board_dir);
    drop(runs);
    lock.release();
    serving.abort();
    let _ = std::fs::remove_file(&path);
    log("stopped");
    Outcome::found(String::new())
}

/// Ends once the daemon has been idle so long: without an active run and without a client that follows the
/// board
async fn idling(idle: f64, board: Arc<Board>) {
    if idle <= 0.0 || idle.is_nan() {
        return std::future::pending().await;
    }
    let mut since = Instant::now();
    let check = Duration::from_secs_f64(idle.clamp(1.0, IDLE_CHECK_MS) / 1000.0);
    loop {
        tokio::time::sleep(check).await;
        if board.is_busy() {
            since = Instant::now();
        } else if since.elapsed().as_secs_f64() * 1000.0 >= idle {
            return;
        }
    }
}

async fn accept(listener: UnixListener, board: Arc<Board>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(connection(stream, board.clone()));
            }
            // out of files, for a moment
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

/// One JSON object a line, both ways; a line that is not JSON gets an error with id 0. What goes out goes
/// through a channel, as answers that take a while and events come between
async fn connection(stream: UnixStream, board: Arc<Board>) {
    let (read, mut write) = stream.into_split();
    let (out, mut lines) = tokio::sync::mpsc::unbounded_channel::<Line>();
    let stopper = board.clone();
    let writer = tokio::spawn(async move {
        while let Some((line, stop)) = lines.recv().await {
            let written = write.write_all(format!("{line}\n").as_bytes()).await;
            // only once the answer is out, as the daemon closes every connection when it stops
            if stop {
                let _ = stopper.stop.send("agent-fab stop".into());
            }
            if written.is_err() {
                return;
            }
        }
    });
    let mut read = BufReader::new(read);
    let mut line = vec![];
    loop {
        line.clear();
        if !matches!(read.read_until(b'\n', &mut line).await, Ok(n) if n > 0) || line.pop() != Some(b'\n') {
            break;
        }
        let text = String::from_utf8_lossy(&line);
        let text = trim(&text);
        if text.is_empty() {
            continue;
        }
        let (answers, stop) = match node::json_parse(text) {
            Ok(message) => board.handle(&message, &out),
            Err(_) => (vec![json!({ "id": 0, "error": { "message": "Invalid JSON" } })], false),
        };
        let count = answers.len();
        for (at, answer) in answers.into_iter().enumerate() {
            let _ = out.send((node::stringify(&answer), stop && at + 1 == count));
        }
    }
    // agent-fab forgets a subscriber as its socket closes
    board.subscribers.lock().unwrap().retain(|s| !s.same_channel(&out));
    drop(out);
    let _ = writer.await;
}

impl Board {
    /// The answer to a request, the events that go with it, and whether the daemon is to stop. An answer
    /// that takes a while goes out later
    fn handle(self: &Arc<Self>, message: &Value, out: &tokio::sync::mpsc::UnboundedSender<Line>) -> (Vec<Value>, bool) {
        let fields = message.as_object();
        let id = match fields.and_then(|f| f.get("id")) {
            Some(id @ Value::Number(_)) => id.clone(),
            _ => json!(0),
        };
        let method = fields.and_then(|f| f.get("method"));
        let params = fields.and_then(|f| f.get("params")).and_then(Value::as_object);
        let error = |message: String| vec![json!({ "id": id, "error": { "message": message } })];
        let answers = match method.and_then(Value::as_str) {
            Some("hello") => vec![json!({ "id": id, "result": self.info })],
            Some("list") => vec![json!({ "id": id, "result": self.runs.lock().unwrap().list() })],
            Some("subscribe") => {
                self.subscribers.lock().unwrap().push(out.clone());
                let runs = self.runs.lock().unwrap().list();
                vec![json!({ "id": id, "result": true }), json!({ "event": "runs", "runs": runs })]
            }
            Some("start_ticket") => match params.and_then(|p| p.get("ticket")) {
                Some(Value::String(ticket)) => {
                    let (board, out, ticket) = (self.clone(), out.clone(), ticket.clone());
                    tokio::spawn(async move {
                        let answer = match start::start(board, ticket).await {
                            Ok(result) => json!({ "id": id, "result": result }),
                            Err(why) => json!({ "id": id, "error": { "message": why } }),
                        };
                        let _ = out.send((node::stringify(&answer), false));
                    });
                    vec![]
                }
                _ => error("start_ticket needs params.ticket".into()),
            },
            Some("call") => {
                let (board, out) = (self.clone(), out.clone());
                let name = params.and_then(|p| p.get("name")).cloned();
                let args = params.and_then(|p| p.get("args")).and_then(Value::as_array).cloned().unwrap_or_default();
                tokio::spawn(async move {
                    let answer = match calls::call(board, name.as_ref(), &args).await {
                        Ok(result) => json!({ "id": id, "result": result }),
                        Err(why) => json!({ "id": id, "error": { "message": why } }),
                    };
                    let _ = out.send((node::stringify(&answer), false));
                });
                vec![]
            }
            Some("run") => match params.and_then(|p| p.get("run")).and_then(Value::as_str) {
                None => error("run needs params.run".into()),
                Some(run) => match self.runs.lock().unwrap().details(run, now_ms()) {
                    Some(details) => vec![json!({ "id": id, "result": details })],
                    None => error(format!("Run {run} not found")),
                },
            },
            Some("answer") => match calls::answer(self, params) {
                Ok(result) => vec![json!({ "id": id, "result": result })],
                Err(why) => error(why),
            },
            Some("shutdown") => return (vec![json!({ "id": id, "result": true })], true),
            Some(method) if NOT_YET.contains(&method) => error(format!("{method} is not in agent-fab-rs yet")),
            _ => error(format!("Unknown method: {}", js_string(method))),
        };
        (answers, false)
    }
}

/// Stops the repo's daemon, agent-fab's as this one's: the runs it has are saved as interrupted
fn stop(repo: &str) -> Outcome {
    let path: Result<PathBuf, String> = socket_dir().map(|dir| socket_path(repo, &dir));
    let client = path.map(|path| Client::connect(&path));
    let mut client = match client {
        Ok(Ok(client)) => client,
        Ok(Err(Error::NotListening)) => return noted(format!("No agent-fab daemon runs for {repo}."), exit::FAILED),
        Ok(Err(why)) => return noted(why.to_string(), exit::FAILED),
        Err(why) => return noted(why, exit::FAILED),
    };
    let info = match client.request("hello") {
        Ok(info) => info,
        Err(why) => return noted(why.to_string(), exit::FAILED),
    };
    if !node::truthy(info.get("daemon")) {
        let pid = js_string(info.get("pid"));
        return noted(
            format!("{repo} is open in a agent-fab board without a daemon (pid {pid}); quit it there."),
            exit::FAILED,
        );
    }
    if let Err(why) = client.request("shutdown") {
        return noted(why.to_string(), exit::FAILED);
    }
    // it has stopped once it closes the connection
    while client.event().is_ok() {}
    noted(format!("Stopped the agent-fab daemon for {repo}."), exit::OK)
}
