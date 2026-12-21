// Writes what agent-fab's check says of the workflows in tests/fixtures/check, which this program has to
// say, too: tests/fixtures/checked.json. Before, it copies there what it checks of agent-fab itself: the
// workflows of its tests (from-tests/) and its delivery and update with their files (examples/). Run it
// again when agent-fab changes:
//   node scripts/record-checks.mjs <path of the agent-fab repo>
import { spawnSync } from "node:child_process";
import { cpSync, mkdirSync, readFileSync, readdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const dir = realpathSync(new URL("../tests/fixtures/check/", import.meta.url));
const fab = resolve(process.argv[2] ?? "../pi-fab");

// the workflows in the tests of agent-fab: every string that is one, without ${…} in it
const TESTS = ["dot-parse", "validate", "workflow", "import", "quoting", "agents"];
const LITERAL = /`((?:[^`\\]|\\[\s\S])*)`|"((?:[^"\\\n]|\\.)*)"|'((?:[^'\\\n]|\\.)*)'/g;
rmSync(join(dir, "from-tests"), { recursive: true, force: true });
mkdirSync(join(dir, "from-tests"));
const seen = new Set();
for (const test of TESTS) {
  const source = readFileSync(join(fab, "test", `${test}.test.ts`), "utf8");
  let n = 0;
  for (const m of source.matchAll(LITERAL)) {
    const raw = m[1] ?? m[2] ?? m[3];
    if (m[1] !== undefined && raw.includes("${")) continue;
    // the string as the test has it, its escapes resolved
    const text = new Function(`return ${m[0]};`)();
    if (!/^\s*(strict\s+)?(di)?graph\b/i.test(text) || seen.has(text)) continue;
    seen.add(text);
    writeFileSync(join(dir, "from-tests", `${test}-${String(++n).padStart(2, "0")}.dot`), text);
  }
}

// the delivery and the update agent-fab attaches, with their prompts and scripts
rmSync(join(dir, "examples"), { recursive: true, force: true });
const examples = join(fab, "examples", "workflows");
for (const part of ["lib", "prompts/forge", "prompts/update", "scripts/check.sh", "scripts/forge", "scripts/update"]) {
  cpSync(join(examples, part), join(dir, "examples", part), { recursive: true });
}

const dots = (sub) => readdirSync(join(dir, sub)).filter((f) => f.endsWith(".dot")).sort().map((f) => join(sub, f).replace(/^\.\//, ""));
const check = (...files) => ({ argv: ["check", ...files] });
const CALLS = [
  ...dots(".").map((f) => check(f)),
  ...dots("parse").map((f) => check(f)),
  ...dots("parts").map((f) => check(f)),
  ...dots("from-tests").map((f) => check(f)),
  ...dots("examples/lib").map((f) => check(f)),
  ...readdirSync(join(dir, "../../../workflows")).filter((f) => f.endsWith(".dot")).sort().map((f) => check(`../../../workflows/${f}`)),
  check("budget.dot", "subgraphs.dot", "parse/id.dot"),
  check("subgraphs.dot", "nothing.dot", "edges.dot"),
  check("parts"),
  check(),
  // the options of the daemon anywhere, every other argument a file
  check("--json", "budget.dot"),
  check("budget.dot", "-x.dot", "--", "--agent=pi"),
  { argv: ["--agent", "opencode", "check", "budget.dot", "--pi", "pi", "--worktrees=/tmp", "subgraphs.dot"] },
  { argv: ["--agent=claude", "check", "budget.dot"] },
  { argv: ["check", "budget.dot", "--agent"] },
  { argv: ["check", "budget.dot", "--pi", "-x"] },
  { argv: ["check", "budget.dot"], env: { AGENT_FAB_AGENT: "claude" } },
  { argv: ["check", "budget.dot"], env: { PI_FAB_AGENT: "x" } },
  { argv: ["check", "budget.dot"], env: { AGENT_FAB_AGENT: "", PI_FAB_AGENT: "x" } },
];

// what the caller has set does not count
const env = { ...process.env };
for (const name of ["AGENT_FAB_AGENT", "PI_FAB_AGENT"]) delete env[name];
const checked = CALLS.map((call) => {
  const ran = spawnSync("node", [join(fab, "bin", "agent-fab.js"), ...call.argv], { cwd: dir, encoding: "utf8", env: { ...env, ...call.env } });
  // the place of the fixtures is another one where the test runs
  const here = (text) => text.split(dir).join("<dir>");
  return { ...call, out: here(ran.stdout), err: here(ran.stderr), code: ran.status };
});
writeFileSync(new URL("../tests/fixtures/checked.json", import.meta.url), `${JSON.stringify(checked, null, 2)}\n`);
console.log(`${checked.length} calls`);
