// Writes what agent-fab's init does in the places of SETUPS, which this program has to do, too; those
// with answers that are typed in a terminal, which python3 gives them:
// tests/fixtures/inited.json, with what it wrote, the files it left (its own workflow files as <bundled>)
// and the commits. Each place has a
// home, a git config and a PATH of its own, where a ruff that answers as told can be. Run it again
// when agent-fab changes:
//   node scripts/record-inits.mjs <path of the agent-fab repo>
import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

const fab = resolve(process.argv[2] ?? "../pi-fab");
const setups = JSON.parse(readFileSync(new URL("../tests/fixtures/inits.json", import.meta.url), "utf8"));

/** What a ruff answers, by what it is told to be (as tests/init.rs makes it) */
const RUFF = {
  clean: "echo '[]'",
  dirty: `echo '[{"code":"F401"},{"code":"F841"},{"code":"E999"}]'`,
  broken: "echo 'ruff failed' >&2\necho '  cause: Failed to parse pyproject.toml' >&2\nexit 2",
  // one that is not executable
  noexec: "echo '[]'",
};
const git = execFileSync("sh", ["-c", "command -v git"], { encoding: "utf8" }).trim();

/** The place, as a setup has it */
function place(root, setup) {
  const home = join(root, "home");
  mkdirSync(home);
  const author = setup.author === false ? "" : "[user]\n\tname = Ann\n\temail = ann@example.com\n";
  // nothing of git goes on in the background after a call
  writeFileSync(join(root, "gitconfig"), `${author}[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n`);
  const bin = join(root, "bin");
  mkdirSync(bin);
  if (!setup.nogit) symlinkSync(realpathSync(git), join(bin, "git"));
  if (setup.ruff) {
    writeFileSync(join(bin, "ruff"), `#!/bin/sh\n${RUFF[setup.ruff]}\n`);
    chmodSync(join(bin, "ruff"), setup.ruff === "noexec" ? 0o644 : 0o755);
  }
  const env = {
    HOME: home,
    GIT_CONFIG_GLOBAL: join(root, "gitconfig"),
    GIT_CONFIG_NOSYSTEM: "1",
    // nothing but its own: no ruff of the machine
    PATH: bin,
    ...setup.env,
  };
  const app = join(root, "app");
  for (const [path, text] of Object.entries(setup.files ?? {})) {
    mkdirSync(dirname(join(app, path)), { recursive: true });
    writeFileSync(join(app, path), text);
    // a ruff of the project's own, as uv installs it
    if (path.endsWith("/bin/ruff")) chmodSync(join(app, path), 0o755);
  }
  if (setup.git) {
    mkdirSync(app, { recursive: true });
    const run = (...args) => execFileSync(git, args, { cwd: app, env });
    run("init", "-q", "-b", "main");
    if (setup.git === "commit") {
      run("add", "-A");
      run("-c", "user.name=Setup", "-c", "user.email=setup@example.com", "commit", "-q", "--allow-empty", "-m", "Before");
    }
  }
  // where it is called from is there, empty if nothing else is in it
  const cwd = join(root, setup.cwd ?? "");
  mkdirSync(cwd, { recursive: true });
  return { env, cwd };
}

/** What a place has after the call: its files (those agent-fab copies only by their hash), commits and status */
function after(root) {
  const app = join(root, "app");
  const files = {};
  const walk = (dir, under) => {
    for (const name of readdirSync(dir).sort()) {
      const path = join(dir, name);
      const rel = under ? `${under}/${name}` : name;
      if (name === ".git" && !under) continue;
      if (statSync(path).isDirectory()) walk(path, rel);
      else {
        const text = readFileSync(path, "utf8");
        const executable = (statSync(path).mode & 0o111) !== 0;
        // agent-fab's own files by name alone
        const own = rel.startsWith(".board/workflows/") ? join(fab, "examples", "workflows", rel.slice(".board/workflows/".length)) : undefined;
        const shown = own && existsSync(own) && statSync(own).isFile() && readFileSync(own, "utf8") === text ? "<bundled>" : text;
        files[rel] = executable ? { executable: shown } : shown;
      }
    }
  };
  if (existsSync(app)) walk(app, "");
  const repo = existsSync(join(app, ".git"));
  const git = (...args) => execFileSync("git", args, { cwd: app, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"], env: { ...process.env, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null" } });
  return {
    left: files,
    // a repo without a commit has no log
    commits: repo ? (() => { try { return git("log", "--format=%an <%ae> %s", "--name-only").trim(); } catch { return ""; } })() : null,
    status: repo ? git("status", "--porcelain", "--untracked-files=all") : null,
  };
}

/** A question that waits for its answer: what it shows ends so */
const ASKS = "(\\] |: )$";

/**
 * Runs a program in a terminal of its own (Python's pty, as Node has none) and types each answer once it
 * asks: what the terminal shows (stdout, stderr and what is typed) and the exit code, as JSON
 */
const TERMINAL = `
import json, os, pty, re, sys
program, cwd, env, typed = json.loads(sys.argv[1])
pid, fd = pty.fork()
if pid == 0:
    os.chdir(cwd)
    os.execve(program[0], program, env)
shown = b""
while True:
    try:
        data = os.read(fd, 4096)
    except OSError:
        data = b""
    if not data:
        break
    shown += data
    if re.search(rb"${ASKS}", shown):
        if not typed:
            os.kill(pid, 9)
            sys.exit("asks more than was typed:\\n" + shown.decode("utf-8", "replace"))
        os.write(fd, (typed.pop(0) + "\\n").encode())
_, status = os.waitpid(pid, 0)
print(json.dumps({"shown": shown.decode("utf-8", "replace"), "code": os.waitstatus_to_exitcode(status)}))
`;

/** What agent-fab shows in a terminal, where each answer is typed once it asks */
function inTerminal(argv, cwd, env, typed) {
  const program = [process.execPath, join(fab, "bin", "agent-fab.js"), ...argv];
  const ran = spawnSync("python3", ["-c", TERMINAL, JSON.stringify([program, cwd, { ...env, TERM: "dumb" }, typed])], { encoding: "utf8" });
  if (ran.status !== 0) throw new Error(`${argv.join(" ")}: ${ran.stderr}`);
  const { shown, code } = JSON.parse(ran.stdout);
  // Node writes \r\n itself after what is typed, which the terminal makes \r\r\n: the lines without \r
  return { stdout: shown.replace(/\r/g, ""), stderr: "", status: code };
}

const inited = [];
for (const setup of setups) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "fab-init-")));
  try {
    const { env, cwd } = place(root, setup);
    const run = (argv) => spawnSync(process.execPath, [join(fab, "bin", "agent-fab.js"), ...argv], { cwd, env, encoding: "utf8", input: "" });
    for (const argv of setup.before ?? []) run(argv);
    const ran = setup.typed ? inTerminal(setup.argv, cwd, env, setup.typed) : run(setup.argv);
    const here = (text) => text.split(root).join("<dir>");
    inited.push({ ...setup, out: here(ran.stdout), err: here(ran.stderr), code: ran.status, ...after(root) });
  } finally {
    rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  }
}
writeFileSync(new URL("../tests/fixtures/inited.json", import.meta.url), `${JSON.stringify(inited, null, 2)}\n`);
console.log(`${inited.length} setups`);
