# agent-fab-rs

A trial: the command line of [agent-fab](https://github.com/mkrech/agent-fab) in Rust, to find out whether a port is worth it. agent-fab in TypeScript stays the original: its daemon does the work, and this program asks it over its socket. When none runs, the `agent-fab` on the `PATH` starts it.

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

The options, the exit codes and the output are the same as agent-fab's, as JSON (`--json`) and as text. Different on purpose:

- No command notes that the daemon runs another version than this agent-fab, and only with `--agent` that it runs another agent.
- Wrong arguments are refused in other words (with 2 as well), and so is a whole number written as `2.0`.
- When the board does not answer, `auto-stop` and the other commands for a pass say so, not that there is no pass.
- Where agent-fab cut a text in the middle of a character (it counts UTF-16 units), the JSON has `\ufffd` instead of half a surrogate pair.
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

```bash
cargo test
cargo clippy --all-targets   # needs: rustup component add clippy rustfmt
cargo fmt --check
```

The tests start boards that answer from `boards.json`, `repo.json` and `second.json` in `tests/fixtures/` and compare with `status.json`, `watch.json`, `commands.json` and `tools.json` next to them, which agent-fab itself wrote. The last two also have what each call told the board to do. To write them again after agent-fab changed:

```bash
node scripts/record.mjs ../pi-fab
```

agent-fab's own tests of its plugins run with this program, too, in a copy of its repo:

```bash
node scripts/plugin-tests.mjs
```

## Open

- The daemon, the board itself, `init`, `check`, `serve` and `stop`
- The installed plugins still call agent-fab, not this program. opencode itself with this one is not tried, only agent-fab's tests of its plugin
- Windows: the program leaves the socket out there, as agent-fab has no daemon on Windows yet. Whether it builds there is not tried
