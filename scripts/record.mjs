// Writes what agent-fab itself gives for the boards in tests/fixtures, which this program has to give,
// too: for those in boards.json status.json for all of them and watch.json for each alone, as JSON and
// as text; for the one in repo.json commands.json, what COMMANDS write; and for that and the one in
// second.json tools.json, what CALLS of the board tools give. Run it again when agent-fab changes:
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
const secondBoard = read("second.json");
const fab = resolve(process.argv[2] ?? "../pi-fab");
const bin = join(fab, "bin", "agent-fab.js");
const { socketPath } = await import(join(fab, "src", "control", "protocol.ts"));
const { BOARD_TOOL_NAMES } = await import(join(fab, "src", "control", "board-tools.ts"));
const { commandOfTool } = await import(join(fab, "src", "cli.ts"));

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
  ...asked("new", "Blocked"), ["new", "Unknown", "--yes"], ["new", "Blocked", "--blocked-by", ",", "--yes"],
  ...["pi", "opencode"].map((agent) => ["tickets", "docs", "--agent", agent]), ["--agent", "opencode", "merge", "d4e5f6", "--dry-run"], ["--pi", "/x/pi", "tickets", "docs", "--worktrees", "/x"],
  ...["stop", "resume", "merge", "deliver", "discard"].flatMap((name) => [[], ["p1"], ["p2"], ["#p3"], ["p5"], ["p9"]].flatMap((id) => asked(`auto-${name}`, ...id))),
];

const call = (boards, name, params, more = { canAsk: true }) => ({ boards, name, input: { params, ...more } });
const here = { cwd: "/home/me/app/src", canAsk: true };
const onRun = ["merge", "deliver", "discard", "cancel", "update", "resume"].map((name) => `board_${name}`);
const onPass = ["stop", "resume", "merge", "deliver", "discard"].map((name) => `board_auto_${name}`);
const ticket = { title: "Neues Ticket", feature: "calc", what: "Das hier", criteria: ["eins", "zwei, drei"], blockedBy: ["02", "03"], workflow: "quick" };
/**
 * Calls of the board tools: with no board that runs, with the one in repo.json, and with the one in
 * second.json as well. Each question is also answered with a yes, and with a yes to another question
 */
const CALLS = [
  ...["board_status", "board_merge", "board_create_ticket", "board_auto_stop"].map((name) => call(0, name, { run: "a1b2c3", title: "X" })),
  ...[1, 2].flatMap((n) => [
    ...[{}, { compact: true }, { run: "#a1b2c3" }, { run: "d4e5f6" }, { run: "nope" }, { run: "eeff00" }, { ticket: "calc/02" }, { ticket: "01" }, { ticket: "nope" }, { ticket: "calc/05", board: "app" }].map((params) => call(n, "board_status", params, {})),
    ...runs.flatMap((run) => [call(n, "board_diff", { run }), call(n, "board_diff", { run, stat: true }), call(n, "board_log", { run })]),
    ...onPass.flatMap((name) => [{}, { pass: "p1" }, { pass: "p2" }, { pass: "#p5" }, { pass: "p9" }].map((params) => call(n, name, params))),
    ...["calc/01", "calc/02", "calc/04", "nope"].map((id) => call(n, "board_start_ticket", { ticket: id })),
    call(n, "board_create_ticket", ticket), call(n, "board_create_ticket", ticket, here),
    call(n, "board_auto_start", { feature: "docs" }, here), call(n, "board_auto_start", { feature: "docs" }),
  ]),
  ...["app", "APP/", "old/app", "/home/me/app", "me/app", "nope", " ", ""].flatMap((board) => [call(2, "board_status", { board, compact: true }, {}), call(2, "board_cancel", { run: "a1b2c3", board }), call(2, "board_auto_stop", { board })]),
  call(2, "board_status", { run: "eeff00", board: "old/app" }, {}), call(2, "board_answer", { run: "eeff00", choice: "A" }), call(2, "board_start_ticket", { ticket: "07" }),
  call(2, "board_create_ticket", { title: "Alt" }, { cwd: "/home/me/old/app", canAsk: true }), call(2, "board_create_ticket", { title: "Alt" }, { cwd: "/home/me/old/app2", canAsk: true }),
  call(2, "board_auto_start", { feature: "old", board: "old/app" }), call(2, "board_auto_resume", { pass: "p8" }),
  ...onRun.flatMap((name) => runs.flatMap((run) => [call(1, name, { run }), call(1, name, { run }, {})])),
  ...["112233", "778899"].map((run) => call(1, "board_discard", { run, as: "delivered" })), call(1, "board_discard", { run: "112233", as: "lost" }), call(1, "board_discard", { run: "112233", as: "discarded" }),
  ...[{ choice: "A" }, { text: "Größe 😀" }, { choice: "accept", text: "with a note" }, { choice: "A", question: "q1" }, { choice: "A", question: "q0" }, { choice: "", text: "x" }].flatMap((how) => ["a1b2c3", "445566", "778899"].map((run) => call(1, "board_answer", { run, ...how }))),
  call(1, "board_answer", { run: "a1b2c3", choice: "A" }, {}),
  ...runs.map((run) => call(1, "board_steer", { run, text: " use the other file, see board_diff " })),
  ...[{ text: "go on", mode: "followUp" }, { text: "go on", mode: "steer" }, { text: "go on", mode: "later" }, { text: "  " }, {}].map((how) => call(1, "board_steer", { run: "99aabb", ...how })), call(1, "board_steer", { run: "445566", text: "x" }, {}),
  call(1, "board_steer", { run: "nope", mode: "later" }), call(1, "board_discard", { run: "nope", as: "lost" }), call(1, "board_steer", { run: "a1b2c3", mode: "later" }),
  ...[{ title: "Blocked" }, { title: "Blocked", criteria: [], blockedBy: [], what: "", feature: "" }, { title: "Unknown" }].map((params) => call(1, "board_create_ticket", params)), call(1, "board_create_ticket", ticket, {}),
  ...["gate/01", "calc/01"].map((id) => call(1, "board_start_ticket", { ticket: id }, {})),
  ...[{ feature: "calc", tickets: ["01", "02"] }, { feature: "docs", tickets: ["01"] }, { feature: "many", maxTickets: 2, hours: 1.5 }, { feature: "none" }, { feature: "gate" }, { feature: "nope" }].flatMap((params) => [call(1, "board_auto_start", params), call(1, "board_auto_start", params, {})]),
  ...onPass.map((name) => call(1, name, { pass: "p3" }, {})),
  ...[1, 2.9, 0, -3, 500].map((stages) => call(1, "board_log", { run: "d4e5f6", stages })),
  call(1, "board_nope", {}), call(1, "status", {}), { boards: 1, name: "board_status", input: {} },
];

