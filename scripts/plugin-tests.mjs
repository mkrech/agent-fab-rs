// Runs agent-fab's own tests of its plugins for pi and opencode with this program in the place of its
// command, in a copy of the repo:
//   node scripts/plugin-tests.mjs [--fab <path of the agent-fab repo>]
import { spawnSync } from "node:child_process";
import { constants, cpSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { callProgram, fabRepo } from "./plugin.mjs";

const fab = fabRepo(process.argv.slice(2));
const dir = mkdtempSync("/tmp/fab-rs-");
let status = 1;
try {
  const copy = join(dir, "fab");
  // without the history; clones the files where the disk can
  cpSync(fab, copy, { recursive: true, verbatimSymlinks: true, mode: constants.COPYFILE_FICLONE, filter: (path) => path !== join(fab, ".git") });
  callProgram(copy);
  // the agent-fab that starts the daemon
  mkdirSync(join(dir, "path"));
  symlinkSync(join(copy, "bin", "agent-fab.js"), join(dir, "path", "agent-fab"));
  const uses = /extension\/agent-fab|opencode-plugin\/|from ".*plugin-shared\/agent-fab/;
  const tests = readdirSync(join(copy, "test"))
    .filter((name) => name.endsWith(".test.ts") && uses.test(readFileSync(join(copy, "test", name), "utf8")))
    .map((name) => join("test", name));
  const env = { ...process.env, PATH: `${join(dir, "path")}:${process.env.PATH}` };
  delete env.AGENT_FAB;
  delete env.PI_FAB;
  const options = ["--experimental-ffi", "--disable-warning=ExperimentalWarning", "--test"];
  ({ status } = spawnSync(process.execPath, [...options, ...tests], { cwd: copy, env, stdio: "inherit" }));
} finally {
  rmSync(dir, { recursive: true, force: true });
}
process.exit(status ?? 1);
