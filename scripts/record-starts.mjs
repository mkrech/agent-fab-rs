// Writes what agent-fab's daemon does when a ticket is started with start_ticket, which agent-fab-rs serve has
// to do, too: tests/fixtures/started.json, with the answers, the run as the daemon gives it (the request run)
// and as it wrote it to .board/runs when it stopped, and its commits. The tickets that run are those of
// tests/fixtures/runs.json that tests/fixtures/starts.json names, with the same fake pi; the others are
// starts that agent-fab refuses. Run it again when agent-fab or its workflows change:
//   node scripts/record-starts.mjs <path of the agent-fab repo>
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { createConnection } from "node:net";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const fab = resolve(process.argv[2] ?? "../pi-fab");
const fixtures = new URL("../tests/fixtures/", import.meta.url);
const read = (name) => JSON.parse(readFileSync(new URL(name, fixtures), "utf8"));
const scenarios = Object.fromEntries(read("runs.json").map((s) => [s.name, s]));
const { setups } = read("starts.json");
const git = execFileSync("sh", ["-c", "command -v git"], { encoding: "utf8" }).trim();
const program = (argv) => [process.execPath, join(fab, "bin", "agent-fab.js"), ...argv];

/** The socket of a repo's board, as agent-fab names it */
function socketOf(repo, dir) {
  const name = basename(repo).replace(/[^A-Za-z0-9._-]/g, "_").slice(0, 24) || "repo";
  return join(dir, `${name}-${createHash("sha256").update(repo).digest("hex").slice(0, 10)}.sock`);
}

/** A repo with the setup's tickets and files, committed, and a fake pi with the scenario's answers */
function place(setup) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "fab-s-")));
  const scenario = setup.scenario ? scenarios[setup.scenario] : undefined;
  const write = (path, text) => {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), text);
  };
  write("gitconfig", "[user]\n\tname = Ann\n\temail = ann@example.com\n[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n");
  mkdirSync(join(root, "home"));
  mkdirSync(join(root, "bin"));
  symlinkSync(realpathSync(git), join(root, "bin", "git"));
  symlinkSync(process.execPath, join(root, "bin", "node"));
  const env = {
    HOME: join(root, "home"),
    GIT_CONFIG_GLOBAL: join(root, "gitconfig"),
    GIT_CONFIG_NOSYSTEM: "1",
    // this git and node first, the rest for the checks of the workflows
    PATH: `${join(root, "bin")}:${process.env.PATH}`,
    TZ: "UTC",
    AGENT_FAB_SOCKET_DIR: join(root, "s"),
    AGENT_FAB_PI: new URL("fake-pi.mjs", fixtures).pathname,
    FAKE_PI: join(root, "pi"),
    AGENT_FAB_IDLE_MINUTES: "0",
    ...setup.env,
  };
  write("pi/answers.json", JSON.stringify(setup.answers ?? scenario?.answers ?? []));
  const app = join(root, "app");
  mkdirSync(app);
  if (scenario) {
    write(`app/${scenario.ticket}`, `# 01: Add two numbers\n\n**Status:** ready-for-agent\n${scenario.workflow ? `**Workflow:** ${scenario.workflow}\n` : ""}\n- [ ] works\n`);
    write("app/.board/check.sh", scenario.check);
    for (const [path, text] of Object.entries(scenario.files ?? {})) write(path.startsWith("~/") ? `home/${path.slice(2)}` : `app/${path}`, text);
  }
  if (setup.workflows !== false) cpSync(join(fab, "examples", "workflows"), join(app, ".board", "workflows"), { recursive: true });
  for (const [path, text] of Object.entries(setup.files ?? {})) write(`app/${path}`, text);
  const run = (...args) => execFileSync(git, args, { cwd: app, env });
  run("init", "-q", "-b", "main");
  run("add", "-A");
  run("commit", "-q", "--allow-empty", "-m", "first");
  for (const [path, text] of Object.entries(setup.uncommitted ?? {})) write(`app/${path}`, text);
  return { root, env, app, socket: socketOf(app, join(root, "s")) };
}

