// Writes what agent-fab's daemon does in the places of tests/fixtures/daemons.json, which agent-fab-rs serve
// and stop have to do, too: tests/fixtures/served.json, with what serve and stop said, the answers to the
// requests, and the board's files after it stopped. Each place has a home, a git config, a PATH and a
// directory of sockets of its own; a lock or a socket can be there before. Run it again when agent-fab
// changes:
//   node scripts/record-daemons.mjs <path of the agent-fab repo>
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { createConnection, createServer } from "node:net";
import { hostname, tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const fab = resolve(process.argv[2] ?? "../pi-fab");
const { requests: REQUESTS, setups } = JSON.parse(readFileSync(new URL("../tests/fixtures/daemons.json", import.meta.url), "utf8"));
const git = execFileSync("sh", ["-c", "command -v git"], { encoding: "utf8" }).trim();
const program = (argv) => [process.execPath, join(fab, "bin", "agent-fab.js"), ...argv];

/** The socket of a repo's board, as agent-fab names it */
function socketOf(repo, dir) {
  const name = basename(repo).replace(/[^A-Za-z0-9._-]/g, "_").slice(0, 24) || "repo";
  return join(dir, `${name}-${createHash("sha256").update(repo).digest("hex").slice(0, 10)}.sock`);
}

/** The place, as a setup has it; its root, environment, working directory and socket */
function place(setup) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "fab-d-")));
  mkdirSync(join(root, "home"));
  writeFileSync(join(root, "gitconfig"), "[user]\n\tname = Ann\n\temail = ann@example.com\n[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n");
  mkdirSync(join(root, "bin"));
  symlinkSync(realpathSync(git), join(root, "bin", "git"));
  const env = {
    HOME: join(root, "home"),
    GIT_CONFIG_GLOBAL: join(root, "gitconfig"),
    GIT_CONFIG_NOSYSTEM: "1",
    PATH: join(root, "bin"),
    TZ: "UTC",
    AGENT_FAB_SOCKET_DIR: join(root, "s"),
    ...setup.env,
  };
  const app = join(root, "app");
  mkdirSync(app);
  const run = (...args) => execFileSync(git, args, { cwd: app, env });
  run("init", "-q", "-b", "main");
  run("commit", "-q", "--allow-empty", "-m", "first");
  if (setup.exclude !== undefined) writeFileSync(join(app, ".git", "info", "exclude"), setup.exclude);
  for (const [path, text] of Object.entries(setup.files ?? {})) {
    mkdirSync(dirname(join(app, path)), { recursive: true });
    writeFileSync(join(app, path), text.replaceAll("@ROOT@", root));
  }
  const holder = (h) => (typeof h === "string" ? h : `${JSON.stringify({ ...h, host: h.host.replace("@HOST@", hostname()) })}\n`);
  const past = (seconds) => new Date(Date.now() - seconds * 1000);
  for (const [name, file] of [
    ["lock", "lock"],
    ["guard", "lock.takeover"],
  ]) {
    if (!setup[name]) continue;
    const path = join(app, ".board", file);
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, holder(setup[name] === true ? { pid: 99999999, host: "@HOST@", startedAt: 0 } : setup[name]));
    if (setup[`${name}Age`]) utimesSync(path, past(setup[`${name}Age`]), past(setup[`${name}Age`]));
  }
  const socket = socketOf(app, join(root, "s"));
  if (setup.socket) mkdirSync(join(root, "s"), { recursive: true, mode: 0o700 });
  if (setup.socket === "stale") writeFileSync(socket, "");
  return { root, env, cwd: join(root, setup.cwd ?? "app"), socket };
}

/** Sends the text on a connection of its own and waits for so many lines */
function ask(socket, text, lines) {
  return new Promise((done, fail) => {
    const got = [];
    let buf = "";
    const connection = createConnection(socket, () => connection.write(text));
    const timer = setTimeout(() => {
      connection.destroy();
      fail(new Error(`no answer to ${text}`));
    }, 5000);
    connection.setEncoding("utf8");
    connection.on("data", (chunk) => {
      buf += chunk;
      let i;
      while ((i = buf.indexOf("\n")) >= 0) {
        got.push(buf.slice(0, i));
        buf = buf.slice(i + 1);
      }
      if (got.length >= lines) {
        clearTimeout(timer);
        connection.destroy();
        done(got);
      }
    });
    connection.on("error", fail);
  });
}

