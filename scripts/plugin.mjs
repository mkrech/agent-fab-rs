// For the scripts here that run agent-fab's plugins with this program in the place of its command.
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const root = fileURLToPath(new URL("..", import.meta.url));
const program = join(root, "target", "release", "agent-fab-rs");

/** The agent-fab repo: the one after --fab, which is taken out of args, else the one next to this */
export function fabRepo(args) {
  const at = args.indexOf("--fab");
  const fab = at < 0 ? resolve(root, "../pi-fab") : resolve(args.splice(at, 2)[1] ?? "");
  if (existsSync(join(fab, "plugin-shared"))) return fab;
  console.error(`No agent-fab repo in ${fab}: name it with --fab <path>`);
  process.exit(2);
}

/** Builds the program, and has the plugins in dir (a copy) call it */
export function callProgram(dir) {
  const built = spawnSync("cargo", ["build", "--release", "--quiet"], { cwd: root, stdio: "inherit" });
  if (built.status !== 0) process.exit(1);
  const file = join(dir, "plugin-shared", "agent-fab.ts");
  const call = "spawn(node, [BIN, ...args],";
  const text = readFileSync(file, "utf8");
  if (text.split(call).length !== 2) {
    console.error(`${file} starts agent-fab in another way now: adapt scripts/plugin.mjs`);
    process.exit(1);
  }
  writeFileSync(file, text.replace(call, () => `spawn(${JSON.stringify(program)}, args,`));
}
