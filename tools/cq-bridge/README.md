# cq-bridge

> **In development. Do not use it yet.** This version makes the keys of this computer, changes the rules files, and lets the owner accept the rules. It cannot connect two computers: the code for that is there, but no command starts it.

`cq-bridge` will pass messages between the `cq` queues of two computers of one owner. The [specification](../../docs/BRIDGE.md) says how, and the [threat model](../../SECURITY.md#cq-bridge-threat-model) says what it protects. The work is tracked in [issue #157](https://github.com/niklasrichardson/session-queue/issues/157).

## Commands so far

| Command | What it does | Exit code |
| --- | --- | --- |
| `cq-bridge init --name NAME --listen ADDRESS... [--port N] [--root PATH] [--json]` | Makes `bridge.toml` and the first key, and prints its fingerprint. It never replaces a file. Without `--listen` it lists the private addresses of this computer | 0, 5 when `bridge.toml` or a key exists, 64 for a wrong value |
| `cq-bridge fingerprint [--next] [--json]` | Prints the fingerprint of the key in use, or of the next key | 0, 3 without a valid key, 5 when others have access to it |
| `cq-bridge key new [--json]` | Makes the next key. The key in use stays | 0, 3 without `bridge.toml`, 5 when there is a next key already |
| `cq-bridge key use [--json]` | Puts the next key in the place of the key in use, in one step | 0, 3 without a valid next key, 5 when others have access to it or when it is the key in use |
| `cq-bridge key protect [--json]` | Takes the access of other users to `keys/` away | 0, also when there was nothing to do; 3 without a `keys/` folder; 5 for a link, a file with another name (a hard link), a file of another user, a file whose name is not valid Unicode or a folder in `keys/`, which stay as they are. The error also says what it did protect |
| `cq-bridge listen --add ADDRESS` or `--remove ADDRESS` | Changes the addresses on which this computer listens | 0, 5 for the last address |
| `cq-bridge set KEY VALUE`, `set KEY --unset` | Changes one setting, or puts its default back. The keys: `name`, `queue_root`, `listen.port`, `computers.NAME.port`, `computers.NAME.allow_from`, `computers.NAME.limits.KEY` | 0, 6 when the computer is not registered, 64 for a wrong value |
| `cq-bridge computer add NAME --address ADDRESS... --fingerprint FP [--port N] [--allow-from NET...]` | Registers another computer, without rights | 0, 5 when it is there with other values, 64 for a wrong value |
| `cq-bridge computer address NAME --add IP` or `--remove IP`, `computer key NAME --add FP` or `--remove FP` | Changes the addresses or the fingerprints of a computer | 0, 5 for the last one, 6 when the computer, or the fingerprint to remove, is not there |
| `cq-bridge computer remove NAME` | Removes the computer, its sessions and every rule that names them | 0, 6 when it is not registered |
| `cq-bridge session add ALIAS --computer NAME --remote-name NAME` | Registers a session of another computer, without rights | 0, 5 when it is there with other values or is the name of a session here, 6 when the computer is not registered |
| `cq-bridge session remove ALIAS` | Removes the session and its rules | 0, 6 when it is not registered |
| `cq-bridge computer list`, `session list` | What `bridge.toml` has, and whether it is in force | 0, 3 without a valid `bridge.toml` |
| `cq-bridge allow FROM to TO --types LIST [--both-ways] [--scope TEXT]` | Allows message types in one direction, or in both | 0, 6 when neither name is a registered remote session, 64 when both are |
| `cq-bridge deny FROM to TO [--types LIST]` | Takes types away, or the whole rule | 0, also without such a rule |
| `cq-bridge allow FROM control COMMAND TARGET`, `deny` with the same words | The same for `pause`, `resume`, `stop` and `wake` | as above |
| `cq-bridge accept` | For the owner, in a terminal: shows everything that waits, asks, and puts it in force | 0, also when nothing waits; 3 without a valid `bridge.toml` or key; 5 without a terminal, without the right answers, or when a file changed in the meantime |
| `cq-bridge check [--json]` | Checks the rules files, and shows in plain words what is in force and what waits for the owner | 0 without an error (warnings count as 0), 3 when a file has an error or the alias list cannot be used |
| `cq-bridge can [--json] FROM to TO TYPE` | Says whether this computer allows the message now, and why | 0 yes, 5 no |
| `cq-bridge can [--json] FROM control COMMAND TARGET` | The same for `pause`, `resume`, `stop` or `wake` | 0 yes, 5 no |

All of them also exit 64 for a wrong word in the command, and 70 when the settings folder cannot be found, or for another error. With `--json` an error is one JSON object too. `fingerprint`, `check`, `can` and the two `list` commands write nothing.

Every command except `accept` takes `--json`. The commands that change a rule also exit 3 when `bridge.toml` is invalid or missing, and 5 when an editor changed it in the meantime or when the queue follows another accepted copy. A removal also exits 5 when the accepted queue root cannot be used: it is saved, but `cq` may not know of it yet. After exit 70, run the command again: it finishes what was left.

**What widens access waits for `accept`. What narrows it works at once.** `accept` is the only command that puts a wider rule in force. It needs a terminal, and no flag or variable skips that. This guards against mistakes; it is not a security boundary ([section 2.6](../../docs/BRIDGE.md#26-accepting)).

The forms that only remove something also work while `bridge.toml` is broken. They save the removal in the accepted copy and the alias list, exit 0, and say on stderr that the file could not be changed. When `bridge.toml` is a link, a command puts a file in its place and says so.

`can` adds a note when the answer is yes but the other computer has no fingerprint or no address in force, so it cannot connect yet. The exit code stays 0.

The rules are in `bridge.toml` in the settings folder: `~/.cq`, or the folder in `CQ_CONFIG_DIR`. The commands keep its comments and its order. The format is in [section 2](../../docs/BRIDGE.md#2-rules-file-bridgetoml) of the specification. A rule that widens access is in force only when the accepted copy, `state/bridge/accepted.toml`, has it too. Only `accept` adds to that copy.

What `cq remote clean` has removed is not in force, also when both files still have it. `check` and `can` read that from `bridge/remotes.json` and `bridge/names.json` in the accepted queue root. When these cannot be used, nothing is in force, and `check` says why ([section 3.3](../../docs/BRIDGE.md#33-alias-list-remotesjson)). `check` also warns of a rule with a local name that is reserved for a remote session, and `can` says no to it.

A queue follows one accepted copy. Nothing is in force when `names.json` has the `id` of another copy (another settings folder manages the queue) or a higher `revision` (the accepted copy is an old one, for example from a backup). `check` shows both as an error. `accept` gets out of both: it takes the queue over, or starts from an empty copy. In both cases it shows that to the owner first, and then all of `bridge.toml` as new ([section 2.5](../../docs/BRIDGE.md#25-the-accepted-copy-and-what-is-in-force)).

Nothing is in force either when a rules file is really inside a queue root (also through a link), when the queue root is a network path, or when a session record in `members/` cannot be read. A network volume that is mounted under a local path is not noticed: keep the queue root on a local volume ([limits](../../docs/BRIDGE.md#21-fields)).

## Keys

`keys/bridge.pem` in the settings folder holds the private key and its certificate, and `keys/bridge-next.pem` the next pair during a key change. No command prints a private key. Keep `keys/` out of synced folders and shared backups.

- **Access.** Only the owner has access to `keys/` and its files (on Windows also SYSTEM), from the moment that they are made. Each command checks that before it reads a key, and exits 5 when somebody else has access. `cq-bridge key protect` repairs that, but it never takes over a file of another user. Compare the fingerprint with the one that the other computers have after it. If it is not the same, or if somebody may have read the key, change it too.
- **Fingerprint.** It is on two lines in a terminal, to compare by eye, and on one line everywhere else.
- **A key change.** `key new` here, add the new fingerprint on the other computers, `key use` here, then remove the old fingerprint there. On the other computers that is `computer key NAME --add FP`, then `accept`, and later `computer key NAME --remove FP`.
- **A crash.** The file has the old pair or the new pair, never a mix. When `key use` exits 70, its text says whether to run it again or what to repair first. Without a next key, `key use` saves the key in use, prints its fingerprint and exits 3. Compare it with the one that `key new` printed: only if it is the same, the change is complete. When `init` ended after it wrote `bridge.toml`, `key new` and `key use` make the key.
- **A key file that is not valid.** The text names the repair: `key new`, then `key use`.
- **The own fingerprint.** `bridge.toml` with the fingerprint of this computer itself, at another computer, is an error, so nothing is in force. The same goes for a key file that is there but cannot be used, when the file names other computers.

## Build and test

```bash
cargo test -p cq-bridge
```

For a longer fuzz run, or to run one failed case again with the seed that it printed:

```bash
CQ_BRIDGE_FUZZ_SEED=7 CQ_BRIDGE_FUZZ_CASES=1000000 cargo test -p cq-bridge fuzz
```

A plain `cargo build` or `cargo test` in the repository leaves this crate out.

- `src/wire/` reads and writes the frames of [section 6](../../docs/BRIDGE.md#6-wire-format), and works out the digest. The network part uses the frames that it needs. `src/wire/fuzz.rs` tries many valid and broken frames, the same ones each time.
- `src/update.rs` saves a removal in the accepted copy and then writes the history and the alias list ([section 2.5](../../docs/BRIDGE.md#25-the-accepted-copy-and-what-is-in-force)). `src/accepted.rs` writes the accepted copy. The tests end the function after each durable step, and cut the power on a pretend disk.
- `src/edit.rs` changes the text of `bridge.toml` with `toml_edit`. `src/change.rs` has the commands that change rules. One test runs many of them and edits by hand in a random order, and checks after each step that nothing wider is in force.
- `src/accept.rs` is `accept`. Its tests use a terminal that they make themselves.
- `tests/cli.rs` runs the program with temporary folders. It also ends the program after each durable step.
- `src/net.rs` is the network part ([section 5](../../docs/BRIDGE.md#5-network-and-tls)): `listen.rs` and `dial.rs` make the connections, `tls.rs` has the TLS settings, `limits.rs` the limits before login, and `socket.rs` the time limits. No command starts it yet. `src/net/tls/tests.rs` does handshakes in memory. `src/net/tests/` connects over 127.0.0.1, with ports that the system chooses, short times, and peers that break the rules.
- `tests/dependencies.rs` checks what is really built: `cq` has only the crates of a fixed list, and none is for TLS or the network. A new dependency of `cq` fails this test until you add it to the list. `cq-bridge` itself has a list too. It also checks that there are only the agreed features in `rustls` and `rcgen`.

`rcgen` makes the certificates, `rustls` does TLS and `socket2` opens the sockets. The first two need a C compiler, as `cq` does, and no NASM.

The tests use the feature `faults` of `cq`, which does not build without debug assertions. So `cargo test --release` does not work for this crate.