const listening = (socket) =>
  new Promise((done) => {
    const probe = createConnection(socket);
    probe.once("connect", () => {
      probe.destroy();
      done(true);
    });
    probe.once("error", () => done(false));
  });

/** The board's files after: the runs as they were written, the lock, the exclude, the socket */
function after(root, socket) {
  const board = join(root, "app", ".board");
  const runs = {};
  const dir = join(board, "runs");
  for (const name of existsSync(dir) ? readdirSync(dir).sort() : []) runs[name] = readFileSync(join(dir, name), "utf8");
  return {
    runs,
    lock: existsSync(join(board, "lock")),
    guard: existsSync(join(board, "lock.takeover")),
    exclude: readFileSync(join(root, "app", ".git", "info", "exclude"), "utf8"),
    socket: existsSync(socket),
  };
}

const results = [];
for (const setup of setups) {
  const { root, env, cwd, socket } = place(setup);
  const live = setup.socket === "live" ? createServer(() => {}) : undefined;
  if (live) await new Promise((done) => live.listen(socket, done));
  const [command, ...args] = program(setup.argv ?? ["serve"]);
  const child = spawn(command, args, { cwd, env, stdio: ["ignore", "pipe", "pipe"] });
  let stdout = "";
  let stderr = "";
  child.stdout.on("data", (d) => (stdout += d));
  child.stderr.on("data", (d) => (stderr += d));
  const exited = new Promise((done) => child.on("exit", (code, signal) => done(code ?? signal)));
  let ended = false;
  exited.then(() => (ended = true));
  const answers = [];
  let stop;
  if (setup.end) {
    while (!ended && !(await listening(socket))) await delay(50);
    const wanted = setup.requests === true ? REQUESTS : (setup.requests ?? []).map((i) => REQUESTS[i]);
    for (const request of wanted) answers.push(await ask(socket, request.send, request.lines));
    if (setup.end === "stop") {
      const [c, ...a] = program(["stop"]);
      const ran = spawnSync(c, a, { cwd: join(root, "app"), env, encoding: "utf8" });
      stop = { stdout: ran.stdout, stderr: ran.stderr, code: ran.status };
    } else if (setup.end.startsWith("SIG")) {
      child.kill(setup.end);
    }
  }
  const code = await Promise.race([exited, delay(20_000).then(() => "hung")]);
  if (code === "hung") child.kill("SIGKILL");
  live?.close();
  results.push({ name: setup.name, code, stdout, stderr, answers, ...(stop ? { stop } : {}), after: after(root, socket), root, socket });
  for (let i = 0; ; i++) {
    try {
      rmSync(root, { recursive: true, force: true });
      break;
    } catch (err) {
      if (i > 5) throw err;
      await delay(200);
    }
  }
}

/** What differs from place to place and time to time, as tests/serve.rs takes it out, too */
function normal({ root, socket, ...result }) {
  const text = (t) => t.replaceAll(socket, "<socket>").replaceAll(root, "<root>").replaceAll(hostname(), "<host>");
  const log = (t) =>
    text(t)
      .replace(/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z /gm, "<time> ")
      .replace(/\(PID \d+\)/g, "(PID <pid>)");
  const answer = (line) => {
    let t = text(line);
    if (t.includes('"protocol":')) t = t.replace(/"pid":\d+/, '"pid":"<pid>"').replace(/"startedAt":\d+/, '"startedAt":"<startedAt>"').replace(/"version":"[^"]*"/, '"version":"<version>"');
    // the order of the runs is that of the files in their directory, which is the file system's
    const runs = t.match(/^(\{"id":\d+,"result":|\{"event":"runs","runs":)(\[.*\])\}$/);
    if (runs && t.includes('"column"')) t = `${runs[1]}${JSON.stringify(JSON.parse(runs[2]).sort((a, b) => (a.id < b.id ? -1 : 1)))}}`;
    return t;
  };
  return {
    ...result,
    stdout: text(result.stdout),
    stderr: log(result.stderr),
    answers: result.answers.map((lines) => lines.map(answer)),
    ...(result.stop ? { stop: { ...result.stop, stdout: text(result.stop.stdout), stderr: text(result.stop.stderr) } } : {}),
    after: { ...result.after, runs: Object.fromEntries(Object.entries(result.after.runs).map(([k, v]) => [k, text(v)])), exclude: text(result.after.exclude) },
  };
}

writeFileSync(new URL("../tests/fixtures/served.json", import.meta.url), `${JSON.stringify(results.map(normal), null, 2)}\n`);
console.log(`${results.length} setups`);
