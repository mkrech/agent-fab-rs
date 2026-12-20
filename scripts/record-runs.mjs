// Writes how agent-fab itself runs the tickets in tests/fixtures/runs.json, which `agent-fab-rs run` has to do
// the same way, to ran.json next to it: the stages, the commits, the versions and every message to pi. The pi is
// fake-pi.mjs, so no model is asked. Run it again when agent-fab or its workflows change:
//   node scripts/record-runs.mjs <path of the agent-fab repo>
// A run takes the workflow that its ticket names, from a copy of agent-fab's in the repo's .board/workflows
import { execFileSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const fixtures = new URL("../tests/fixtures/", import.meta.url);
const fab = resolve(process.argv[2] ?? "../pi-fab");
for (const name of Object.keys(process.env)) if (/^(AGENT|PI)_FAB/.test(name)) delete process.env[name];
process.env.AGENT_FAB_PI = new URL("fake-pi.mjs", fixtures).pathname;
const { RunManager } = await import(join(fab, "src", "board", "manager.ts"));

const ran = [], roots = [];
// A scenario's files are the repo's, and in the home directory with ~/; with bundled, agent-fab-rs takes the
// workflow from itself, not from a copy in the repo, which agent-fab needs
const lines = (file) => (existsSync(file) ? readFileSync(file, "utf8").trim().split("\n").filter(Boolean).map((line) => JSON.parse(line)) : []);
const home = process.env.HOME;
for (const { name, ticket, workflow, files = {}, check, answers } of JSON.parse(readFileSync(new URL("runs.json", fixtures), "utf8"))) {
  const root = realpathSync(mkdtempSync("/tmp/fab-rs-")), repo = join(root, "app");
  const git = (dir, ...args) => execFileSync("git", args, { cwd: dir, encoding: "utf8" }).trim();
  const write = (path, text) => { mkdirSync(dirname(join(root, path)), { recursive: true }); writeFileSync(join(root, path), text); };
  write("pi/answers.json", JSON.stringify(answers));
  write(`app/${ticket}`, `# 01: Add two numbers\n\n**Status:** ready-for-agent\n${workflow ? `**Workflow:** ${workflow}\n` : ""}\n- [ ] works\n`);
  write("app/.board/check.sh", check);
  cpSync(join(fab, "examples", "workflows"), join(repo, ".board", "workflows"), { recursive: true });
  for (const [path, text] of Object.entries(files)) write(path.startsWith("~/") ? path.slice(2) : `app/${path}`, text);
  git(repo, "init", "-q", "-b", "main");
  git(repo, "add", "-A");
  git(repo, "-c", "user.name=t", "-c", "user.email=t@t.invalid", "commit", "-qm", "init");

  process.env.FAKE_PI = join(root, "pi");
  process.env.HOME = root;
  const manager = new RunManager({ repo });
  manager.lock();
  const title = `${String(Number(/(\d+)[^/]*$/.exec(ticket)[1])).padStart(2, "0")}: Add two numbers`;
  const { id } = await manager.createRun(join(repo, ".board", "workflows", `${workflow ?? "implement-ticket"}.dot`), title, { task: title, ticket });
  let run;
  do {
    await new Promise((next) => setTimeout(next, 50));
    run = manager.get(id)?.state ?? manager.list().find((r) => r.id === id);
  } while (run.status === "running");
  manager.unlock();
  process.env.HOME = home;

  const same = (text) => text.replaceAll(run.worktree, "<worktree>").replaceAll(id, "<id>");
  ran.push({
    name,
    status: run.status,
    ...(run.error ? { error: run.error } : {}),
    stages: run.history.map(({ nodeId, type, visit, status, summary }) => ({ node: nodeId, type, visit, status, ...(summary ? { summary } : {}) })),
    commits: same(git(run.worktree, "log", "--reverse", "--format=%an: %s", "main..HEAD")).split("\n").filter(Boolean),
    // its files with what is in them, except the board's
    files: git(run.worktree, "ls-tree", "-r", "HEAD").split("\n").filter((line) => !line.includes("\t.board/")),
    tags: same(git(repo, "tag", "-l", `run/${id}/*`, "--format=%(refname:short) %(contents:subject)")).split("\n").filter(Boolean),
    told: lines(join(root, "pi", "told.jsonl")).map((told) => JSON.parse(same(JSON.stringify(told)))),
    started: lines(join(root, "pi", "started.jsonl")),
    steered: lines(join(root, "pi", "steered.jsonl")),
  });
  console.log(`${name}: ${run.status}${run.error ? ` (${run.error})` : ""}: ${run.history.map((s) => s.nodeId).join(" → ")}`);
  roots.push(root);
}
writeFileSync(new URL("ran.json", fixtures), `${JSON.stringify(ran, null, 1)}\n`);
// only now, as a board writes its runs once more after their end
for (const root of roots) rmSync(root, { recursive: true });
process.exit(0);
