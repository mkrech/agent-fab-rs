// Starts pi with agent-fab's plugin, but with this program's watch behind its status line:
//   node scripts/pi.mjs [--fab <path of the agent-fab repo>] [arguments for pi]
// The plugin is a copy in target/, so neither agent-fab nor pi's settings change. pi's other extensions are
// off meanwhile: the installed agent-fab would register the same tools.
import { spawn, spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url));
const args = process.argv.slice(2);
const at = args.indexOf("--fab");
const fab = at < 0 ? resolve(root, "../pi-fab") : resolve(args.splice(at, 2)[1] ?? "");
if (!existsSync(join(fab, "plugin-shared"))) {
  console.error(`No agent-fab repo in ${fab}: name it with --fab <path>`);
  process.exit(2);
}
const built = spawnSync("cargo", ["build", "--release", "--quiet"], { cwd: root, stdio: "inherit" });
if (built.status !== 0) process.exit(1);

const plugin = join(root, "target", "pi-plugin");
rmSync(plugin, { recursive: true, force: true });
mkdirSync(plugin, { recursive: true });
for (const dir of ["extension", "plugin-shared"]) cpSync(join(fab, dir), join(plugin, dir), { recursive: true });
// the board tools still go through agent-fab itself
symlinkSync(join(fab, "bin"), join(plugin, "bin"));
const file = join(plugin, "plugin-shared", "agent-fab.ts");
const call = "spawn(node, [BIN, ...args],";
const text = readFileSync(file, "utf8");
if (text.split(call).length !== 2) {
  console.error(`${file} starts agent-fab in another way now: adapt scripts/pi.mjs`);
  process.exit(1);
}
const program = JSON.stringify(join(root, "target", "release", "agent-fab-rs"));
writeFileSync(file, text.replace(call, () => `spawn(args[0] === "watch" ? ${program} : node, args[0] === "watch" ? args : [BIN, ...args],`));

const pi = spawn("pi", ["--no-extensions", "--extension", join(plugin, "extension", "agent-fab.ts"), ...args], { stdio: "inherit" });
// ^C is for pi
process.on("SIGINT", () => {});
pi.on("error", (error) => {
  console.error(`pi does not start: ${error.message}`);
  process.exit(1);
});
pi.on("exit", (code, signal) => process.exit(code ?? (signal ? 1 : 0)));
