// Starts pi with agent-fab's plugin, but with this program behind its tools, /board and the status line:
//   node scripts/pi.mjs [--fab <path of the agent-fab repo>] [arguments for pi]
// The plugin is a copy in target/, so neither agent-fab nor pi's settings change. pi's other extensions are
// off meanwhile: the installed agent-fab would register the same tools.
import { spawn } from "node:child_process";
import { cpSync, mkdirSync, rmSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { callProgram, fabRepo, root } from "./plugin.mjs";

const args = process.argv.slice(2);
const fab = fabRepo(args);
const plugin = join(root, "target", "pi-plugin");
rmSync(plugin, { recursive: true, force: true });
mkdirSync(plugin, { recursive: true });
for (const dir of ["extension", "plugin-shared"]) cpSync(join(fab, dir), join(plugin, dir), { recursive: true });
// the agent-fab that starts the daemon when none runs
const path = join(plugin, "path");
mkdirSync(path);
symlinkSync(join(fab, "bin", "agent-fab.js"), join(path, "agent-fab"));
callProgram(plugin);

const pi = spawn("pi", ["--no-extensions", "--extension", join(plugin, "extension", "agent-fab.ts"), ...args], {
  stdio: "inherit",
  env: { ...process.env, PATH: `${path}:${process.env.PATH}` },
});
// ^C is for pi
process.on("SIGINT", () => {});
pi.on("error", (error) => {
  console.error(`pi does not start: ${error.message}`);
  process.exit(1);
});
pi.on("exit", (code, signal) => process.exit(code ?? (signal ? 1 : 0)));
