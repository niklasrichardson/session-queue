# cq-bridge

> **In development. Do not use it yet.** This version makes the keys of this computer, changes the rules files, lets the owner accept the rules, connects two computers, passes messages and control commands between them, and tests its setup. It has run only in tests on one computer.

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
| `cq-bridge run` | Connects to the computers in the accepted rules, until Ctrl+C or a stop signal. It reads changed rules again within about a second. Before the first `accept` it waits. It passes tasks, infos, results and control commands | 0, 3 without a valid key or with an accepted copy or queue root that cannot be used, 5 when a bridge runs already or when others have access to the key |
| `cq-bridge status [--json]` | Shows the running bridge, its connections and how many changes wait for `accept` | 0 when it runs, 10 when it does not |
| `cq-bridge doctor [--computer NAME] [--json]` | Tests the whole setup: the settings folder, the key, the rules, the addresses, the firewall, the queue, and each other computer. It gives each problem with its fix, and changes nothing. While a bridge runs it asks that one, else it makes a test connection to each address ([section 13](../../docs/BRIDGE.md#13-doctor)) | 0 without a FAIL (warnings count as 0), 6 when the computer is not registered, 12 with a FAIL |

All of them also exit 64 for a wrong word in the command, and 70 when the settings folder cannot be found, or for another error. With `--json` an error is one JSON object too. `fingerprint`, `check`, `can`, `status`, `doctor` and the two `list` commands write nothing.

Every command except `accept` and `run` takes `--json`. The commands that change a rule also exit 3 when `bridge.toml` is invalid or missing, and 5 when an editor changed it in the meantime or when the queue follows another accepted copy. A removal also exits 5 when the accepted queue root cannot be used: it is saved, but `cq` may not know of it yet. After exit 70, run the command again: it finishes what was left.

**What widens access waits for `accept`. What narrows it works at once.** `accept` is the only command that puts a wider rule in force. It needs a terminal, and no flag or variable skips that. This guards against mistakes; it is not a security boundary ([section 2.6](../../docs/BRIDGE.md#26-accepting)).

The forms that only remove something also work while `bridge.toml` is broken. They save the removal in the accepted copy and the alias list, exit 0, and say on stderr that the file could not be changed. When `bridge.toml` is a link, a command puts a file in its place and says so.

`can` adds a note when the answer is yes but the other computer has no fingerprint or no address in force, so it cannot connect yet. The exit code stays 0.

The rules are in `bridge.toml` in the settings folder: `~/.cq`, or the folder in `CQ_CONFIG_DIR`. The commands keep its comments and its order. The format is in [section 2](../../docs/BRIDGE.md#2-rules-file-bridgetoml) of the specification. A rule that widens access is in force only when the accepted copy, `state/bridge/accepted.toml`, has it too. Only `accept` adds to that copy.

What `cq remote clean` has removed is not in force, also when both files still have it. `check` and `can` read that from `bridge/remotes.json` and `bridge/names.json` in the accepted queue root. When these cannot be used, nothing is in force, and `check` says why ([section 3.3](../../docs/BRIDGE.md#33-alias-list-remotesjson)). `check` also warns of a rule with a local name that is reserved for a remote session, and `can` says no to it.

A queue follows one accepted copy. Nothing is in force when `names.json` has the `id` of another copy (another settings folder manages the queue) or a higher `revision` (the accepted copy is an old one, for example from a backup). `check` shows both as an error. `accept` gets out of both: it takes the queue over, or starts from an empty copy. In both cases it shows that to the owner first, and then all of `bridge.toml` as new ([section 2.5](../../docs/BRIDGE.md#25-the-accepted-copy-and-what-is-in-force)).

Nothing is in force either when a rules file is really inside a queue root (also through a link), when the queue root is a network path, or when a session record in `members/` cannot be read. A network volume that is mounted under a local path is not noticed: keep the queue root on a local volume ([limits](../../docs/BRIDGE.md#21-fields)).

## The running bridge

`cq-bridge run` runs in the foreground. It listens on the addresses in `bridge.toml`, dials the computers in the accepted rules, and logs in with the pinned keys. It dials only when something waits for a computer, and the connection ends 5 minutes after the last message. So `not connected` in `status` is no fault when nothing waits. The next message connects again.

```text
$ cq-bridge status
running   pid 4120, cq-bridge 0.1.0, since 2026-12-31T08:00:11Z
listening 192.168.1.10 port 47810
rules     valid, 2 changes wait for cq-bridge accept
mac       connected, X25519MLKEM768, last contact 12 seconds ago, clock +1 s, waiting 0, unclear 0, hold no
```

- **A message from another computer** is stored once in the inbox of the local session that the rules name, from the alias of its sender. `bridge/receipts/` has a record of each, so that the same message is never stored again, also after a crash ([section 8](../../docs/BRIDGE.md#8-receiving-the-receipt-record)).
- **A message to another computer** goes from `bridge/outbox/` to `bridge/sent/` when its receipt is there ([section 7](../../docs/BRIDGE.md#7-sending-the-outbox-entry)). `cq list --outgoing` shows it. While the other computer is off, over a limit or paused, it waits, for 24 hours if the rules do not say otherwise. When it was not delivered, or nobody knows, the sender gets a message from `cq-bridge`.
- **The answer to a task** goes back to the session that sent the task, and needs a rule for `result` on both computers. A result that fits no task, or comes after another answer, is not delivered. It goes to `bridge/held/`, and the sender gets a message from `cq-bridge`. `cq remote show` shows it ([section 9.2](../../docs/BRIDGE.md#92-accepting-a-result)).
- **A command from another computer** (`cq remote ask` there) pauses or resumes this queue, or stops or wakes a session, when a control rule on both computers allows it. It changes only the hold or the stop flag of that computer, never `PAUSE` or a sleep that was set here. `cq list` shows both. `cq remote lift` ends a hold and `cq wake` a stop, also when no bridge runs ([section 11](../../docs/BRIDGE.md#11-control-commands)).
- **Old records** are removed after 30 days. When a clock jumped, `status` shows a line `pruned`: then the bridge cannot tell whether an older message was here, and answers `unclear`.
- **The log** is `bridge/bridge.log` in the queue root: one line for each connection, message, refusal and change of the rules. At 1 MiB it becomes `bridge.log.old` ([section 15.1](../../docs/BRIDGE.md#151-log)).
- **The state** is `bridge/state.json`, for `status`. It is replaced on every change and every 10 seconds ([section 15.2](../../docs/BRIDGE.md#152-state-of-the-running-bridge)).
- **Something is wrong with the rules, a key or the queue root.** Then nothing is in force and every connection ends, but the bridge goes on. `status` says why. It continues by itself after the repair.
- **`A removal is not saved yet`.** Something was taken out of `bridge.toml`, and the disk refused the write. Do not restart the bridge until `status` does not say that any more.
- **Another queue root** counts only after a restart of `run`.
- **Its terminal** must stay open. On macOS and Linux, `nohup` does not change that, because the bridge handles SIGHUP as a stop signal. Use `tmux`, for example.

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
- `src/net.rs` is the network part ([section 5](../../docs/BRIDGE.md#5-network-and-tls)): `listen.rs` and `dial.rs` make the connections, `tls.rs` has the TLS settings, `limits.rs` the limits before login, and `socket.rs` the time limits. `src/net/tls/tests.rs` does handshakes in memory. `src/net/tests/` connects over 127.0.0.1, with ports that the system chooses, short times, and peers that break the rules.
- `src/run.rs` is `run`: it looks at the rules files once a second and tells the network part what is in force. `src/log.rs`, `src/state.rs` and `src/sweep.rs` are the log, `state.json` and the clean-up of temporary files. `src/status.rs` is `status`. The tests of `run.rs` call one look after the other, also with writes that fail.
- `src/receive.rs` takes the messages: each step of [section 8.1](../../docs/BRIDGE.md#81-steps-for-a-message) under the rules lock and the lock of the other computer. `src/receive/results.rs` finds the task that a result answers, `src/receive/recovery.rs` finishes what a crash has left, `src/receive/limits.rs` counts, and `src/prune.rs` removes old records. The tests end these after each durable step and cut the power on a pretend disk.
- `src/send.rs` sends what is in the outbox: each step of [section 7.3](../../docs/BRIDGE.md#73-one-attempt-and-one-query). `src/send/notice.rs` tells the session what was not delivered. Their tests use the real receiver with a second queue, without a network, and a clock that they set.
- `tests/run.rs` starts two real programs that connect over 127.0.0.1, passes messages between them, changes their rules, and ends them as the owner does, or kills them in the middle. It also sends a message with a small dialler of its own (`tests/dialler/`), which is written from the specification. It ends every program that it started, also when a test fails, and on Windows also when somebody kills the test.
- `tests/dependencies.rs` checks what is really built: `cq` has only the crates of a fixed list, and none is for TLS or the network. A new dependency of `cq` fails this test until you add it to the list. `cq-bridge` itself has a list too. It also checks that there are only the agreed features in `rustls` and `rcgen`.

`rcgen` makes the certificates, `rustls` does TLS and `socket2` opens the sockets. The first two need a C compiler, as `cq` does, and no NASM.

The tests use the feature `faults` of `cq`, which does not build without debug assertions. So `cargo test --release` does not work for this crate.
