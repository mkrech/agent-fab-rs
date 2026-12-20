# agent-fab-rs

A trial: the command line of [agent-fab](https://github.com/mkrech/agent-fab) in Rust, to find out whether a port is worth it. agent-fab in TypeScript stays the original. This program only reads: it asks the daemon of the agent-fab that is installed, and starts, stops or changes nothing.

## What it can do

```bash
cargo run -- status          # the board of this repo
cargo run -- status --all    # every board on this machine
cargo run -- status --json
cargo run -- watch           # the runs now and after every change, until ^C
cargo run -- watch --all --json --until-eof   # as the plugins for pi and opencode start it
```

The JSON of both is the same as that of agent-fab, and so is the text of `watch`. Different on purpose:

- The text of `status` writes times as `2025-12-20 14:00:00`, not as the system's language does.
- The text of `status` does not say that the daemon runs another version than the command: here it always does.
- Sockets that a crashed board left behind are ignored, not removed.

## In pi

```bash
node scripts/pi.mjs          # arguments go to pi
```

This starts pi with agent-fab's plugin, but with this program's `watch` behind the status line. The plugin is a copy in `target/`, so neither agent-fab nor pi's settings change. The board tools and `/board` still go through agent-fab. pi's other extensions are off meanwhile, because the installed agent-fab would register the same tools. It expects the agent-fab repo next to this one as `pi-fab`; `--fab <path>` names another place.

## Measured

Against one daemon without runs, on a Mac with Apple silicon, agent-fab 0.19.1:

| | agent-fab (Node) | agent-fab-rs |
|---|---|---|
| `status --json`, time | 0.10 s | 0.01 s |
| `status --json`, memory | 99 MB | 5 MB |
| `watch --all --json`, memory | 100 MB | 5 MB |
| of it its own, not shared (`footprint`) | 49 MB | 2 MB |

## Tests

```bash
cargo test
cargo clippy --all-targets   # needs: rustup component add clippy rustfmt
```

The tests start boards that answer from `tests/fixtures/boards.json` and compare with `status.json` and `watch.json` next to it, which agent-fab itself wrote. To write them again after agent-fab changed:

```bash
node scripts/record.mjs ../pi-fab
```

## Open

- The installed plugins still start agent-fab's own `watch`, not this one; opencode with this one is not tried
- Windows: the program leaves the socket out there, as agent-fab has no daemon on Windows yet. Whether it builds there is not tried