/** Answers that depend on what they are asked for: by the run, pass, ticket … */
const KEYS = { run: "run", answer: "run", start_ticket: "ticket", create_ticket: "title", auto_preview: "feature", auto_start: "feature", auto_stop: "pass", auto_resume: "pass", auto_merge: "pass", auto_deliver: "pass", auto_discard: "pass" };

/** As tests/common/mod.rs answers */
function answer(board, method, params) {
  let result = board[method];
  if (method === "call") result = board.call?.[params.name]?.[params.args[0]] ?? null;
  else if (method === "backlog" && params?.ticket) {
    const one = result.find((t) => [t.id, t.number].includes(params.ticket));
    result = one && [{ ...one, text: `# ${one.title}\n\nText` }];
  } else if (method in KEYS) result = result?.[params[KEYS[method]]];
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
const run = (dir, ...args) => runWith("", dir, ...args);

function runWith(input, dir, ...args) {
  const env = { ...process.env, AGENT_FAB_SOCKET_DIR: dir };
  delete env.AGENT_FAB;
  delete env.PI_FAB;
  return new Promise((done) => {
    const child = spawn(process.execPath, [bin, ...args], { env, stdio: "pipe" });
    child.stdin.on("error", () => {}).end(input);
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
  /** Does work on all items, as many at once as this machine takes well */
  const each = async (items, work) => {
    const results = [];
    let next = 0;
    const worker = async () => {
      while (next < items.length) {
        const i = next++;
        results[i] = await work(items[i], i);
      }
    };
    await Promise.all(Array.from({ length: Math.max(1, Math.floor(availableParallelism() / 2)) }, worker));
    return results;
  };
  // the clock is written as 24 hours there, whatever the system's language
  const clock = (text) => text.replace(/ or at \d+:\d\d:\d\d([ \u202f][AP]M)?/g, " or at 14:00:00");
  // one a line, with the replacement character for half ones, which agent-fab leaves where it cuts a text
  const line = (entry) => JSON.stringify(entry, (_, value) => (typeof value === "string" ? value.toWellFormed() : value));
  const write = (name, list) => writeFileSync(new URL(name, fixtures), `[\n${list.map(line).join(",\n")}\n]\n`);

  const recorded = await each(COMMANDS, async (command, i) => {
    // a board of its own, to see what this command tells it
    const dir = join(root, `c${i}`);
    mkdirSync(dir);
    const told = [];
    const server = await serve(repoBoard, socketPath(repo, dir), told);
    const { out, err, code } = await run(dir, ...command, "--repo", repo);
    server.close();
    // which agent-fab the daemon runs is not said here
    return { command, out: clock(out), err: err.replace(/^Note: the daemon runs agent-fab .*\n/, ""), code, told };
  });
  write("commands.json", recorded);

  const called = await each(CALLS, async ({ boards: running, name, input }, i) => {
    const dir = join(root, `t${i}`);
    mkdirSync(dir);
    const told = [[], []];
    const servers = await Promise.all([repoBoard, secondBoard].slice(0, running).map((board, b) => serve(board, join(dir, `${b}.sock`), told[b])));
    const once = async (input) => {
      const { out, code } = await runWith(JSON.stringify(input), dir, "tool", name);
      const done = { boards: running, name, input, out: JSON.parse(clock(out)), code, told: told.map((t) => t.splice(0)) };
      return done;
    };
    const first = await once(input);
    const { question } = first.out;
    const more = question
      ? [await once({ ...input, agreed: question }), await once({ ...input, agreed: { ...question, [question.about === undefined ? "message" : "about"]: "another" } }), ...(question.about === undefined ? [] : [await once({ ...input, agreed: { ...question, message: "another" } })])]
      : [];
    for (const server of servers) server.close();
    return [first, ...more];
  });
  write("tools.json", called.flat());

  writeFileSync(new URL("tools.tsv", fixtures), BOARD_TOOL_NAMES.map((tool) => `${tool}\t${commandOfTool(tool)}\n`).join(""));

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
