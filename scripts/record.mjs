// Writes what agent-fab itself gives for the boards in tests/fixtures/boards.json, which this program
// has to give, too: status.json for all of them, watch.json for each alone, as JSON and as text. Run it
// again when agent-fab changes:
//   node scripts/record.mjs <path of the agent-fab repo>
import { spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

const fixtures = new URL("../tests/fixtures/", import.meta.url);
const boards = JSON.parse(readFileSync(new URL("boards.json", fixtures), "utf8"));
const bin = join(resolve(process.argv[2] ?? "../pi-fab"), "bin", "agent-fab.js");
// short: a socket's path may have about 100 characters
const root = mkdtempSync("/tmp/fab-rs-");

function serve(board, path) {
  const server = createServer((socket) => {
    const send = (message) => socket.write(`${JSON.stringify(message)}\n`);
    createInterface({ input: socket }).on("line", (line) => {
      const { id, method } = JSON.parse(line);
      if (method === "subscribe") {
        send({ id, result: true });
        send({ event: "runs", runs: board.list });
      } else send(method in board ? { id, result: board[method] } : { id, error: { message: `Unknown method: ${method}` } });
    });
    socket.on("error", () => {});
  });
  return new Promise((done) => server.listen(path, () => done(server)));
}

/** What agent-fab writes; its stdin is empty, so watch ends once it wrote what there is */
function agentFab(dir, ...args) {
  const env = { ...process.env, AGENT_FAB_SOCKET_DIR: dir };
  delete env.AGENT_FAB;
  delete env.PI_FAB;
  return new Promise((done, failed) => {
    const child = spawn(process.execPath, [bin, ...args], { env, stdio: ["ignore", "pipe", "inherit"] });
    let out = "";
    child.stdout.setEncoding("utf8").on("data", (text) => (out += text));
    child.on("close", (code) => (code === 0 ? done(out) : failed(new Error(`agent-fab ${args.join(" ")}: exit code ${code}`))));
  });
}

const servers = [];
try {
  const all = join(root, "all");
  mkdirSync(all);
  for (const [i, board] of boards.entries()) {
    mkdirSync(join(root, `${i}`));
    servers.push(await serve(board, join(all, `${i}.sock`)), await serve(board, join(root, `${i}`, "b.sock")));
  }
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
