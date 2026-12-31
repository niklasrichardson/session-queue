# cq-bridge

> **In development. Do not use it yet.** This version only reads the rules files. It has no network code, no keys and no command that accepts a rule, so it cannot connect two computers.

`cq-bridge` will pass messages between the `cq` queues of two computers of one owner. The [specification](../../docs/BRIDGE.md) says how, and the [threat model](../../SECURITY.md#cq-bridge-threat-model) says what it protects. The work is tracked in [issue #157](https://github.com/niklasrichardson/session-queue/issues/157).

## Commands so far

| Command | What it does | Exit code |
| --- | --- | --- |
| `cq-bridge check [--json]` | Checks the rules files, and shows in plain words what is in force and what waits for the owner | 0 without an error (warnings count as 0), 3 when a file has an error |
| `cq-bridge can [--json] FROM to TO TYPE` | Says whether this computer allows the message now, and why | 0 yes, 5 no |
| `cq-bridge can [--json] FROM control COMMAND TARGET` | The same for `pause`, `resume`, `stop` or `wake` | 0 yes, 5 no |

Both also exit 64 for a wrong word in the command, and 70 when the settings folder cannot be found. They write nothing.

The rules are in `bridge.toml` in the settings folder: `~/.cq`, or the folder in `CQ_CONFIG_DIR`. The format is in [section 2](../../docs/BRIDGE.md#2-rules-file-bridgetoml) of the specification. A rule that widens access is in force only when the accepted copy, `state/bridge/accepted.toml`, has it too. No command makes that copy yet, so on a real computer nothing is in force.

## Build and test

```bash
cargo test -p cq-bridge
```

For a longer fuzz run, or to run one failed case again with the seed that it printed:

```bash
CQ_BRIDGE_FUZZ_SEED=7 CQ_BRIDGE_FUZZ_CASES=1000000 cargo test -p cq-bridge fuzz
```

A plain `cargo build` or `cargo test` in the repository leaves this crate out.

- `src/wire/` reads and writes the frames of [section 6](../../docs/BRIDGE.md#6-wire-format), and works out the digest. No command uses it yet. `src/wire/fuzz.rs` tries many valid and broken frames, the same ones each time.
- `tests/cli.rs` runs the program with temporary folders.
- `tests/handshake.rs` does TLS handshakes in memory, with the settings of the specification and keys that it makes itself.
- `tests/dependencies.rs` checks what is really built: no TLS or network library in `cq`, and only the agreed features in `rustls`.

The TLS libraries (`rustls`, `rcgen`) are dependencies of the tests only, until the program has network code. They need a C compiler, as `cq` does.
