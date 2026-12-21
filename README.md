# agent-fab-rs

A trial: the command line of [agent-fab](https://github.com/mkrech/agent-fab) in Rust, to find out whether a port is worth it. agent-fab in TypeScript stays the original: its daemon does the work, and this program asks it over its socket. When none runs, the `agent-fab` on the `PATH` starts it. Only `run` does the work itself, without a daemon. `serve` is the start of a daemon of its own, which so far runs the tickets that `start` gives it.

## What it can do

```bash
cargo run -- status          # the board of this repo
cargo run -- status --all    # every board on this machine
cargo run -- status --json
cargo run -- watch           # the runs now and after every change, until ^C
cargo run -- watch --all --json --until-eof   # as the plugins for pi and opencode start it
cargo run -- tickets         # the open tickets; tickets <feature> for those of one
cargo run -- log <run>       # its stages, last agent response and command output; --stages <n>
cargo run -- diff <run>      # its changes as a patch; --stat for their size
cargo run -- check <file…>   # the errors and warnings of workflow files, without the daemon
```

And what changes something:

```bash
cargo run -- start calc/03 --wait            # a ticket's run; auto <feature> for the autopilot
cargo run -- merge <run>                     # also deliver, discard, cancel, update, resume
cargo run -- answer <run> <option>           # also steer <run> <message>, new <title>
cargo run -- auto-merge                      # also auto-stop, auto-resume, auto-deliver, auto-discard
```

All but `start` and `auto` ask first. Without a terminal they do nothing and end with 2, unless they have `--yes`; `--dry-run` only shows the question.

And what the plugins for pi and opencode call, one call of a board tool as JSON:

```bash
echo '{"params":{"run":"a3d7d8"},"canAsk":true}' | cargo run -- tool board_merge
```

`--pi`, `--agent` and `--worktrees` go to the daemon when a command starts it, as with agent-fab.

## Setting a repo up

```bash
cargo run -- init [dir]       # the current directory without one; --yes takes every default
```

`init` does what agent-fab's does, with its questions: it makes a git repo with a first commit when there is none (with a skeleton for an empty directory: `--node`, `--python` or `--plain`), copies agent-fab's workflows into `.board/workflows/`, writes a `.board/check.sh` for the project's stack (with ruff for Python, if wanted), asks for the agent of `.board/config.json`, shows check.sh and commits `.board/` alone. What is there already stays. Without a terminal and without `--yes` it neither makes a repo nor commits. Ctrl-D stops it, where agent-fab waits.

## A daemon of its own

```bash
cargo run -- serve [repo]     # in the foreground, until stop, SIGTERM, ^C or idle; its log on stderr
cargo run -- stop [repo]      # stops the repo's daemon, agent-fab's as this one's
```

`serve` is the daemon, as agent-fab's: it takes the repo's lock (`.board/lock`, which agent-fab and this program read alike, and which it takes over when its process has ended), keeps the board's state out of git in the repo's `info/exclude`, reads the runs saved in `.board/runs` (one that was active counts as interrupted), and serves them on the repo's socket in `~/.agent-fab/boards`. The clients of both programs see the same: `status`, `watch` and `log`, and the plugins' status line. `diff` is not there yet, as it asks the daemon for the patch. It stops on `stop`, SIGTERM or ^C, and after `AGENT_FAB_IDLE_MINUTES` (default 10, 0 never) without a run or a client that follows the board, and then writes the runs back as agent-fab does. A closed terminal does not stop it.

It starts the run of a ticket (`start_ticket`, as `agent-fab start <ticket>` asks for it) with agent-fab's checks and their messages: a ticket that is not there, done, waiting, blocked, not committed, that has a run already or whose workflow is missing, takes no ticket or has errors; a repo without a commit or with a detached HEAD. The run gets its worktree and branch as with agent-fab and goes to its end in the daemon, with pi. Meanwhile and after, `list`, `run` and the pushed events show it as agent-fab's board does, with its stages and why each went where it went, its context, threads, tokens and cost, its versions, its diff and, once it succeeded, how it stands against its base; `.board/runs` has it in agent-fab's format. A run that is still going when the daemon stops counts as interrupted. Of the board's calls (`call`, as `agent-fab cancel`, `steer` and `resume` make them), it answers `cancel`, `steer` (also as a follow-up, once pi answered it), `canSteer`, `resumeBlocker`, `resumable`, `resume`, `updateBlocker`, `update`, `needsUpdate` and `answer`: a run that was cancelled or interrupted, also by a daemon that stopped, goes on at the node it stopped in, with its stages, context, visits, threads and their pi sessions, tokens and time. A run that succeeded is brought up to date with its base by agent-fab's update, the repo's `.board/workflows/lib/update.dot` or else this program's, hung on its workflow at the node `update` as agent-fab does it: it merges in the base, an agent resolves conflicts, the checks run and an agent reviews; one that failed can be tried again, and one that the daemon's stop interrupted goes on, with agent-fab's messages for the updates it refuses. Its nodes have the models of their own and of the update's stylesheet, never those of the run's. `needsUpdate` asks git now how many commits of its base a run lacks and which files would conflict. A run asks the person at a gate (a `hexagon`) and for the dialogs of pi's extensions (select, confirm, input, editor): it waits with the question on the board, and `agent-fab answer` (the request `answer`) or the call gives the answer, with agent-fab's options, shortcuts, notes, free text, time limit and default, and its messages for an answer that does not fit. The other calls, starting a pass, the backlog and agent-fab's board (`agent-fab` without a command) get `<method> is not in agent-fab-rs yet`. The commands of both programs still start agent-fab's daemon when none runs. Not as in agent-fab, besides:

- It checks no models: not the one of a run before it starts it, where agent-fab tries it with pi and refuses the run when that fails, nor those of the workflows when it starts.
- Its runs go to pi alone: a daemon whose agent is another (`--agent`, `AGENT_FAB_AGENT`, `.board/config.json`) refuses to start one. A run has no log yet (`watch_log`).
- A run of one of the workflows in the program has `bundled:<file>` as its workflow, where agent-fab has the path of its own copy, where it is installed; agent-fab's daemon cannot resume such a run, this one can. The program does not check its own workflows again when it starts one of them.
- It looks at a run's diff when a stage begins, before it goes on, and at the end, together with its base, before the end shows, where agent-fab does both alongside; so a run that has just ended shows them at once.
- It checks a run against its base only when the run succeeds, not when it starts nor after a merge.
- A run that goes on is a new run of Petri that begins at the node the old one stopped in, over an edge from the start that the program adds. The limits of visits (`max_visits`, `max_node_visits`) count from there anew, where agent-fab counts the visits before, too. A node that is no longer in the workflow is refused with agent-fab's message at once, where agent-fab's run fails with it. A run that stopped in agent-fab's delivery is not resumed, as this program does not have it yet.
- The update is a new run of Petri, too, which begins at the update's start. Its nodes are in the workflow that Petri gets, with the inputs of the update put in, and the update's start and its node `update` are steps of this program; Petri does not see `phase`, agent-fab's own attribute. As in agent-fab, its nodes take nothing from the run's graph (no retry target, retries, `on_failure` or limit of visits); since Petri takes the smaller of a node's limit and the graph's, the graph's limit goes on each of the run's own nodes instead.
- It hears its signals before it takes the lock, so one that comes early stops it as one that comes later. agent-fab ends at once on one before it listens, and leaves its lock.
- It reads the runs in the order of their file names, agent-fab in the one the file system gives. A run's id twice is a broken board in either.
- It leaves the autopilot's passes in `.board/auto` as they are, where agent-fab marks one that was running as interrupted.
- It says its own version, so agent-fab's commands note that the daemon runs another one.
- It writes the date in the message on a lock that is held in American English, where agent-fab writes it in the language of the system.
- It reads a run file only to 64 levels deep, which no run of agent-fab reaches: a run that goes deeper shows emptied where it does, and its file stays as it was.
- It keeps the half characters that agent-fab leaves where it cut a text, in its answers and in the runs it writes back, as one of the last 2048 characters of Unicode (U+10F800 to U+10FFFF, for private use) meanwhile. A text that has one of these itself gets half a character in its place.

## A run without the daemon

```bash
cargo run -- run calc/03                                # until it ends; ^C cancels it
cargo run -- run calc/03 --isolation srt
cargo run -- run calc/03 --workflow quick-ticket        # not the one the ticket names
```

The run takes the workflow that the ticket names in a line `**Workflow:** quick-ticket`, else `implement-ticket`, by the name of its file or of its graph. It looks for it in the repo's `.board/workflows` first, then in agent-fab's own ticket workflows, which this program has a copy of in [`workflows/`](workflows), with all that they name and the delivery and update in `lib/`: `implement-ticket`, `quick-ticket`, `thorough-ticket`, `research-ticket`, `audit-ticket` and `versions-ticket`. Only one that takes a ticket (`{{ inputs.ticket }}`, also in a file it names with `@`) can run. A path with `@~/` is in your home directory, as in agent-fab.

A workflow of the repo's own runs as in agent-fab, as far as this program has its parts: the attributes `budget`, `budget_steer` and `version`, which it checks as agent-fab does, `max_visits`, `retry_target`, `on_failure`, the model of a node (`model`, `provider`, `reasoning_effort`, `model_stylesheet`), and the values `internal.*` and `current_node` for the conditions of its edges. `internal.label.<node>` is the label that the node chose, for the edges of the nodes after it: its own edges still see the one of its last visit, as in agent-fab.

The run has a worktree next to the repo and a branch `run/<id>`, with a commit after every stage, and one at the end for what a stage did that was cancelled or failed. In the end it names the git commands to look at its changes, to merge them and to clean up. Its history and pi's sessions are in `~/.agent-fab/runs/<id>/` (`AGENT_FAB_RUNS_DIR` names another directory). Its context has what agent-fab notes there, also where the run is (`current_node`, `internal.node_visit_count`) and how the last agent was asked (`internal.fidelity`, `internal.thread_id`). It ends with 0 when the run succeeded, else with 1.

[Petri](https://github.com/lithoscomputer/petri) goes through the workflow, at a fixed commit; worktree, commits, pi and isolation are from here. When a review changes files, the checks run again, as in agent-fab.

### Isolation

`--isolation local`, the default, is none: a run may do all that you may. With `--isolation srt`, every agent and every check runs in Anthropic's [Sandbox Runtime](https://github.com/anthropic-experimental/sandbox-runtime) (`npm install -g @anthropic-ai/sandbox-runtime`):

- It writes only in the worktree, to pi's sessions of this run, to its own copy of pi's settings, to a directory for temporary files that goes when the run ends, and to `/tmp/claude`, which srt always allows. `TMPDIR` names that directory. On macOS, `mktemp` without a template does not ask `TMPDIR`, not even with a prefix (`-t`), so the run has its own `mktemp` first in the `PATH`, which adds it.
- pi runs with that copy of its settings and login. Only tokens that it renews for a login go back to yours, within seconds and at the end. The copy goes when the run ends. If the run itself is killed, two copies stay in the run's directory: `agent` with the login, and `gitconfig` with your git settings.
- It reads nothing in your home directory but the worktree, the repo's `.git`, git's settings with the files they include, and pi's directory with what links in it lead to. That one has pi's login, so an agent can read it.
- It gets all environment variables of the shell that you start it in, with the tokens in them. An agent can read these, too, and send them to a host that the repo allows: start the run without those that it does not need, for example with `env -u GITHUB_TOKEN`.
- It reaches only the hosts that the repo allows. Without one no model can be asked, so `.board/isolation.json` in the main checkout is needed:

```json
{ "network": ["api.anthropic.com"], "read": ["~/.nvm"], "write": [] }
```

`read` and `write` name more folders, for programs or caches in your home directory. The run says what this file allows, and which folders of the `PATH` it cannot read. When srt is missing, does not work or does not let git or pi start, no run starts: it never goes on with less isolation than asked for.

On Linux, srt also needs `bubblewrap`, `socat` and `ripgrep`. Ubuntu 24.04 and later keep bubblewrap from working: see srt's README, and for 26.04 also the AppArmor profile that [the CI](.github/workflows/ci.yml) unloads. Both are settings of the whole machine. There, a run sees the rest of your home directory as empty, and what it writes there is lost.

**The repo sets its own limits.** `.board/isolation.json` can allow any host and any folder, also your whole home directory, so `--isolation srt` protects you from a misled agent, not from a repo that you do not trust. Read the file before the first run in such a repo. An agent cannot change the one that counts for its run, but it can change the file on its branch, and after a merge that counts for the next run: look for it in the diff.

What it does not keep out: a process that detaches itself outlives the run, still behind the fence. And the worktree is the agent's: call git there only from the main checkout, as the commands in the end do. `git status` in the worktree can run commands that an agent put into the settings of another repo inside it. The same is true of its scripts, which you run without the fence.

### Not as in agent-fab

- Only with pi. When `--agent`, `AGENT_FAB_AGENT` or `.board/config.json` names another agent, no run starts.
- Sub-workflows (`lib/`, `import`), nodes for a prompt without tools, and pull requests are not there yet: a workflow with one does not start. A gate fails, as nobody is there to answer it. Nobody can ask a run to stop, so `internal.stop_requested` is always false. The check of `research-ticket` looks at the links of the sources: with `--isolation srt`, `.board/isolation.json` has to allow their hosts, else it leaves them to the review.
- The board does not show the run, and neither knows of the other: do not start the same ticket on both.
- No resume, no steering, and pi's questions are declined, as nobody is there to answer.
- When pi ends during a stage, the next stage of that thread goes on with its session in a new pi.
- A verdict that is no valid JSON is refused in other words.
- With an isolation, the commits call no git hooks and leave out changes in repos inside the worktree. A repo whose files go through a git filter cannot run with one, as the filter's command would run outside; only Git LFS can.
- What a cancelled or failed stage did is committed when the run ends. agent-fab does so before a merge.

### The other commands

agent-fab has no `run`. For all others, the options, the exit codes and the output are the same as agent-fab's, as JSON (`--json`) and as text. Different on purpose:

- No command notes that the daemon runs another version than this agent-fab, and only with `--agent` that it runs another agent.
- Wrong arguments are refused in other words (with 2 as well), and so is a whole number written as `2.0`.
- When the board does not answer, `auto-stop` and the other commands for a pass say so, not that there is no pass.
- Where agent-fab cut a text in the middle of a character (it counts UTF-16 units), the JSON has `\ufffd` instead of half a surrogate pair. So does what `run` tells pi.
- The text writes times as `2025-12-20 14:00:00`, not as the system's language does.
- Sockets that a crashed board left behind are ignored, not removed.
- `tool` starts no daemon when `AGENT_FAB_DAEMON` or `AGENT_FAB_CONTROL` is 0. Calls that the plugins' own checks would not let through can get other answers.

## In pi

```bash
node scripts/pi.mjs          # arguments go to pi
```

This starts pi with agent-fab's plugin, but with this program behind the status line, `/board` and the board tools. The plugin is a copy in `target/`, so neither agent-fab nor pi's settings change. agent-fab itself only runs the daemon. pi's other extensions are off meanwhile, because the installed agent-fab would register the same tools. It expects the agent-fab repo next to this one as `pi-fab`; `--fab <path>` names another place.

## Measured

Against one daemon without runs, on a Mac with Apple silicon, agent-fab 0.19.1:

| | agent-fab (Node) | agent-fab-rs |
|---|---|---|
| `status --json`, time | 0.10 s | 0.01 s |
| `status --json`, memory | 99 MB | 5 MB |
| `tool board_status`, time | 0.10 s | 0.01 s |
| `tool board_status`, memory | 99 MB | 5 MB |
| `watch --all --json`, memory | 100 MB | 5 MB |
| of it its own, not shared (`footprint`) | 49 MB | 2 MB |

## Tests

The first build needs access to GitHub, as Petri comes from there at a fixed commit, and to crates.io.

```bash
cargo test
cargo clippy --all-targets   # needs: rustup component add clippy rustfmt
cargo fmt --check
```

The tests start boards that answer from `boards.json`, `repo.json` and `second.json` in `tests/fixtures/` and compare with `status.json`, `watch.json`, `commands.json` and `tools.json` next to them, which agent-fab itself wrote. The last two also have what each call told the board to do. `run` goes through the tickets of `runs.json` with a pi that gives fixed answers (`fake-pi.mjs`), each with the workflow it names, and has to have the same stages, commits, files, versions and messages to pi as agent-fab, whose are in `ran.json`, with the model that each pi was started with and what it was told while it worked. Some tickets have a workflow of their own, or run with the workflow of this program where agent-fab needs a copy in the repo. `check` has to say what agent-fab says, in `checked.json`, of the workflows in `tests/fixtures/check/`: one for each of its rules, with imports, files named with `@` and files it cannot read, the workflows in agent-fab's own tests (`from-tests/`) and its delivery and update (`examples/`), which the script copies there; and with the options of the daemon anywhere, as agent-fab takes them out before it reads the files. `init` has to say, write and commit what agent-fab's does in the places of `inits.json`, as in `inited.json`: new and empty directories, repos without a commit or without an author, each stack, a ruff that is clean, finds something, fails or cannot be started, no git, a repo set up before, configs that are wrong or no JSON, files and directories where it wants the other, and dialogs at a terminal, with the answers typed once it asks. A broken config has to get the words of `JSON.parse`, in `json-parse.json`, for some thousand texts, and numbers the digits of `String`, in `numbers.tsv`, for some ten thousand. Ctrl-D and an answer that is not UTF-8 are tested only here: agent-fab waits for ever at the one and shows the other otherwise. `serve` and `stop` have to say and answer what agent-fab's do in the places of `daemons.json`, as in `served.json`, and leave the same files: saved runs of every kind, the requests that it answers and wrong ones, a lock held, stale, unreadable or being taken over, a socket someone listens on or nobody, wrong arguments and configs, and each way to stop. The daemon has to start the tickets of `starts.json` as agent-fab's does, in `started.json`: its answers, the run as it ended and as it saved it, and its commits, with the runs of `runs.json` and the fake pi (with a budget, versions, models, a retry target, `on_failure=succeed` and two reviews among them), one that the daemon stops while pi works, one that is steered, also as a follow-up and once refused by pi, cancelled and resumed, one that is resumed after the daemon stopped, gates that are answered, time out with and without a default, are cancelled or wait across a restart, dialogs of pi that are answered, turned down or wait beyond the agent's time limit, labels with a shortcut, also on edges of different weights, a time limit of 0, a run that is updated twice, one whose conflicts with its base an agent resolves, an update that fails and is tried again, one that the daemon's stop interrupts, the update of this program where the repo has none, updates of the repo's own that take nothing from the run's graph and end at a failed update node, one with a stylesheet of its own beside the run's, `needsUpdate` before and after the base moved on, and the calls that it refuses, updates among them; and the starts that it refuses, a gate without an option among them. A setup's `steps` wait for a node or status, look at the run, answer its question (`<question>` stands for the id of the open one), make another board call, commit on the base (`base`, whose commits are `<base0>` and so on in what is compared) or start the daemon again; what pi was asked in its dialogs and answered is in `dialogs.jsonl`, and compared, too. `START_ONLY=<text>` runs only the setups whose name has the text, and `START_DUMP=<file>` writes what the daemon gave, normalized, to compare by hand. The test of the isolation needs srt and says so when it is not there. To write the files again after agent-fab changed:

```bash
node scripts/record.mjs ../pi-fab
node scripts/record-runs.mjs ../pi-fab
node scripts/record-checks.mjs ../pi-fab
node scripts/record-inits.mjs ../pi-fab   # its dialogs at a terminal need python3
node scripts/record-json.mjs
node scripts/record-numbers.mjs
node scripts/record-daemons.mjs ../pi-fab
node scripts/record-starts.mjs ../pi-fab
```

agent-fab's own tests of its plugins run with this program, too, in a copy of its repo:

```bash
node scripts/plugin-tests.mjs
```

## Open

- The daemon: `auto`, acting on runs and passes (deliver, merge, discard, the budget and a stop after the version), the log of a run, the backlog, and the board itself. `run` checks a workflow with Petri and its own rules, not yet with `check`'s
- `run` with opencode, and with a run to resume. `--isolation srt` is not tried with a login of pi that has to be renewed during a run
- The installed plugins still call agent-fab, not this program. opencode itself with this one is not tried, only agent-fab's tests of its plugin
- Windows: the program leaves the socket out there, as agent-fab has no daemon on Windows yet. Whether it builds there is not tried
