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

/** agent-fab serve in the place, once it listens */
async function serve({ env, app, socket }) {
  const [command, ...args] = program(["serve"]);
  const child = spawn(command, args, { cwd: app, env, stdio: ["ignore", "pipe", "pipe"] });
  const daemon = { child, stderr: "" };
  child.stderr.on("data", (d) => (daemon.stderr += d));
  daemon.exited = new Promise((done) => child.on("exit", (code, signal) => done(code ?? signal)));
  while (!(await listening(socket))) await delay(50);
  return daemon;
}

/** agent-fab stop, and how the daemon ended */
async function stop({ env, app }, daemon) {
  const [c, ...a] = program(["stop"]);
  spawnSync(c, a, { cwd: app, env, encoding: "utf8" });
  const code = await Promise.race([daemon.exited, delay(30_000).then(() => "hung")]);
  if (code === "hung") daemon.child.kill("SIGKILL");
  return code;
}

/** Until the run is at this node, or has this status; for a minute at most. One that waits for an answer runs on */
async function until(socket, id, { node, status }) {
  for (let i = 0; ; i++) {
    const [line] = await ask(socket, `${JSON.stringify({ id: 2, method: "list" })}\n`, 1);
    const run = JSON.parse(line).result.find((r) => r.id === id);
    const going = (s) => s === "running" || s === "waiting";
    if (run && (node ? run.node === node && run.status === "running" : status ? run.status === status : !going(run.status))) break;
    if (i === 600) throw new Error(`run ${id} did not get to ${node ?? status ?? "its end"}: ${JSON.stringify(run)}`);
    await delay(100);
  }
  // until pi has been asked, or what the board notes of an ended run, its diff and base, is there
  await delay(1000);
}

const results = [];
for (const setup of setups) {
  const where = place(setup);
  const { root, env, app, socket } = where;
  let daemon = await serve(where);
  const answers = [];
  const ids = [];
  for (const ticket of setup.start) {
    const [line] = await ask(socket, `${JSON.stringify({ id: 1, method: "start_ticket", params: { ticket } })}\n`, 1);
    answers.push(JSON.parse(line));
    const id = JSON.parse(line).result?.run?.id;
    if (id) ids.push(id);
  }
  // what is done to the first run after its start: wait for a node or status, a board call, a commit on the
  // base, a restart
  const calls = [];
  // the commits on the base, whose hashes differ from time to time
  const bases = [];
  let stderr = "";
  for (const step of setup.steps ?? []) {
    if (step.node || step.status) await until(socket, ids[0], step);
    // the question the run asks now
    const asked = async () => {
      const [line] = await ask(socket, `${JSON.stringify({ id: 5, method: "run", params: { run: ids[0] } })}\n`, 1);
      return JSON.parse(line).result?.run?.pending?.id;
    };
    if (step.look) {
      const [line] = await ask(socket, `${JSON.stringify({ id: 5, method: "run", params: { run: ids[0] } })}\n`, 1);
      calls.push(JSON.parse(line));
    }
    if (step.answer) {
      // run: null for none
      const params = { run: ids[0], ...step.answer };
      if (params.run === null) delete params.run;
      if (params.question === "<question>") params.question = await asked();
      const [line] = await ask(socket, `${JSON.stringify({ id: 6, method: "answer", params })}\n`, 1);
      calls.push(JSON.parse(line));
    }
    if (step.call) {
      const question = await asked();
      const args = (step.args ?? ["<run>"]).map((a) => (a === "<run>" ? ids[0] : a === "<question>" ? question : a));
      const [line] = await ask(socket, `${JSON.stringify({ id: 4, method: "call", params: { name: step.call, args } })}\n`, 1);
      calls.push(JSON.parse(line));
    }
    if (step.base) {
      // a commit on the base branch, in the repo itself
      for (const [path, text] of Object.entries(step.base.files)) {
        mkdirSync(dirname(join(app, path)), { recursive: true });
        writeFileSync(join(app, path), text);
      }
      execFileSync(git, ["add", "-A"], { cwd: app, env });
      execFileSync(git, ["commit", "-q", "-m", step.base.message], { cwd: app, env });
      bases.push(execFileSync(git, ["rev-parse", "HEAD"], { cwd: app, env, encoding: "utf8" }).trim());
    }
    if (step.restart) {
      await stop(where, daemon);
      stderr += daemon.stderr;
      daemon = await serve(where);
    }
  }
  const details = [];
  for (const id of setup.stopped ? [] : ids) {
    // until it ends, as a client that watches it
    await until(socket, id, {});
    const [line] = await ask(socket, `${JSON.stringify({ id: 3, method: "run", params: { run: id } })}\n`, 1);
    details.push(JSON.parse(line));
  }
  const code = await stop(where, daemon);
  stderr += daemon.stderr;
  const saved = {};
  const dir = join(app, ".board", "runs");
  for (const name of existsSync(dir) ? readdirSync(dir).sort() : []) saved[name] = JSON.parse(readFileSync(join(dir, name), "utf8"));
  const commits = ids.map((id) =>
    execFileSync(git, ["log", "--reverse", "--format=%an: %s", `main..run/${id}`], { cwd: app, env, encoding: "utf8" }).trim().split("\n").filter(Boolean),
  );
  // what pi was told, and told while it worked
  const lines = (name) => (existsSync(join(root, "pi", name)) ? readFileSync(join(root, "pi", name), "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l)) : []);
  const pi = setup.steps ? { pi: { told: lines("told.jsonl"), steered: lines("steered.jsonl"), dialogs: lines("dialogs.jsonl") } } : {};
  results.push({ name: setup.name, code, answers, ...(setup.steps ? { calls } : {}), details, saved, commits, ...pi, ids, bases, root, stderr });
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
export function normal({ root, ids, bases, stderr, ...result }) {
  const TIMES = new Set(["createdAt", "updatedAt", "startedAt", "endedAt", "finishedAt", "activeSince", "at", "checkedAt"]);
  const DURATIONS = new Set(["activeMs", "elapsedMs", "internal.elapsed_min", "internal.remaining_min"]);
  // agent-fab's own workflows are where it is installed; agent-fab-rs has them in the program, as bundled:
  const bundled = `${realpathSync(join(fab, "examples", "workflows"))}/`;
  const text = (t) =>
    ids
      .reduce((t, id, n) => t.replaceAll(id, `<id${n}>`), t.replaceAll(root, "<root>").replaceAll(bundled, "bundled:"))
      .replace(/\/\d+\.jsonl$/, "/<pid>.jsonl")
      // a base commit by its hash, short or long
      .replace(/\b[0-9a-f]{7,40}\b/g, (hash) => {
        const n = bases.findIndex((base) => base.startsWith(hash));
        return n < 0 ? hash : `<base${n}>`;
      });
  const value = (v, key) => {
    if (TIMES.has(key) && typeof v === "number") return "<time>";
    if (DURATIONS.has(key) && typeof v === "number") return "<ms>";
    if (key === "commit" && typeof v === "string") return "<commit>";
    if (typeof v === "string" && /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(v)) return "<uuid>";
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
