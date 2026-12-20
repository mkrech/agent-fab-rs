// Writes what agent-fab itself gives for the boards in tests/fixtures, which this program has to give,
// too: for those in boards.json status.json for all of them and watch.json for each alone, as JSON and
// as text; for the one in repo.json commands.json, what COMMANDS write. Run it again when agent-fab changes:
//   node scripts/record.mjs <path of the agent-fab repo>
import { execFileSync, spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { availableParallelism } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

const fixtures = new URL("../tests/fixtures/", import.meta.url);
const read = (name) => JSON.parse(readFileSync(new URL(name, fixtures), "utf8"));
const boards = read("boards.json");
const repoBoard = read("repo.json");
const fab = resolve(process.argv[2] ?? "../pi-fab");
const bin = join(fab, "bin", "agent-fab.js");
const { socketPath } = await import(join(fab, "src", "control", "protocol.ts"));

// short: a socket's path may have about 100 characters
const root = mkdtempSync("/tmp/fab-rs-");

/** Requests and board calls that change nothing */
const READS = new Set(["hello", "list", "run", "backlog", "auto_list", "auto_preview", "subscribe", "diff", "mergeBlocker", "needsUpdate", "updateBlocker", "deliverBlocker", "resumeBlocker", "canSteer"]);

const words = (line) => line.split(" ");
/** Runs of each command, and with --dry-run, with --yes, and both ways as JSON */
const asked = (...command) => [[], ["--dry-run"], ["--yes"], ["--json"], ["--dry-run", "--json"], ["--yes", "--json"]].map((how) => [...command, ...how]);
const runs = ["a1b2c3", "d4e5f6", "0a0b0c", "112233", "778899", "aabbcc", "556677", "99aabb", "nope"];
const COMMANDS = [
  ...["tickets", "tickets calc", "tickets nope", "tickets --json", "tickets docs --json", "tickets nope --json"].map(words),
  ...Object.keys(repoBoard.run).map((id) => ["log", id]),
  ...["log #d4e5f6 --stages 2", "log d4e5f6 --json", "log nope"].map(words),
  ...["a1b2c3", "d4e5f6", "112233"].flatMap((id) => ["", " --stat", " --json", " --stat --json"].map((option) => words(`diff ${id}${option}`))),
  ...["diff #0a0b0c", "diff nope"].map(words),
  ...["calc/01", "gate/01", "odd/01", "gone/01", "calc/99"].flatMap((id) => [["start", id], ["start", id, "--wait"], ["start", id, "--wait", "--json"]]),
  ...["calc --only 01,02", "late --only 01,03", "docs", "none", "none-named --only 01"].flatMap((of) => ["", " --wait", " --wait --json", " --dry-run", " --dry-run --json"].map((how) => words(`auto ${of}${how}`))),
  ...["many --dry-run --max 2 --hours 1.5", "gate --wait --json", "docs --only 01", "nope"].map((of) => words(`auto ${of}`)),
  ...["merge", "deliver", "discard", "cancel", "update", "resume"].flatMap((name) => runs.flatMap((id) => asked(name, id))),
  ...["112233", "778899"].flatMap((id) => asked("discard", id, "--delivered")),
  ...asked("answer", "#a1b2c3", "A"), ...asked("answer", "a1b2c3", "accept", "--text", "with a note"), ...asked("answer", "445566", "--text", "Größe 😀"),
  ["answer", "a1b2c3", "A", "--question", "q1", "--yes"], ["answer", "a1b2c3", "A", "--question", "q0", "--yes"], ["answer", "778899", "A", "--yes"],
  ...runs.map((id) => ["steer", id, " use the other file, see board_diff ", "--yes"]), ...asked("steer", "99aabb", "go on", "--follow-up"),
  ...asked("new", "Neues Ticket", "--feature", "calc", "--what", "Das hier", "--criterion", "eins", "--criterion", "zwei, drei", "--blocked-by", "02, 03", "--workflow", "quick"),
  ...asked("new", "Blocked"), ["new", "Unknown", "--yes"],
  ...["stop", "resume", "merge", "deliver", "discard"].flatMap((name) => [[], ["p1"], ["p2"], ["#p3"], ["p5"], ["p9"]].flatMap((id) => asked(`auto-${name}`, ...id))),
];

/** Answers that depend on what they are asked for: by the run, pass, ticket … */
const KEYS = { run: "run", answer: "run", start_ticket: "ticket", create_ticket: "title", auto_preview: "feature", auto_start: "feature", auto_stop: "pass", auto_resume: "pass", auto_merge: "pass", auto_deliver: "pass", auto_discard: "pass" };

/** As tests/common/mod.rs answers */
function answer(board, method, params) {
  let result = board[method];
  if (method === "call") result = board.call?.[params.name]?.[params.args[0]] ?? null;
  else if (method in KEYS) result = result?.[params[KEYS[method]]];
  if (result === undefined) return { error: { message: method === "run" ? `Run ${params.run} not found` : `${method}: not known here` } };
  return result?.$error ? { error: { message: result.$error } } : { result };
}

/** A board that answers on a socket; told gets what changes something */
function serve(board, path, told = []) {
  const server = createServer((socket) => {
    const send = (message) => socket.write(`${JSON.stringify(message)}\n`);
    createInterface({ input: socket }).on("line", (line) => {
      const { id, method, params } = JSON.parse(line);
      if (!READS.has(method) && !READS.has(params?.name)) told.push({ method, params });
      if (method === "subscribe") {
        send({ id, result: true });
        send({ event: "runs", runs: board.list });
      } else send({ id, ...answer(board, method, params) });
    });
    socket.on("error", () => {});
  });
  return new Promise((done) => server.listen(path, () => done(server)));
}

/** What agent-fab writes; its stdin is empty, so watch ends once it wrote what there is */
function run(dir, ...args) {
  const env = { ...process.env, AGENT_FAB_SOCKET_DIR: dir };
  delete env.AGENT_FAB;
  delete env.PI_FAB;
  return new Promise((done) => {
    const child = spawn(process.execPath, [bin, ...args], { env, stdio: ["ignore", "pipe", "pipe"] });
    let out = "";
    let err = "";
    child.stdout.setEncoding("utf8").on("data", (text) => (out += text));
    child.stderr.setEncoding("utf8").on("data", (text) => (err += text));
    child.on("close", (code) => done({ out, err, code }));
  });
}

async function agentFab(dir, ...args) {
  const { out, err, code } = await run(dir, ...args);
  if (code !== 0) throw new Error(`agent-fab ${args.join(" ")}: exit code ${code}\n${err}`);
  return out;
}

const servers = [];
try {
  const all = join(root, "all");
  mkdirSync(all);
  for (const [i, board] of boards.entries()) {
    mkdirSync(join(root, `${i}`));
    servers.push(await serve(board, join(all, `${i}.sock`)), await serve(board, join(root, `${i}`, "b.sock")));
  }
  const repo = join(realpathSync(root), "app");
  execFileSync("git", ["init", "-q", repo]);
  const recorded = [];
  let next = 0;
  const record = async () => {
    while (next < COMMANDS.length) {
      const i = next++;
      const command = COMMANDS[i];
      // a board of its own, to see what this command tells it
      const dir = join(root, `c${i}`);
      mkdirSync(dir);
      const told = [];
      const server = await serve(repoBoard, socketPath(repo, dir), told);
      const { out, err, code } = await run(dir, ...command, "--repo", repo);
      server.close();
      // which agent-fab the daemon runs is not said here
      // the clock is written as 24 hours there, whatever the system's language
      const text = command.includes("--json") ? out : out.replace(/ or at \d.*$/m, " or at 14:00:00");
      recorded[i] = { command, out: text, err: err.replace(/^Note: .*\n/, ""), code, told };
    }
  };
  await Promise.all(Array.from({ length: Math.max(1, Math.floor(availableParallelism() / 2)) }, record));
  // one command a line
  writeFileSync(new URL("commands.json", fixtures), `[\n${recorded.map((r) => JSON.stringify(r)).join(",\n")}\n]\n`);

  const watch = (i, ...args) => agentFab(join(root, `${i}`), "watch", "--all", "--until-eof", ...args);
  const [status, ...watched] = await Promise.all([
    agentFab(all, "status", "--all", "--json"),
    ...boards.map(async (_, i) => ({ json: await watch(i, "--json"), text: await watch(i) })),
  ]);
  writeFileSync(new URL("status.json", fixtures), status);
  writeFileSync(new URL("watch.json", fixtures), `${JSON.stringify(watched, null, 2)}\n`);
} finally {
  for (const server of servers) server.close();
  rmSync(root, { recursive: true });
}
process.exit(0);