/** Sends the text on a connection of its own and waits for so many lines */
function ask(socket, text, lines, ms = 60_000) {
  return new Promise((done, fail) => {
    const got = [];
    let buf = "";
    const connection = createConnection(socket, () => connection.write(text));
    const timer = setTimeout(() => {
      connection.destroy();
      fail(new Error(`no answer to ${text}`));
    }, ms);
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

const results = [];
for (const setup of setups) {
  const { root, env, app, socket } = place(setup);
  const [command, ...args] = program(["serve"]);
  const child = spawn(command, args, { cwd: app, env, stdio: ["ignore", "pipe", "pipe"] });
  let stderr = "";
  child.stderr.on("data", (d) => (stderr += d));
  const exited = new Promise((done) => child.on("exit", (code, signal) => done(code ?? signal)));
  while (!(await listening(socket))) await delay(50);
  const answers = [];
  const ids = [];
  for (const ticket of setup.start) {
    const [line] = await ask(socket, `${JSON.stringify({ id: 1, method: "start_ticket", params: { ticket } })}\n`, 1);
    answers.push(JSON.parse(line));
    const id = JSON.parse(line).result?.run?.id;
    if (id) ids.push(id);
  }
  const details = [];
  // stop is the node at which the daemon stops, while the run is there
  for (const id of setup.stop ? ids : []) {
    for (let i = 0; i < 1200; i++) {
      const [line] = await ask(socket, `${JSON.stringify({ id: 2, method: "list" })}\n`, 1);
      if (JSON.parse(line).result.find((r) => r.id === id)?.node === setup.stop) break;
      await delay(100);
    }
    // until pi has been asked
    await delay(1000);
  }
  for (const id of setup.stop ? [] : ids) {
    // until it ends, as a client that watches it
    for (let i = 0; i < 1200; i++) {
      const [line] = await ask(socket, `${JSON.stringify({ id: 2, method: "list" })}\n`, 1);
      const run = JSON.parse(line).result.find((r) => r.id === id);
      if (run && run.status !== "running") break;
      await delay(100);
    }
    // what the board notes of an ended run, its diff and base, comes a moment later
    await delay(1000);
    const [line] = await ask(socket, `${JSON.stringify({ id: 3, method: "run", params: { run: id } })}\n`, 1);
    details.push(JSON.parse(line));
  }
  const [c, ...a] = program(["stop"]);
  spawnSync(c, a, { cwd: app, env, encoding: "utf8" });
  const code = await Promise.race([exited, delay(30_000).then(() => "hung")]);
  if (code === "hung") child.kill("SIGKILL");
  const saved = {};
  const dir = join(app, ".board", "runs");
  for (const name of existsSync(dir) ? readdirSync(dir).sort() : []) saved[name] = JSON.parse(readFileSync(join(dir, name), "utf8"));
  const commits = ids.map((id) =>
    execFileSync(git, ["log", "--reverse", "--format=%an: %s", `main..run/${id}`], { cwd: app, env, encoding: "utf8" }).trim().split("\n").filter(Boolean),
  );
  results.push({ name: setup.name, code, answers, details, saved, commits, ids, root, stderr });
  console.log(`${setup.name}: ${answers.map((a) => a.error?.message ?? a.result.run.status).join(", ")} ${details.map((d) => d.result?.run?.status ?? d.error?.message).join(", ")}`);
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

/** What differs from place to place and time to time, as tests/start.rs takes it out, too */
export function normal({ root, ids, stderr, ...result }) {
  const TIMES = new Set(["createdAt", "updatedAt", "startedAt", "endedAt", "finishedAt", "activeSince", "at", "checkedAt"]);
  const DURATIONS = new Set(["activeMs", "elapsedMs", "internal.elapsed_min", "internal.remaining_min"]);
  // agent-fab's own workflows are where it is installed; agent-fab-rs has them in the program, as bundled:
  const bundled = `${realpathSync(join(fab, "examples", "workflows"))}/`;
  const text = (t) =>
    ids
      .reduce((t, id, n) => t.replaceAll(id, `<id${n}>`), t.replaceAll(root, "<root>").replaceAll(bundled, "bundled:"))
      .replace(/\/\d+\.jsonl$/, "/<pid>.jsonl");
  const value = (v, key) => {
    if (TIMES.has(key) && typeof v === "number") return "<time>";
    if (DURATIONS.has(key) && typeof v === "number") return "<ms>";
    if (key === "commit" && typeof v === "string") return "<commit>";
    if (typeof v === "string") return text(v);
    if (Array.isArray(v)) return v.map((x) => value(x));
    if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [text(k), value(x, k)]));
    return v;
  };
  const normalized = value(result);
  // by their ids, which are random
  normalized.saved = Object.fromEntries(Object.entries(normalized.saved).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)));
  return normalized;
}

writeFileSync(new URL("started.json", fixtures), `${JSON.stringify(results.map(normal), null, 2)}\n`);
console.log(`${results.length} setups`);
process.exit(0);
