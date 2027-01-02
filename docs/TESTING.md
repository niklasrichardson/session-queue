# Test status

What has been tested live, and what has not. Open test work is tracked in the [GitHub issues](https://github.com/niklasrichardson/session-queue/issues?q=is%3Aissue+is%3Aopen+label%3Atesting). Back to the [README](../README.md).

## Not verified

These were not tested by `cargo test`, or not yet tested live:

- Most live use on macOS. See [macOS, 29 October 2026](#macos-29-october-2026) for what was checked.
- The exact cause of the 4 early watcher exits seen on 24 Oct 2026. They were not reproduced (40 runs of the Monitor's command form, 10 at a time, and 4 runs under the Monitor tool). Removing the parent check removes the only silent exit path that fits; a watcher that still ends early now prints its reason to stderr.
- That an orphaned watcher (one whose Monitor was killed) never delays work. It keeps the lock until `--max-seconds`; the new Monitor's `cq watch` exits 5 and the session re-arms with `--takeover`. In a test on 24 Oct 2026, stopping a Monitor with TaskStop killed the whole process tree, `cq.exe` included.
- Remote Control.
- The Claude Code CLI beyond one bounded run ([Claude Code CLI with nobody typing](#claude-code-cli-with-nobody-typing-on-windows-29-october-2026)). Other live tests used the desktop app's Code tab.
- The rejoin hook after a compaction or a resume. It was tested live after `/clear` only.

Tested live in the desktop app on Windows: re-arming after each 30-minute watcher exit (hundreds of re-arms across 10 sessions), the rejoin hook after `/clear`, replies, rejections and multi-hop forwarding.

## cq-bridge doctor on Windows, 2 January 2027

Slice 14 of [#157](https://github.com/niklasrichardson/session-queue/issues/157): `cq-bridge doctor` tests the whole setup of the bridge and changes nothing ([BRIDGE.md 13](BRIDGE.md#13-doctor)).

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (1708 tests passed with cq-top and cq-bridge, 0 failed, 1 ignored). Clippy for all targets and the library tests also ran with `--features faults`, as in CI. The tests of `doctor`, also those with real programs, ran five times in a row without a failure.

- `tools/cq-bridge/src/doctor/tests.rs`: the checks of the settings folder, the key, the rules, the addresses, the queue, `cq` and its watchers, and of what waits for a person, each with OK and with its problems. With the bridge stopped, and with the state file of a running one that is fresh, old or damaged. Every file in the settings folder and the queue has the same content before and after.
- `doctor/network/tests.rs`: each way in which a connection fails, with its check and its fix; clocks that differ by more than 60 seconds and by more than an hour; two addresses of which one works; many silent computers in the time of one.
- `doctor/firewall/tests.rs`: the firewall rules of Windows and the answers of the macOS firewall, as pretend text. The kind of the network is pretended too. One test reads the real firewall and the real networks of the computer that runs it, and accepts each result. By hand on Windows 11, the kind that it read (Public) was the same as that of `Get-NetConnectionProfile`.
- `tests/doctor/mod.rs` (9 tests) has two real `cq-bridge` setups in temporary folders on 127.0.0.1: a healthy pair, another key, a computer that does not accept this one or not its address, a closed port, a port that accepts and says nothing, another program at the port, and a port that is taken here. A test connection replaces no connection of a running bridge, and the log there calls it a test. All files of the computer that runs `doctor` are the same before and after.
- `src/remote/trouble.rs` and `src/private.rs` have tests for what needs a person in `bridge/`, and for who can change a file. `src/platform.rs` has them for the kind of a volume.

Seven faults were put in, one after the other, and each time at least one test failed: a write in the settings folder, a test connection that is not marked as one, a group policy that is left out, another limit for the clock, "accepted" said too early, an old watcher that is not seen, and the wrong result for two addresses. Eight more went into the later fixes, mainly of the firewall part: an address that is not known, a condition that is not known next to a good rule, the kind of the network left out or not known, rules that are only prepared, a blocking rule that other programs need, a path that is not quoted, and computers that are tested one after the other. Each was found too.

Not verified:

- **macOS and Linux: the code was not compiled or run there locally.** The tests run in CI.
- **Two real computers,** with a network and a firewall between them. Clocks that differ were tested with a clock that the test sets.
- **The macOS firewall.** The answers of `socketfilterfw` in the tests were not taken from a Mac, and nobody has tried whether it answers without admin rights.
- **A Windows firewall with a rule for the bridge, a group policy or a firewall of another maker.** No test changes the firewall. The texts of the rules are in the form that the registry of one computer has.
- **The firewall commands that `doctor` prints.** Nobody has run them.
- **A queue root on a real network volume.** The tests have a local folder, and the numbers of the Linux file systems.

## Control commands through cq-bridge on Windows, 2 January 2027

Slice 13 of [#157](https://github.com/niklasrichardson/session-queue/issues/157): `cq remote ask` pauses or resumes the queue of another computer, or stops or wakes one of its sessions, when a control rule on both computers allows it.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (1636 tests passed with cq-top and cq-bridge, 0 failed, 1 ignored). Clippy for all targets and the library tests also ran with `--features faults`, as in CI. The 17 tests with real programs ran five times in a row without a failure.

- `receive/tests/control.rs` (27 tests): each line of the tables in [BRIDGE.md 11.3](BRIDGE.md#113-pause-resume-stop) and [11.4](BRIDGE.md#114-wake), and each reason to refuse: no rule, a removed rule, another command, another target, too old, too early, over the limit, a full disk. Each command twice, also after a restart. An end after each step, with a power cut on the pretend disk, and somebody here who does the opposite before the command comes again. Each write that fails or may not last. `stop` and `wake` next to a local `cq sleep` in every order. A computer that was added again. A damaged hold or flag, and a folder in its place. A look at a flag that fails once. What the owner settles. Two computers and the owner at the same time in threads.
- `send/tests/control.rs` (18 tests): commands go before messages and turns and through a pause here, in their own order; the two kinds of `later`; a command without a rule, for an earlier registration, or older than 10 minutes; an end after each step of the sender; a file in the outbox that cannot be read, also for good and with a time in the future; a command that expires while the files are read.
- `src/remote/tests.rs` and `src/remote/clean/tests.rs` have 7 new tests for the lock of the holds, for a hold that is written again or changed meanwhile, and for `cq remote lift` with an alias list or a history that is damaged, cannot be read or has another format.
- `src/remote/control.rs` has 3 new tests for the order of commands: two in one second, one after the clock was set back, and one next to an entry that cannot be read.
- `tests/run.rs` has 4 new tests with two real programs over 127.0.0.1. Each computer pauses, stops, resumes and wakes the other one, next to a `PAUSE` and a sleep of the owner there. The receiver ends at three steps and the sender at three. And both are killed in turn while twelve commands are on their way: each one is `applied`, or `unclear` with `crash`.

Each of 58 checks and steps was taken out or changed once, and each time at least one test failed (for one of these only after a better test).

Three reviews found faults that are repaired here, each with a test: the order of commands from the same second, `cq remote lift` with two faults at once, files that held up commands without an end or too short, and an old time for the last check before a command goes.

A look at a file while another program removes it, in a loop for 10 seconds on NTFS: 112 of 8860 looks gave "access denied", none of them after the removal had returned. So `wake` looks a second time.

The tests with two programs found a fault in a repair of this slice. After a break, the sender could wait 5 minutes although the request that had failed before had its answer by then. It is repaired and has a test.

Not verified:

- **macOS and Linux: the code was not compiled or run there locally.** The tests run in CI.
- **Two computers,** and a session that is really stopped or woken. The tests look at the flag and the hold. They ask through the functions of the library, not with the built `cq`. So a `wake` while a real watcher is still ending ([BRIDGE.md 11.4](BRIDGE.md#114-wake)) was not seen either.
- **A file whose time cannot be read.** The tests use a missing file and a time in the future, which take the same way.
- **The 10 minutes, the hour and the limit of 30 an hour in real time.** The tests set the clock.
- **A disk that is really full, and a real power cut.**

## Results through cq-bridge on Windows, 2 January 2027

Slice 12 of [#157](https://github.com/niklasrichardson/session-queue/issues/157): the answer of `cq done --reply` or `--reject` to a task from another computer goes back to the session that sent the task, once. Control commands do not cross yet.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (1577 tests passed with cq-top and cq-bridge, 0 failed, 1 ignored). Clippy for all targets and the library tests also ran with `--features faults`, as in CI. The tests of results ran 10 times in a row, and the 13 tests with real programs 5 times, without a failure.

- `receive/tests/results.rs` (28 tests): each line of the table in [BRIDGE.md 9.2](BRIDGE.md#92-accepting-a-result), and which one counts when several apply; a rule that goes between the task and the result; the same result twice and a second one; a hostile result; damaged and unreadable files; folders that lead elsewhere; the limit of 100 held results. An end after each durable step, with a power cut on the pretend disk, then a retry or another result. A write of the note that fails or may not last. A lost result that the owner settles with the function behind `cq remote settle`. Another result in `held/` with the same transfer ID, through a retry and a restart. A result that cannot be finished, while the other kinds of message go on.
- `receive/tests/recovering.rs`: the rows of the recovery table for results, also with an end after each step of the recovery itself.
- `send/tests/results.rs` (9 tests): an end after each step of the sender; the rule for results; a receipt that comes after the result of its task; a full store for held results, which stops no other message, also after a restart; every other `later`, which stops all; and the turn of a result that had to wait. `send/tests.rs` now has the result in each row of the table of states, and each outcome and code for a result too.
- `tests/run.rs` has 3 new tests with two real programs over 127.0.0.1. Tasks go both ways, the functions behind `cq claim` and `cq done` answer them with a reply and with a rejection, and each answer arrives once. Either bridge ends at four steps in all. And both bridges are killed twice while twelve answers are on their way.

Each of 22 checks and steps was taken out or changed once, and for 21 of them at least one test failed (for one of these only after a better test). Among them: the registration, the sender, the state and the age of the task; the entry in `sent/` before the one in `outbox/`; the record that decides about an unclear note; the state that the owner settled; the note that is made durable; the move to `sent/`; the rule for a result; and what a `storage-full` holds up. For one, no test failed: a note that is not unclear never becomes unclear, and recovery does not try that, because such a note already proves the publication.

Three reviewers then found faults, which have 8 new tests. The main one: another result that was already in `held/` under the same transfer ID counted as proof that the new one was held, and the text of the new one was deleted. Now the file must be the message of the record. 17 changes to the repairs were tried, and for 16 of them at least one test failed. The other one only saves a second look at the outbox when nothing was ready in the first. One of the new tests, for a file that another program has open, runs only on Windows.

Not verified:

- **macOS and Linux: the code was not compiled or run there locally.** The tests run in CI.
- **Two computers,** and a session that claims and answers with the built `cq`. The tests call the functions of the library.
- **A result for a task that is 14 days old, in real time.** The tests set the clock.
- **A disk that is really full, and a real power cut.**

## The sender of cq-bridge on Windows, 2 January 2027

Slice 11 of [#157](https://github.com/niklasrichardson/session-queue/issues/157): what `cq send` puts into the outbox goes to the other bridge, with attempts, receipts, queries, expiry and notices. So the first `info` and `task` messages pass between two queues. Both are test queues on one computer. Results and control commands did not cross yet.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (1531 tests passed with cq-top and cq-bridge, 0 failed, 1 ignored). Clippy for all targets and the library tests also ran with `--features faults`, as in CI. After the last repair, the 10 tests with real programs ran ten times, and the tests of the sender, the requests and `run` ten times. All passed.

- `send/tests.rs` (2 tests): each row of the table of states, and each outcome and code of [BRIDGE.md 6.5](BRIDGE.md#65-receipt-outcomes-and-codes).
- `send/tests/delivery.rs` (24 tests) uses the real receiver with a second queue, without a network, and a clock that the test sets: an end after each durable step, with a power cut on the pretend disk; a lost receipt, then another attempt or a query; a receipt that comes after the expiry; a query once an hour for 30 days; a clock that jumps both ways; a pause on either side; a receiver with a low limit, which gets all messages over several simulated hours without one early attempt; a `later` that outlives its entry, also after a restart; and a message that never gets an answer and holds up no other.
- `send/tests/shared.rs` (28 tests): what the owner and `cq` change meanwhile. A rule or a computer that goes, also with a removal that is not saved; `cq remote settle` and `clean` before, during and after a request, and at the same time in threads; each step waits while `cq` has the computer lock; two copies of an entry; files that cannot be read; several computers; a long wait for the lock, by the clock too; a lock that never comes; and how much of `sent/` is read and listed.
- `send/tests/notices.rs` (9 tests): who gets a notice, with what text, once, also after an end at each step, a write that fails, a limit or a pause. It never has the body of the message.
- `net/tests/asking.rs` (8 tests): the order of requests on a real connection, no answer, a wrong answer, the waits before the next dial, the 5 minutes, the computer lock, and the `close` that is read after a write that was given up.
- `run/tests.rs` has 3 new tests: nobody is dialled without an entry, what waits at the start is sent, and old entries in `sent/` are deleted.
- `tests/run.rs` has 4 new tests with two real programs over 127.0.0.1. An `info` and a `task` pass in both directions. The sender ends after each of three steps, and the receiver after each of two. Each side is killed while ten messages go its way. Each message is in the other inbox once.

A full run found one fault. A test with two programs failed, because the sender waited up to 300 seconds after two starts of the receiver, although a request had been answered in between. Now one answer on a connection makes the next wait short again, and a test for that failed without the repair.

A review of the sender by three reviewers then found faults too. A new state of an entry got no notice when the note about the old notice had failed. A `later` ended with its entry. The clock was read before a wait for a lock. And one message without an answer held up all others for up to a day. Each repair has a test that failed when the repair was taken out (23 changes, all caught in the end, 3 of them only after a new or better test).

**The look of each second, with many entries.** Measured with a debug build on one computer, before and after the review. There were 200 entries for one computer in `outbox/`, and 7,000 finished ones in `sent/`:

| Step | Before | After |
| --- | --- | --- |
| A look when nothing has changed | 113 ms | 95 ms |
| 50 requests | 6.8 s | 2.7 s |
| A look when 150 entries have expired | Stopped when it had taken over a minute, with one lock for all of it | 2.5 s, with one lock for each entry |
| The first look after a start | 3.1 s | 3.8 s |

Without finished entries, the third step took 21.6 s before and 2.0 s after.

**CPU time when idle.** A release build of `cq-bridge run` used 0.4 to 0.6 % of one core in 30 seconds: with a connection and nothing to send, with 5 messages that wait because of `PAUSE` here or there, and with 5 for a computer that does not answer. With 505 entries for such a computer it used 11 %, because it reads each of them every second. The limit for one computer is 200. No thread runs in a loop without a wait.

**Slow tests.** 94 of the 581 tests in the `cq-bridge` program take more than 10 seconds in a full run, because many run at once. 6 take more than a minute, and the slowest takes 91 seconds. Alone, the seven that were measured take 2 to 44 seconds. They repeat a whole set-up with real files for each step at which a program can end, some in up to 8 threads, or they fill the history up to its 4 MiB. Most of their time is file work of the system. None of the slowest ten is about the sender.

A late review of code from before found three faults. Each repair has a test that failed without it. A login that got the computer lock too late replaced the good connection. Recovery published a staged message with a changed text. And `status` showed the state of a bridge that had ended, when a new one could not remove it.

Each of 44 checks and steps of the sender was taken out or changed once, and for 42 of them at least one test failed (for six of these only after a new or better test; one of the six, the computer lock before an attempt, only when its test ran alone). Among them: `tried` on the disk before the message goes; no sending after a failed write; the 2 seconds after a `retry_after`; the digest in the receipt; the first final state; the rule, the registration, the live check and the expiry at each attempt; the order; and the notice after the state and before `noticed`.

For two, no test failed. An answer `unknown` to a message, and not to a query, is refused before that step. And the entry in `sent/` is made durable before the copy in `outbox/` goes, but on the pretend disk of Windows the removal makes it durable too.

Not verified:

- **macOS and Linux: the code was not compiled or run there locally.** The tests run in CI.
- **Two computers.** Everything ran on one, so with one clock.
- **An entry that cannot be a frame.** `cq` writes none, and a file like that cannot be read. The test marks an entry as such by hand. It shows that the others go on, and not the line in the log.
- **Real time.** The 30 days, the hourly limit and the expiry were tested with a clock that the test sets.

## The receiver of cq-bridge on Windows, 1 January 2027

Slice 10 of [#157](https://github.com/niklasrichardson/session-queue/issues/157): a message from another computer is stored once and gets a receipt, with queries, recovery and the removal of old records. `cq-bridge` sends nothing yet, so the tests are the other side.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (1449 tests passed with cq-top and cq-bridge, 0 failed, 1 ignored). Clippy for all targets and the library tests also ran with `--features faults`, as in CI. The 86 tests of the receiver, the pruning, the requests and `status` ran 15 times in a row, and the 6 tests with real programs 15 times, without a failure.

- `receive/tests/steps.rs` (31 tests) calls the steps of [BRIDGE.md 8.1](BRIDGE.md#81-steps-for-a-message) without a network: the message file, the record and the receipt; the same message again, twice at once and after a restart; a changed digest, an ID of another computer, and a computer with a new name; rules that go before the loop has seen it, also with a removal that is not saved; a connection that is not the live one; a pause, a hold, a full disk, the limits of the computer and those of `cq`, with one line an hour in the log for a computer that is over a limit; a computer lock that cannot be had; damaged records, and folders that lead elsewhere. No subject, body or unchecked name is in the log.
- `receive/tests/power.rs` (10 tests): an end after each durable step, with a power cut on the pretend disk, then a retry or a query; a write that fails at each place; a move that fails or may not last; a message that a session has taken; a rule that goes between two attempts; an ID that is taken, and 20 in a row.
- `receive/tests/recovering.rs` (8 tests): each row of the recovery table but those for results, also with an end after each step of the recovery itself.
- `receive/limits.rs` (7 tests): the blocks of 5 minutes, also when the clock goes back. A sender that waits exactly as long as `retry_after` says gets each message through, with limits of 1, 2, 10 and 120 messages and for the bytes. A sender that does not wait gets nothing through.
- `prune/tests.rs` (12 tests): 30 days, `unclear` records, clocks that jump, a time that cannot be read or written, an end after each step, a stop during the look for old records, and the pause in which the rules lock is free.
- `net/tests/requests.rs` (4 tests): the answer on a real connection, the computer lock while a connection becomes the live one, also when it cannot be had, and a request on a connection that was replaced.
- `run/tests.rs` has 5 new tests: a start finishes what was left and removes old records, nothing is in force before that, also when the key goes and comes back during a look, a pruning thread that did not start is tried again, a removal that only a request saw is saved, and a state that cannot be removed has one line in the log. `status/tests.rs` has 1 new test, for the line `pruned`.
- `tests/run.rs` has 2 new tests. They start the real program, and a dialler that is written from the specification, without the code of `cq-bridge`, sends a task over 127.0.0.1. The function behind `cq claim` takes it from the inbox. The second test ends the program after the prepared record, and the next start puts the message in the queue once.

Each of 72 checks and steps was taken out or changed once, and for 69 of them at least one test failed (for seven of these only after a new or better test). Among them: the recovery before the lookup; the digest, the kind and the registration of a record; the saved time of pruning; the live check; the rules lock, the computer lock and a removal that is not saved; the rule, the time, the pause and each limit; no session IDs of this program in the message; the order of the staging file, the prepared record, the move and the final record; each file that is made durable before something relies on it; the look in the queue before `staging/`; the 13 days; and the order of `replay.json` and the deletes.

For three, no test failed. The record is read before `replay.json`, which cannot matter while pruning holds the rules lock too. The staging file goes before the prepared record, and the recovery finishes also the other order. And the recovery makes the folders of a computer durable, which does nothing on Windows.

Not verified:

- **macOS and Linux: the code was not compiled or run there locally.** The free space of a disk has its own code for these systems. The tests run in CI.
- **Two computers.** Everything ran on one.
- **A disk that is really full, and a real power cut.** The tests give the free space, and the power cut is that of the pretend disk.
- The real day between two removals of old records, and a system that gives no thread for them.
- **Who gets the rules lock on macOS and Linux** while many old records go. The test only shows that the lock is free in the pause.
- Commands from another computer. They are refused until slice 13. Results came with slice 12, above.

## The running bridge on Windows, 1 January 2027

Slice 9b of [#157](https://github.com/niklasrichardson/session-queue/issues/157): `cq-bridge run` and `cq-bridge status`, the log, `state.json`, the rules read again, and the clean-up of temporary files. No message is passed yet.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (1366 tests passed with cq-top and cq-bridge, 0 failed, 1 ignored). Clippy for all targets and the library tests also ran with `--features faults`, as in CI. After the review, the 119 network tests ran 15 times in a row, the 4 tests with real programs 10 times, and the 40 tests of `run` and `status` 8 times, without a failure.

- `tests/run.rs` (4 tests) starts the real program. Two bridges with two settings folders and two queues connect over 127.0.0.1 in both directions, and `status` shows it on both sides. A second `run` exits 5. A computer that is taken out of `bridge.toml` by hand is cut off. Ctrl+Break ends a bridge with exit 0, and the other side logs `stopping`. After a new start, and after a start that follows a kill, the two are connected again, by the state of the new process. On Windows, the bridges end also when somebody kills the test program: this was tried by hand, and without the job object two bridges were left. Before the first `accept`, `run` makes no `bridge/` folder. A log that cannot be written is said once.
- `run/tests.rs` (30 tests) calls one look after the other. After each of these, nothing is in force until it is repaired: a broken `bridge.toml`, a lost or damaged accepted copy, one that the queue does not follow, another queue root, a root that is away, a key that is damaged or that others can read, a folder that fails, and a removal that cannot be saved. A removal by hand counts at the next look, and the line that comes back counts only after `accept`. A new key and a new port are used at once. Without a change, no file is written, also while the key is away. Another key with the same time and size is noticed, and so is a session in the place of an unused inbox. Before the restart for another queue root, a removal is saved and nothing is written in either root. The state of an earlier bridge goes at the start. Writes that fail are in the tests too, for the accepted copy, `names.json` and `state.json`.
- `status/tests.rs` (10 tests): no bridge, a lock that is held for a moment, a queue root that is not valid text, a state without its bridge, a state that is missing, broken or old, texts with control characters, and a bridge in the queue root of `cq`.
- `update/tests.rs` has 6 new tests for a removal that is not saved yet.
- `log.rs`, `state.rs` and `sweep.rs` (7 tests, one of them only for macOS and Linux): the change to `bridge.log.old` at 1 MiB, a log that cannot be written, the format of the state, and which temporary files go. The library has tests for the short wait for `bridge.lock` and for the counts of a computer.

Two faults of the connection were found in a review of slice 9a and are repaired here, each with a test in `net/socket.rs` that failed before. An end that came while a read or a write waited did not count for that read or write. And the time of a frame that begins in the record of the one before it ran from the last part of that record, not from its first byte.

Each of these checks was taken out once, and at least one test failed each time (for the three marked "new" only after a new or better test): an unsaved removal that only `accept` cancels, that is saved with a broken `bridge.toml`, and that is kept when the lock cannot be taken (new); the next try after a failed write; no save while the root is away or is another one; the look at the key files; the identity only for a new key; the first dial; no rules for the network part when nothing is in force; the one line for a state (new) and for a log (new) that cannot be written; the 10 seconds of the state; the looks of `status` at the lock; control characters; the age of a temporary file.

The review of the slice found eight faults, and each repair has a test that failed without it, but for one that is now a written limit ([BRIDGE.md 2.5](BRIDGE.md#25-the-accepted-copy-and-what-is-in-force)): an addition by `accept` cancels a whole removal that is not saved yet.

Not verified:

- **macOS and Linux: the code was not compiled or run there locally.** One test of the clean-up (a link) and the stop signal in `tests/run.rs` are only for these systems. The tests run in CI.
- **Two computers.** Both programs ran on one.
- **A real `accept` before `run`.** It needs a terminal, so the tests write the accepted copy themselves.
- A console window that closes, a logoff and a shutdown.
- A computer that sleeps, and an address that goes away, such as that of a VPN.
- The real 10 seconds, 1 hour and 5 minutes. The tests move the time of the last write or clean-up instead, and no test waits for the idle close.

## The connection of cq-bridge on Windows, 1 January 2027

Slice 9a of [#157](https://github.com/niklasrichardson/session-queue/issues/157): the network part in `tools/cq-bridge/src/net/`. No command started it yet, so the tests call it.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (1307 tests passed with cq-top and cq-bridge, 0 failed, 1 ignored, after the last fixes of this slice). Clippy for all targets and the library tests also ran with `--features faults`, as in CI. The 117 tests of the network part take about 4 seconds. They ran 20 times in a row, and 30 times with 6 runs at once, without a failure. Before the last fixes, with 24 runs at once, tests failed with error 10048 after some hundred runs, because Windows then had no free port left (about 50,000 closed connections in `TIME_WAIT`).

All of them connect over 127.0.0.1 with ports that the system chooses, or in memory. The waits are shorter than the real ones.

- `net/tests/login.rs` (36 tests), the listener. Refused: a certificate that is not in the rules, none, one from another address, only classic groups, a TLS 1.2 client, no protocol name, other bytes in place of TLS, another protocol number, a frame before the `hello`, a second `hello`, and a frame that is too large or broken. An old date is accepted. Both sides with the same wrong group, a computer from the address of another one (before its `hello`), and more than 64 KiB before the `hello` are refused. A peer that says nothing, or sends one byte after the other, before the login or inside a TLS record, is closed when the time is over, also when a part of the record came with the one before it. A peer that asks and never reads the answers ends with the test time, or when its computer is removed. A peer may leave at each step. The third connection of one address at a time and the 21st in a minute are refused, and 221 refusals make two lines. A new connection replaces the one before it, also when many come at once. A test connection replaces nothing, and has its own limits. A request gets no answer, and neither does a `ping` on a connection that is not the live one.
- `net/tests/dialling.rs` (23 tests), the dialler: both directions at once, a listener with another certificate or only classic groups, one that does not accept our certificate, one that says nothing before or after the handshake, one with a wrong `hello`, and one that does not answer a `ping`. The certificate of another computer in the rules is refused. Each wait, the next address, the own address, pings and the idle close. The same rules again end no wait. When the rules change or go in the middle of an attempt, no other address is dialled, nothing is said on a connection that comes too late, and a new own key opens the connection again.
- `net/tests/listening.rs` (12 tests): only the addresses in the rules are open, a taken port is tried again, and no other program can share it. A connection ends with the right reason when the computer, its fingerprint, its address, all rules, the own address or the own key go, also in the middle of a login. A new port closes the listener and not the connection. Everything ends when the network part stops. A panic gives its place back, and the listener goes on.
- `net/tests/live.rs` (1 test): the live check with each thing that can change, for both directions and both purposes. Also an address whose interface is gone.
- `net/tls/tests.rs` (15 tests): the handshake tests of slice 5 (from `tests/handshake.rs`), now with the settings of the program, and that the private key is in no debug output. A dialler that offers a ticket gets a full handshake and no new ticket.
- `net/listen.rs` (3 tests, and one more on Linux): a listener that cannot take a connection keeps the ones that wait, and gets a new socket when it fails again. A login whose thread starts after the rules went or the own key changed ends at once. On Linux, which errors are about one connection only.
- `net/session.rs` (4 tests): after the end of a connection, no frame and no last part of the handshake is sent, but the `close` is. The time of a frame that begins in one record with the frame before it, when the answer to that one comes late. Whole frames are not `slow`, however late this side reads them.
- `net/limits.rs`, `net/socket.rs` and `net/dial.rs` (23 tests) have tests of the limits with the real values, without waiting: 8 connections in total, 20 and 16 a minute, the lines for the log, 64 KiB, and the waits of the dialler.

These tests found one real fault on Windows: a read with a time-out fails with error 997 when bytes arrive at that moment, and that ended a good connection. The program now waits with `WSAPoll`.

The reviews of the slice found more, and each has a test that failed before the repair: an attempt went on with old rules; a connection was not opened again after a change of the own key; an answer could hold a test connection for 20 seconds; a write did not end when its computer was removed; the time for a frame did not run when its first bytes came with the record before it. When a peer had sent its end and did not read, a write that waited for half a second asked the system 170,656 times. Now it ends at once.

The last reviews found four more faults, and each of the first three has a test that failed without the repair: a socket with room still took a `hello` or a part of the handshake after the rules were gone; the time for a frame began too late when its start was in one record with the frame before it; a login that was accepted just before the rules went did its whole handshake with them; and a lost interface counted as a removed address.

The test of a write that waits for room failed in CI on macOS: a write worked there after the send buffer had been full. The test was wrong, not the program. It now writes on until the error, and counts only the looks without a write. Without the repair it still fails on Windows, with 27,361,138 looks in one minute.

For 15 checks, the check was taken out once in a copy, and at least one test failed each time: the group after the handshake, the waits after the same rules, 64 KiB before the `hello`, four parts of the live check, the one computer that a dialler accepts, the address before the `hello`, no resumption, one certificate only, the socket and the pause of a listener that fails, nothing said on a late connection, and the time for a frame.

Not verified:

- **macOS and Linux: the code was not compiled or run there locally.** The tests run in CI.
- **Two computers, and two real programs.** Everything ran in one process.
- **The changed test on macOS, and the errors of `accept` on Linux.** No test makes the system give such an error.
- IPv6, also with a link-local address. The tests use 127.0.0.1 only.
- An own address that goes away while the bridge listens on it, such as that of a VPN, and a computer that sleeps.
- The real times: no test waits 10 seconds or 5 minutes.

## Fixes in the names and keys of the bridge on Windows, 1 January 2027

Fixes for six findings of a review of slices 6 and 7a of [#157](https://github.com/niklasrichardson/session-queue/issues/157). Each finding was shown by a test that failed before the fix, except the end of a folder listing on macOS and Linux (see below). Then came fixes for the findings of the review of these fixes.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (1195 tests passed with cq-top and cq-bridge, 0 failed, 1 ignored, after the merge with slice 7b). Clippy for all targets and the library tests also ran with `--features faults`, as in CI.

- `tools/cq-bridge/src/aliases/tests/first_use.rs` (9 tests): a rule gives a name to a remote session at the moment when `send`, `claim`, `requeue`, `done`, `watch` or `dispatch` makes the first folder of this name. Before the first use of the bridge and after it, in both orders, and with an update that holds the lock. One of the two gets the name, never both. A name in use takes no lock. An answer of `cq done` to a new name takes the locks in order.
- `src/bridge/names.rs`: a queue without the bridge gets no lock file for a new name. A new name gets no inbox when the list becomes unreadable at that moment. The names of a damaged history stay reserved, also names in a part that is no JSON, and so do those of a history next to a list of another format.
- `src/bridge/tests.rs`, `tools/cq-bridge/src/aliases/tests.rs` and `tools/cq-bridge/src/accepted.rs`: a list, a history or an accepted copy that would be too large to read again is not written, and nothing changes. A full list is made again from the history.
- `src/exchange.rs` and `tools/cq-bridge/src/keys.rs`: an error in the middle of a folder listing is an error, tested with a pretend folder. A file whose name is not valid Unicode is never taken for another one, and `key protect` exits 5 for it. A failed `key use` without a next key does not call the old key the new one.
- An empty inbox that a stopped command leaves (`first_use.rs`): after a crash of each of the six commands, the rules are still valid and the next update removes the inbox. One with anything in it, or of a name that is in use, stays.
- A history that is empty, cannot be read, or is held open by another program (Windows only): a name that is not in use is refused, as a new local name, as a recipient and as a sender. An empty inbox alone does not count as use. Names in use go on, and an answer to a remote task waits until the file can be read.
- A full history (`src/bridge/history.rs`, `src/remote/clean/tests.rs`, `tools/cq-bridge/src/aliases/tests.rs`, `tools/cq-bridge/src/accept/tests.rs`): a removal by hand, by a command and with a broken `bridge.toml`, `cq remote clean`, and a move to a new queue root all end. The move also after new sessions were accepted that did not fit, in the way that the error names. No name is freed, and a new name is refused before it uses the room for removals. What was removed stays out when the list is then lost, damaged or an older one. The removal by hand also with an end after each durable step, and a power cut on the pretend disk.

Not verified:

- **macOS and Linux: the code was not compiled or run there locally.** The Rust target for Linux could not be downloaded. That includes the new reading of `errno` after `readdir`. The tests run in CI.
- A real read error in the middle of a folder.
- Two real programs at once. The tests use threads, each with its own locks.
- A `cq` of an older version next to a bridge. It does not take the lock for a new name.

## Commands that change the rules of cq-bridge, and accept, on Windows, 1 January 2027

Slice 7b of [#157](https://github.com/niklasrichardson/session-queue/issues/157): `computer`, `session`, `allow`, `deny`, `listen`, `set` and `accept`. There is no network code yet.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (1159 tests passed with cq-top and cq-bridge, 0 failed, 1 ignored). Clippy for all targets and the library tests also ran with `--features faults`, as in CI.

- `tools/cq-bridge/src/change/tests.rs` (27 tests). **Nothing widens without `accept`:** 8 series of 40 steps mix every form of every command with edits by hand and a broken file, in an order that looks random and is the same in each run. After each step, nothing wider than before is in force or in the alias list. With one line of the overlap taken out on purpose, this test failed, as it should. Also: what is removed and added again waits; each setting, lower and higher; a removal touches only what it names; each refusal changes nothing; an editor that saves in the middle; an end after each durable step, with a power cut on the pretend disk; each write that fails, and a second run that finishes; every removal with a broken `bridge.toml`, also of a name that is not registered, and with `cq remote clean` in the middle; a removal that `cq` does not know of, twice; a damaged accepted copy; an own key that is not valid; a `bridge.toml` that is a link; a write that fails after another removal was saved, also when the file cannot be read; each repair in the output; four commands at once.
- `tools/cq-bridge/src/accept/tests.rs` (29 tests), with a terminal that the tests make themselves: the whole text that the owner reads; every wrong answer; no terminal; two new fingerprints; a file that changes while the owner reads; text that tries to hide or reorder something; a take-over, which shows everything, also with an old copy in the old queue root; a start from an empty copy; a new queue root, also when the old one is gone, is the same folder under another name, follows another copy, has lost its list, or changes right before `accept` locks it; a second `accept` after a move that ended early; an end after each durable step; each write that fails; a removal and `cq remote clean` at the same time.
- `tools/cq-bridge/src/edit.rs` (11 tests): comments, blank lines and order stay, for each kind of change.
- `tools/cq-bridge/src/update/tests.rs`: a removal that was saved without a comparison, and an old accepted copy that cannot catch up that way.
- `tools/cq-bridge/tests/cli.rs`: the real program with temporary folders. `accept` without a terminal exits 5 and changes nothing. `accept --yes` and `accept --json` exit 64.

Not verified:

- **macOS and Linux: the code was not compiled or run there locally.** The tests run in CI.
- **`accept` in a real terminal.** The tests use a pretend one. Nobody has read the text and typed the answers on a screen yet.
- Two real programs at once, when there is an accepted copy. The tests use threads, each with its own lock. By hand, 8 real programs at once added and removed sessions and rules in temporary folders, and no change was lost, but nothing had been accepted there.
- A real power cut.

## Saved removals and the alias list of cq-bridge on Windows, 1 January 2027

Slice 7a of [#157](https://github.com/niklasrichardson/session-queue/issues/157): a removal is saved in the accepted copy, the alias list follows the rules, and the history `bridge/names.json` keeps reserved names and removed registrations. When this was tested, no command of `cq-bridge` did this, so the tests call the functions.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (1085 tests passed with cq-top and cq-bridge, 0 failed, 1 ignored). Clippy for all targets and the library tests also ran with `--features faults`, as in CI.

- `tools/cq-bridge/src/update/tests.rs` (30 tests): each row of the table in section 2.5 as a saved removal, which stays when the old text comes back. An end after each of the three durable steps, with and without a power cut on the pretend disk. Each of the three writes that fails, or is in place but not durable, also twice. A list that is lost, damaged or of another format, with and without a history, and a damaged history. `cq remote clean` before, and in the middle of, an update, also when the list is lost after it. A removed session never comes back with its old registration, also not with an old accepted copy, and a session with a changed `remote_name` is a new one. An older accepted copy and that of another settings folder are refused and no file changes, also when the other one comes in the middle of an update. Both ways out without a backup. A list or history that cannot be read is not repaired, and each repair is reported once. An alias with the name of a local session, in the queue root of `bridge.toml` and in the accepted one. Four threads at once.
- `tools/cq-bridge/src/accepted.rs`: what is written reads back the same, for both examples of the specification and each row of the table. What the reader would refuse is not written. Every control character, and others, read back.
- `check` and `can`: a removed session waits for `accept`, a local name that is reserved gives a warning and a no, an accepted copy that the queue does not follow is an error, an alias list that cannot be used puts nothing in force, and neither writes anything.
- `src/bridge/history.rs`, `src/bridge/names.rs` and `src/remote/clean/tests.rs`: strict reading, nothing leaves the history, the names of a lost or an older list stay reserved, a history of another format asks for an update of the program, and `clean` writes the history before the list.

Not verified:

- **macOS and Linux: the code was not compiled or run there locally.** The tests run in CI.
- A FIFO in the place of `remotes.json` or `names.json`. That test runs only on macOS and Linux, so only in CI.
- Two real programs at once. The test uses threads, each with its own lock.
- A real power cut.

## Keys of cq-bridge on Windows, 31 December 2026

Slice 6 of [#157](https://github.com/niklasrichardson/session-queue/issues/157): `cq-bridge init`, `fingerprint`, `key new`, `key use` and `key protect`, and in the library the files and folders for the owner only. There is no network code yet.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (1028 tests with cq-top and cq-bridge, 0 failed, 1 ignored). Clippy for all targets and the library tests also ran with `--features faults`, as in CI.

- `src/private.rs` (13 tests): the creating call sets the access list, in a parent folder that everybody can read. A file keeps its rights when it is moved or replaces another. A file or folder that others can use is refused until it is protected. A link, a file with a hard link outside the folder and a folder that takes the place of the checked one keep their rights. A file that another command is writing stops nothing. After a power cut on the pretend disk there is the old file or the new one.
- `tools/cq-bridge/src/keys.rs` and `src/pem.rs`: the fingerprint and the public key of a certificate that OpenSSL made, compared with what `openssl` and Python say. A certificate of another key, another algorithm and a damaged file are refused, also a certificate with any one of its bytes changed or without its signature, and one of version 1 or 2 or with another algorithm inside, although its signature is good. The old key stays in use until `key use`. After an end at each step, together with a power cut, the old or the new key works. A replace that is not saved exits 70 and can be run again. A next key that is a copy of the key in use, or a hard link to it, changes nothing. This computer's own fingerprint in `bridge.toml` gives no rules in force, and neither does a key file that cannot be used. `key protect` exits 5 for a hard link or a folder in `keys/`, still protects the key, and says so in the error. The advice for a key that is not valid, and for a key file that cannot be replaced, is followed in a test.
- `tools/cq-bridge/src/init.rs`: the file that `init` writes is valid, a second `init` changes nothing, wrong values change nothing, and an end at each step can be repaired.
- `tests/cli.rs` (5 new) runs the real program with a temporary settings folder: exit codes, text and JSON, no private key in any output, and a program that really ends after each step.
- By hand, in a temporary folder: `openssl` reads the key file, and its fingerprint is the one that `cq-bridge` prints. The access list of `keys/` and of the key file has only the owner and SYSTEM, and takes nothing over from the parent folder.

Not verified:

- **macOS and Linux: the code was not compiled or run there locally.** That includes the modes 0700 and 0600, the extended access list on macOS (2 tests of its own) and the list of the own addresses. The tests for them exist and run in CI.
- A key file of another user, or of the Administrators group. The tests look at the decision for an owner, and set the owner of their own file only.
- A second user account that tries to read a key. The tests look at the access list only.
- The fingerprint on two lines in a real terminal. A test checks the text.
- A real power cut, and a settings folder on a volume without access rights, such as FAT.

## Outbox, answers and owner commands for remote computers on Windows, 31 December 2026

Slice 4 of [#157](https://github.com/niklasrichardson/session-queue/issues/157): `cq send` and `cq done` for remote sessions, `cq list --outgoing`, and `cq remote ask`, `settle` and `clean`. `cq-bridge` cannot connect yet, so the tests write the states that a bridge leaves themselves.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (954 tests with cq-top and cq-bridge, 0 failed, 1 ignored). Clippy for all targets and the library tests also ran with `--features faults`, as in CI.

- `src/outbox/tests.rs`: each refusal of `send` and `done` and their order, limits, a full outbox, a second answer, a damaged entry, a crash after each step of `send`, `done --reply` and `done --reject`, failed and lost moves on the pretend disk, a power cut, and both locks while `done` works. Also: a move of the task whose flush fails twice, up to the power cut; a failed rename into the outbox after the move, with the resend command run twice; a requeue, and another task with the same ID, while `send --type result` waits; and overdue entries, `waiting` and `tried`, for a second answer and for room.
- `src/remote/control.rs`: each command of `ask`, its refusals, a change just before the lock, and a crash after each step.
- `src/remote/settle/tests.rs`: each kind of transfer with each outcome, an outcome that does not fit, a transfer that is not unclear, a change while the owner reads, a second outcome, a crash, a failed write, a failed flush and a power cut. Also: a redirected folder, files that name another computer, a record of an unknown computer, and a `drop` that runs again after its record is gone.
- `src/remote/clean/tests.rs`: which files go and which stay, a bridge that runs or starts while the owner reads, seven changes while the owner reads, no usable alias list, a mark that may not last, a crash after the mark and after the first removal, and a removal that may not last. Also: redirected folders (a junction on Windows, a symlink on Unix), files in the wrong place, files whose remote session is of another computer, an alias that the list has lost, a folder that cannot be listed, and a bridge lock that is held for a moment.
- `tests/remote.rs` and `tests/dispatch.rs` run the real `cq`: a message, an answer and a command through the outbox and `cq list --outgoing`, `lift`, `settle` and `clean` without a terminal, a queue without a bridge that gets no `bridge/` folder, the dispatcher with a remote sender outside `--allow-from`, with and without a rule for the answer, and `cq remote ask` with closed output.
- `src/job.rs`, `src/broker/tests.rs` and `src/broker/session/tests.rs`: a rejection by the worker itself that nobody can answer does not stop it. After a short failure, the second try tells the sender.

Not verified:

- `settle` and `clean` in a real terminal. The tests use a pretend one, and a pipe for the refusal.
- That a bridge delivers what is in the outbox, or that a different result arrives after `settle`: that code does not exist yet.
- macOS and Linux: the code was not compiled or run there locally. That includes the refusal of a symlink.

## Frames of cq-bridge on Windows, 31 December 2026

Slice 8 of [#157](https://github.com/niklasrichardson/session-queue/issues/157): the reader and writer of frames and the digest, in `tools/cq-bridge/src/wire/`. No command uses them yet, and there is still no network code.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (865 tests with cq-top and cq-bridge, 0 failed, 1 ignored). Clippy for all targets and the library tests also ran with `--features faults`, as in CI.

- `wire/tests.rs` (26): the bytes of a frame, every type written and read back, each field missing, unknown, there twice, `null` or with a wrong value, the size limits, and for each request every outcome and code, allowed or not. The digest has the two test values of the specification and nine more, worked out with a separate Python script.
- Also in `wire/tests.rs`: a side that sends or takes one byte at a time, with a `hello` and with a message of 160 KiB, does not extend the 10 seconds. These tests move a clock of their own and use no socket.
- `wire/fuzz.rs` (4) runs 10,000 cases per test, always the same ones, in about 3 seconds: valid frames in any form and in pieces, valid frames with one thing wrong, changed and random bytes, and headers. The tests also measure the memory: a refused header allocates none. A failure prints the seed of its case.
- One longer fuzz run used another seed and 1,000,000 cases per test, without a failure. It ran before the reader had a deadline.
- 14 faults were put into the code on purpose, one at a time, for example no check for a field that is there twice, or no look at the clock. The tests failed each time.

Not verified:

- macOS and Linux: the code was not compiled or run there locally.
- The reader and the writer on a real connection, and so the time-out of a socket.

## Rules files of cq-bridge on Windows, 31 December 2026

Slice 5 of [#157](https://github.com/niklasrichardson/session-queue/issues/157): the new program [`cq-bridge`](../tools/cq-bridge/README.md) with `check` and `can`. It has no network code and is not ready for use.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (854 tests with cq-top and cq-bridge, 0 failed, 1 ignored). Clippy for all targets and the library tests also ran with `--features faults`, as in CI.

- Unit tests in `tools/cq-bridge/src/` (64): the two examples of the specification, each rule for a value, unknown fields in every table, and each row of the table in section 2.5: an addition waits, a removal works at once, also when one edit does both. Also a missing or damaged file, and the reasons that `can` gives. A test compares every yes of `can` with the rules in force that `check` lists, for many sets of rules, also with local names that look remote. Nothing is in force with a rules file that is a link into a queue root, a record in `members/` that cannot be read or is too large, or a network path as queue root.
- `tests/cli.rs` (8) runs the real program with a temporary settings folder and queue: exit codes, text, JSON, also for a usage error, and that no file is added or removed.
- `tests/handshake.rs` (9) does TLS handshakes in memory, with no socket and with keys made in the test. Both sides use TLS 1.3 with `X25519MLKEM768` and see the pinned certificate. These are refused: a wrong certificate, a certificate without its key, a pinned certificate that is not Ed25519 and an extra certificate, each on both sides; no certificate; and a side that offers only classic groups, before any certificate is sent.
- `tests/dependencies.rs` (4): the crates of `cq` are those of a fixed list, no TLS library in the default build, and in `rustls` only the features of section 5.7.

Not verified:

- macOS and Linux: the code and the TLS libraries were not compiled or run there locally. The new CI step does that.
- A mapped network drive or a link to a share as queue root. The tests cover only the forms of the path.
- A FIFO in place of a rules file or a session record. The tests for it run on Unix only, so they run in CI and did not run here.
- A connection between two computers. The settings of the handshake are in the test, because the program has no network code yet.

## Holds, stop flags and cq remote on Windows, 31 December 2026

Slice 3 of [#157](https://github.com/niklasrichardson/session-queue/issues/157): `cq` and `cq-top` read the files in `bridge/`. `cq-bridge` does not exist yet, so the tests write these files themselves.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (755 tests with cq-top, 0 failed, 1 ignored). Clippy for all targets and the library tests also ran with `--features faults`, as in CI.

- `tests/remote.rs` (19 tests) runs the real `cq` with temporary queue roots: reserved names in each command, sends to an alias, a damaged alias list and one with another format, answers to a remote task, a computer that was removed or added again, a hold next to `PAUSE`, a hold that cannot be read, a stop flag next to a local sleep, a watcher that cannot look for stop flags for a while and then reports the waiting message, `cq remote list`, `show` and `lift`, and that a queue without a bridge gets no `bridge/` folder.
- `src/remote/tests.rs`: every kind of line, the JSON, that `show` prints no message text, files that cannot be read, and an entry whose time is over. For `lift`: no terminal, a wrong answer, a hold that is new, gone or replaced while the owner reads, holds of an earlier registration and of another computer, a failed flush, a power cut on the pretend disk, a hold that another program sets while it holds the computer lock, a hold that changes directly before its removal, also together with a failed flush, another file in the folder of the holds, and a queue without a bridge. The lock test fails when `lift` takes no lock, and when it looks again before it takes the lock.
- `src/pause.rs`, `src/sleep.rs`, `src/bridge/names.rs`, `src/ask.rs` and `src/doctor/tests.rs`: who paused the queue, who put a name to sleep, the reserved names, the question in a terminal with a pretend terminal, and one warning per hold.
- `tests/dispatch.rs`, `src/broker/tests.rs` and `src/broker/session/tests.rs`: a hold in the same places as `PAUSE`, and a failed look for stop flags in broker and session mode.
- `src/watch.rs`, `src/inbox.rs`, `src/codex.rs` and `src/agy.rs`: a watcher that stops with lines held back, when its last look finds the name asleep or fails. The lines are dropped, and the next watcher announces them again. The tests use a pretend sink, inbox, `codex` and `agy`.
- cq-top: a hold and a stop flag on the Overview screen and in the HTML dashboard.

Not verified:

- `cq remote lift` in a real terminal. The tests use a pretend one, and a pipe for the refusal.
- macOS and Linux: the code was not compiled or run there locally.

## Files of the bridge on Windows, 31 December 2026

Slice 2 of [#157](https://github.com/niklasrichardson/session-queue/issues/157): the formats of the files in `bridge/`, registrations, the locks and their order, `durable_dir`, and test fixtures, all in the library. No command used them then, and a queue gets no `bridge/` folder.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (693 tests with cq-top, 0 failed, 1 ignored). Clippy and the tests also ran with `--features cq/faults` (694 tests, 0 failed, 1 ignored). CI has a step for clippy and the library tests with that feature. It has not run yet.

- `src/bridge/tests.rs`: for each format, a file that is written and read back, an unknown field, a `null` that the format does not write, a missing field, a file that is cut short, and values that break a rule. For the alias list also a name that is there twice, a computer that was removed before it was ever accepted, and another format number: it is told apart from a damaged file, and the reserved names can still be read. For the final record, which outcome and code can follow which prepared record. For an entry, which code fits which state. For the message inside an entry, a staged or a held file, the exact list of its fields.
- `src/bridge/values.rs`: computer names, also those of Windows devices, and random IDs, also when the system gives no random numbers.
- `src/bridge/locks.rs`: every pair of locks in both orders, a second computer at the same time, release out of turn, a wait for another thread, and a second bridge.
- `src/fsutil.rs` and `src/bridge/tests.rs`: the pretend disk (`src/faults.rs`) also undoes new folders. The tests cover a new folder whose flush fails, a folder that exists but was never flushed, a folder in a new folder, and the folders that a program makes at its start. After a crash, the temporary file of a write is in `bridge/tmp/`.
- `src/faults.rs`: code that ends after a named step, and, with the feature, a program that ends there because of `CQ_CRASH_AFTER`.
- `src/bridge/fixtures.rs` has a case for each row of the state table and the recovery table of the bridge. The tests check only that these files are valid. No code carries out the rows yet.
- `cargo check --release -p cq --features faults` fails, as it must.

Not verified:

- macOS and Linux: the code was not compiled or run there locally.
- A real power cut. That Windows saves a new folder no later than a write-through move into it is an assumption. Windows does not document it.

## Durable file moves on Windows, 31 December 2026

Slice 1 of [#157](https://github.com/niklasrichardson/session-queue/issues/157): library functions for file moves, writes and removals that survive a power cut, one place that says whether the queue is paused, and `send` split into check, prepare and publish. No command uses the new durable functions yet.

Checked on Windows 11 (Rust 1.98.1) with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (648 tests with cq-top, 0 failed, 1 ignored).

- Unit tests in `src/fsutil.rs` use a pretend disk (`src/faults.rs`, unit test builds only). It fails a chosen flush or move, and undoes every change that was not durable. They cover moves, writes and removals; a flush that fails, then a second run; a file that another process takes away; and a new file whose flush fails, which is deleted.
- With `MOVEFILE_WRITE_THROUGH` taken out of the code, 4 of these tests fail.
- Unit tests in `src/send.rs`, `src/pause.rs` and `src/sleep.rs` cover the split of `send` and the pause and sleep questions.

Not verified:

- macOS and Linux: the code was not compiled or run there locally. The folder flushes run only there.
- A real power cut. The pretend disk assumes what its module comment lists, for example that the flush of a file found in place also covers its earlier move on Windows, which Windows does not document.
- That `MoveFileExW` can return an error after it moved the file. The tests only pretend that it does.

## cq doctor on Windows, 31 December 2026

cq 1.19.0: `cq doctor` ([Check an install](COMMANDS.md#check-an-install)). Checked on Windows 11 with `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (626 tests with cq-top, 0 failed, 1 ignored).

- Unit tests in `src/doctor/tests.rs`, each with a temporary root and home folder: a fresh root; a missing root, a relative path and a file as the root; missing folders; a folder without the right to add files (with `icacls` on Windows); a root under `AppData`, with and without a private copy; a broken `config.toml`, a wrong key and the source of each setting; a missing or relative `LOCALAPPDATA` or `APPDATA`; a relative rules path; the send limits; each watcher state and version; a pid file with a dead process, also for a dispatcher's name; a claimed message without a watcher, as a failed dispatcher leaves it, and a retired dispatcher; the restart text for each kind of watcher; several names with one problem, in the text and in the JSON; tasks that wait too long, also while another handle holds the claim lock; info and result messages, and messages without a readable type, that wait for a day; folders that cannot be listed (with `icacls` on Windows); dead letters and files left in `tmp/`; `PAUSE`; live, stale, orphaned and damaged locks; `cq` on `PATH`; the Claude Code hooks, also inside a longer shell line, with a full or quoted path, in a script, with a matcher that may leave out `startup`, and with `disableAllHooks`; the skills. One test compares the name, size and modified time of every file before and after a run. Several check that no message text, session key or setting's value is printed.
- `src/root.rs`: the root from `CQ_ROOT`, from the build and from the per-user folder.
- `tests/doctor.rs`, with the real program: the text, `--json`, exit codes 0, 5 and 12, and a running watcher that still reports a message after `cq doctor` ran.
- By hand: one run in a temporary root with a broken `config.toml`, `PAUSE`, a stopped watcher, an old task and a dead letter printed the expected lines and exited 12.
- On a queue in use, before the last changes: one run, exit 0, with 28 `WARN`. It led to the one-line grouping and to the search for hooks inside a longer shell line.

Not verified: a live run on macOS or Linux, where only CI builds and tests it, a run of the last changes on a queue in use, and a run inside an app whose `AppData` writes Windows redirects. The private copy in the tests is a folder made by the test.

## Unix watcher launcher script on macOS, 30 December 2026

Phase 4 of [#149](https://github.com/niklasrichardson/session-queue/issues/149) (for [#1](https://github.com/niklasrichardson/session-queue/issues/1)): added `examples/start-watchers.sh` (reading v1 `watchers.json` with built-in `/usr/bin/osascript -l JavaScript` on macOS and `python3` on Linux, no auto-restart, refusing `sandbox_sid` off Windows) and updated `skills/cq-start` and `skills/cq-stop` for macOS.

Checked on macOS 27.2.1 (Apple silicon, `arm64`, Rust 1.98.1) with `cargo build --locked`, `cargo fmt --all --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked --workspace` (0 failed).

- `tests/start_watchers_sh.rs` (3 tests, macOS and Linux, fake `cq` script): prints `Starting watchers with cq 1.18.4 (...)`, runs enabled `codex` and `agy` (with `broker`, `allow_from`, `exchange`) watchers with `--takeover`, skips `enabled: false`, prefixes output with `[NAME]`, prints `[NAME] exited with code N`, warns and still starts watchers when `cq --version` fails, and refuses bad JSON, unknown fields, duplicate names, `sandbox_sid` on Unix, relative `exchange` and configs with no enabled watchers.

Not verified: `examples/start-watchers.sh` has not been run against real Codex or Antigravity watchers yet.

## Session mode on macOS, 30 December 2026

Phase 3 of [#149](https://github.com/niklasrichardson/session-queue/issues/149) (for [#1](https://github.com/niklasrichardson/session-queue/issues/1)): `cq watch --to-agy-session` is enabled on macOS, with macOS start checks, `libproc` process lookup (`proc_listallpids`, `proc_pidinfo`, `proc_pidpath`), `/usr/sbin/lsof -nP -iTCP -sTCP:LISTEN -F pnt` listener ownership checks, `(dev, ino, size, ctime)` tamper detection on `agentapi`, macOS `CHILD_ENV`, optional `exchange` key in `[agy-session.NAME]`, and `sandbox_sids` refused with exit 64 off Windows.

Checked on macOS 27.2.1 (Apple silicon, `arm64`, Rust 1.98.1) with `cargo build --locked`, `cargo fmt --all --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked --workspace` (556 tests with cq-top, 0 failed).

- `src/session.rs` (4 cross-platform tests + 3 macOS tests): `parse_lsof_listeners` (IPv4, IPv6, wildcards, zone IDs, unknown family, fail-closed on malformed lines); `Policy::parse` (`exchange` must be absolute; `sandbox_sids` refused off Windows); `SessionInputs::build` accepts `language_server`, `antigravity` and `agy` launchers, catches in-place `agentapi` edits via `(dev, ino, size, ctime)`, refuses a symlink `cq` (exit 64), and refuses a hard-linked `config.toml` (`st_nlink == 2`, exit 64); live `Os` test verifies `Os::processes()`, `Os::open()` and `Os::listeners()` against a real bound `127.0.0.1:0` socket.
- **Live discovery note (macOS 27.2.1):** `/usr/sbin/netstat -anv -p tcp` silently produces empty output when spawned by an ad-hoc-signed binary (such as a source-built `cq` or Homebrew Python), whereas `/usr/sbin/lsof -nP -iTCP -sTCP:LISTEN -F pnt` succeeds in ~50 ms and reports listening sockets with PIDs.
- **Live gates on macOS 27.2.1:** M-S1 (sandboxed shell blocked from `~/Library/Application Support/` and `~/.cargo/bin/`), M-L1 (no reparenting to PID 1; `/Applications` `0775 root:admin` and `/opt/homebrew/Caskroom` `0775 user:admin`), M-L2 (all four `ANTIGRAVITY_*` env vars present in App; `ANTIGRAVITY_LS_ADDRESS` uses `localhost` while `language_server` binds `127.0.0.1` only), M-L3 (`agentapi get-conversation-metadata` works with `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN` and `TMPDIR`), M-A6 (cancelling a background task cleanly kills the watcher).
- **Live end-to-end session-mode job on macOS 27.2.1 (31 December 2026, Antigravity App):** built a throwaway `cq` with `CQ_DEFAULT_ROOT` set to a temporary `0700` root under `/private/tmp`, installed in a `0700` folder (`/private/tmp/cq-live-bin/cq`), and started `cq watch --as mac-live-test --to-agy-session` as a background command inside the App conversation. All macOS start checks passed (`running mode=agy-session`, M-A5). Sent a task from `lead` at `04:35:52Z`; `language_server agentapi send-message` delivered the wake to the conversation within the same second (`04:35:52Z`); the session created `started` (`04:36:10Z`), read `request.json` and wrote `reply.json` (`04:36:14Z`); the watcher validated the reply, finished the job (`status=ok`), removed the job folder and delivered the `ok` result to `inbox/lead` (22 s round trip). Temporary test root and binary were deleted afterwards.

Not verified: live end-to-end session-mode run in Antigravity CLI (`agy`) on macOS, or a wake arriving mid-turn during a long-running command (M-A8).

## Broker mode and macOS ACL checks on macOS, 30 December 2026

Phase 2 of [#149](https://github.com/niklasrichardson/session-queue/issues/149) (for [#1](https://github.com/niklasrichardson/session-queue/issues/1)): `cq watch --to-agy --agy-broker` is enabled on macOS, with macOS extended ACL (`acl_get_fd_np`, `mbr_uid_to_uuid`) and volume ownership (`MNT_IGNORE_OWNERSHIP`) checks in `src/exchange.rs`, and `--agy-sandbox-sid` is refused with exit 64 off Windows.

Checked on macOS 27.2.1 (Apple silicon, `arm64`, Rust 1.98.1) with `cargo build --locked`, `cargo fmt --all --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked --workspace` (549 tests with cq-top, 0 failed).

- `src/exchange.rs` (5 new macOS tests using real `chmod +a` ACLs on temporary folders): mutating/security `ALLOW` entries on an ancestor are refused; a sticky ancestor with `delete_child` `ALLOW` is refused before the sticky exception; `everyone deny delete` (as on `~` and `~/Library`) is accepted and does not cancel an `ALLOW`; inheritable read-only `ALLOW` entries on an ancestor are refused while a non-inheriting `list` is accepted; read-only `ALLOW` entries on the exchange or job folder (including inherited on `create_job`) are refused.
- `tests/agy_broker.rs` (6 tests on macOS, fake `agy` binary): reply, reject, read, no reply and wrong nonce end to end; another sender's task is rejected without a turn; a held record stops the next start with exit 5; bad flags exit 64, including `--agy-sandbox-sid` on macOS ("Windows only").
- **Live gate M-B0 (real `agy --sandbox -p` on macOS 27.2.1):** `cq claim` inside `agy --sandbox -p` exited 70 (Seatbelt blocked `~/Library/Application Support/`), confirming broker mode is needed on macOS; `agy --sandbox --add-dir JOBDIR -p` then read `request.json` and wrote `reply.json` in a `0700` job folder under `~/Library/Application Support/` in 12 s.

Not verified: a volume mounted with `MNT_IGNORE_OWNERSHIP` was not mounted during tests; a full live `cq watch --to-agy --agy-broker` run with real `agy` on macOS is still to be checked.

## cq-top macOS session matching, 26 December 2026

cq-top 0.7.1, Phase 1 of [#149](https://github.com/niklasrichardson/session-queue/issues/149) (for [#17](https://github.com/niklasrichardson/session-queue/issues/17)): updated `tools/cq-top/src/sessions.rs` for macOS app bundles, Homebrew's `agy` binary (`antigravity` outside `Antigravity.app`), and APFS case-insensitive / `/private/var` / `/private/tmp` folder matching. Checked on macOS 27.2.1 (Apple silicon, `arm64`, Rust 1.98.1) with `cargo build --locked`, `cargo fmt --all --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked` (541 tests with cq-top, 0 failed).

- Unit tests in `tools/cq-top/src/sessions.rs` (all run on every OS): `Claude.app` helper ownership (and non-bundle path rejected); `session_agent` excludes `/Applications/Claude.app/Contents/MacOS/Claude` and `Antigravity.app` / Windows `Antigravity.exe` while matching Claude Desktop's bundled `claude-code/<version>/[<hash>/]claude.app/Contents/MacOS/claude` sessions and Homebrew macOS `antigravity` CLI (skipping `-p` turns); `key_for` folds case on Windows/macOS and normalises `/private/tmp` and `/private/var` on macOS without touching `/private/variable`.
- Smoke-checked live on macOS: confirmed the real Claude Desktop session bundle path (`~/Library/Application Support/Claude/claude-code/2.1.358/2e91923ba1d1/claude.app/Contents/MacOS/claude`); `cq-top --html-screens` against an empty temporary queue root wrote all four screens cleanly; standard database paths (`~/.claude/projects`, `~/.codex/state_5.sqlite`, `~/.codex/queue_1.sqlite`, `~/.gemini/antigravity/conversation_summaries.db`) exist as expected; `tools/setup.sh` dry-run ran cleanly under macOS bash 3.2; core `cq` (`init`, `send`, `list`, `claim`, `done --reply`, `lock`) passed in a temporary root with spaces. Not checked live: interactive terminal UI by eye in Terminal.app / iTerm2, and CPU/memory on an active Claude Desktop session row.

## Dispatch test fixture on macOS, 26 December 2026

Phase 0 of [#149](https://github.com/niklasrichardson/session-queue/issues/149) (for [#1](https://github.com/niklasrichardson/session-queue/issues/1)): `tests/dispatch.rs` builds and runs `fake-codex` once per test binary (`OnceLock`), and keeps `--timeout-seconds 1` only for the explicit timeout test (`15` for the other tests).

Checked on macOS 27.2.1 (Apple silicon, `arm64`, Rust 1.98.1) with `cargo build --locked`, `cargo fmt --all --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked` (539 tests with cq-top, 0 failed). `cargo test --locked --test dispatch` passed 5 of 5 consecutive runs (15 of 15 tests each). Nothing was run live.

## cq-top git checks on Windows, 21 December 2026

cq-top 0.7.0: the git thread for the last change column runs `git` for a folder only on a sign of change, instead of every 60 seconds (see [Background work](CQ-TOP.md#background-work)). Checked on Windows 11 with `cargo build`, `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (576 tests with cq-top, 0 failed, 1 ignored).

- Unit tests in `tools/cq-top/src/sessions.rs`: `git_due` (never within 60 s; then due on session activity once the back-off has passed, on a changed stamp at any time, or after 15 minutes; the stamp is read only as a last resort); `next_backoff` (1, 2, 4, 5, 5 minutes while checks find no change; back to 1 minute on a change); `git_candidates` (folders not asked about for 2 minutes are dropped; oldest check first); a row reports its activity and when it asked.
- With real git in a temporary repo and linked worktree: cq-top's own check does not change the stamp; an edit and a new file deep in the tree do not change it (known gap, covered by session activity and the 15-minute check); a new file at the top, a commit and a branch switch do; a commit in another worktree does not.
- Live, 5 minutes, the 0.6.0 build and the new build side by side, read-only, with an empty temporary queue root and the real session list (10 folders; `git status` ran in 8). Each `git` call was counted with a logging `git.exe` placed first on `PATH`. One session (the one testing) was active; the others were idle.

| | 0.6.0 | 0.7.0 |
| --- | --- | --- |
| `git` starts | 140 | 43 |
| `git status` runs, 7 idle git folders | 35 (5 each) | 7 (1 each, at start) |
| `git status` runs, idle folders after the first minute | 28 | 0 |
| `git status` runs, the active session's folder | 5 | 6 |

- The active session's folder was still checked about once a minute, so its own edits showed within about a minute. During a 290-second pause in that session (no transcript writes), the new build did not check it.
- The `fsutil behavior` values in [Disk and CPU use](CQ-TOP.md#disk-and-cpu-use) were read from `fsutil behavior set disablelastaccess /?` on Windows 11 Pro build 26300. `fsutil behavior query disablelastaccess` printed `1 (User Managed, Last Access Time Updates DISABLED)`. The `set` command was not run.
- Live test by the owner with ProcMon, on the final build (commit `afec810`, 15-minute fallback and back-off), against the real queue root, 12 sessions listed, most idle. Filter: Process Name is `git.exe` and Path begins with the `photo-tools-design` worktrees folder (2 idle sessions listed there).
  - 0.6.0 for 5 minutes: 540,770 events. 0.7.0 for 5 minutes, from 1 minute after start: 0 events. Pass (target: at least 90% fewer). The capture was checked afterwards: one `git status` by hand in one of those worktrees gave 27,879 events.
  - A second 0.6.0 run, which by mistake took the place of the first 0.7.0 run, gave 285,590 events. The baseline varies a lot, probably with other programs' `git` runs in the same folders.
  - Later, the same capture had 57,162 events in total, about 29,000 more than the check by hand. This fits one 15-minute check of those worktrees, but the cause was not confirmed.
- Delay checks, live with 0.7.0:
  - A commit on a new branch (a session that was recent, not idle) showed in last change within about 1 minute. Pass.
  - A new untracked file two folders deep, made by a working session, showed within about 1.5 minutes. Pass (target: 5 minutes).
  - An edit by hand in the same recent folder as the commit check showed within about 2 minutes. The branch switch back from the commit check may have changed a marker first, so this does not test the 15-minute idle case.
- Not checked live: an edit by hand in an idle folder, which should show within 15 minutes by design.

## Version display on Windows, 14 December 2026

cq-top 0.6.0: issue [#143](https://github.com/niklasrichardson/session-queue/issues/143). Checked on Windows 11 with `cargo build`, `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (571 tests with cq-top, 0 failed, 1 ignored).

- `tools/cq-top/tests/cli.rs`: `cq-top --version` and `-V` print `cq-top X.Y.Z` and exit 0; `--help` names `--version`.
- Unit test in `tools/cq-top/src/main.rs`: on all four screens, at 140 and at 40 columns, the header line starts with `cq-top X.Y.Z`. The `--html` and `--report` footers name the same version.
- `examples/start-watchers.ps1` with fake `cq.cmd` files, run by hand with PowerShell 7: a `cq` that answers `--version` prints `Starting watchers with cq 1.18.4 (PATH)`, also when the config names it on `PATH`; one that exits non-zero for `--version` prints the warning, and its watchers still start.

## Fixes from a Codex review on Windows, 13 December 2026

cq 1.18.4: issues [#138](https://github.com/niklasrichardson/session-queue/issues/138), [#139](https://github.com/niklasrichardson/session-queue/issues/139), [#140](https://github.com/niklasrichardson/session-queue/issues/140) and [#141](https://github.com/niklasrichardson/session-queue/issues/141). Checked on Windows 11 with `cargo build`, `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (563 tests with cq-top, 0 failed, 1 ignored). Nothing was run live.

- `tests/watcher.rs`, macOS and Linux only: an old watcher stopped with SIGSTOP ignores SIGTERM and is killed after 5 seconds; `--takeover` still takes the lock and runs (#138). Not run here; Linux CI runs it. The refusal now gives the real time waited (`after waiting Ns`), which can be about 10 seconds.
- `tests/queue.rs`: when `cq done` cannot move a message claimed 20 days ago, the claimed file keeps its claim time (#139). The race with a prune itself is not tested.
- Unit tests in `src/done.rs`: the move sees the claimed file with its raised time; a failed move puts the claim time back; when the time of a read-only claimed file cannot be set, the moved file gets it; when the moved file has gone before that second try, it counts as not kept, so `cq done` warns (#139, review of #142). The warning is written with a fallible write, so a closed stderr cannot stop the reply. `tests/queue.rs`: a read-only message claimed 20 days ago finishes with exit 0, and `cq done` prints one `cq: warning:` line naming it when its time could not be set. Where the platform sets the time anyway (root on Unix), it checks that the time was raised and no warning was printed.
- `tests/dispatch.rs`: a `state.json` cut inside a multibyte character refuses the start with exit 5, as invalid JSON does (#140).
- Unit test in `src/fsutil.rs`: an entry error or a file-type error fails a strict listing; a file type that reads as not found leaves out only that entry; a lenient listing leaves out the failed entries (#141).
- The hourly send limits are doubled (owner, 13 December 2026): 40 per pair, 80 per recipient, 120 per sender. `tests/queue.rs` and `tests/dispatch.rs` now take their counts from `RATE_LIMIT`, `RECIPIENT_LIMIT` and `SENDER_LIMIT`: the message after each limit is refused with exit 5, and old messages count toward none.

## cq-top fixes from code reviews on Windows, 11 December 2026

cq-top 0.5.2: issues [#97](https://github.com/niklasrichardson/session-queue/issues/97), [#96](https://github.com/niklasrichardson/session-queue/issues/96), [#95](https://github.com/niklasrichardson/session-queue/issues/95), [#70](https://github.com/niklasrichardson/session-queue/issues/70) and item 3 of [#129](https://github.com/niklasrichardson/session-queue/issues/129). Checked on Windows 11 with `cargo build`, `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (555 tests with cq-top, 0 failed, 1 ignored). Nothing was run live, and no live terminal was checked.

- `report.rs`: a message with a `created` time a year ahead leaves the day charts ending today, is counted in the note, and does not stretch the headline span (#97). The meta line ends at now, and the note counts the days shown.
- `main.rs`: the session-scan thread check gives no error while the thread runs, and names the thread once it has panicked (#96). That the live view leaves the screen cleanly after a real panic was not checked in a terminal.
- `main.rs`: messages sent 3 hours ago and finished now are left out of the last-hour window and its slices (#95). Failed before its fix.
- `html.rs`: Paris, New York, a fixed offset and a configured label give the same offset and label as `cq`; a label with `<` and `&` is escaped in both exports; tests run in Europe/London without a label and give the same output as before (#70).
- `main.rs` and `report.rs`: of two `members/` records for one name, the newer time stamp gives the session key, folder and mode, whatever the `read_dir` order (#129). Both failed before their fix.

## Watcher start, stop and takeover on Windows, 11 December 2026

Issues [#88](https://github.com/niklasrichardson/session-queue/issues/88), [#90](https://github.com/niklasrichardson/session-queue/issues/90), [#117](https://github.com/niklasrichardson/session-queue/issues/117) and [#128](https://github.com/niklasrichardson/session-queue/issues/128). Checked on Windows 11 with `cargo build`, `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (538 tests with cq-top, 0 failed, 1 ignored). Nothing was run live. Each new test failed before its fix.

- Unit test in `src/watch.rs`: a start line for an old watcher is written when another holder keeps the exit log's lock for 1.5 seconds (#117).
- `tests/watcher.rs`: a `--takeover` that starts while the first watcher waits for the exit log's lock stops the first watcher, and the log gets its `stopped by --takeover` line (#128).
- Unit test in `src/watch.rs`: the pid file still names the watcher while its sink posts the last lines, and is gone after the exit line (#88).
- `tests/watcher.rs`: the watcher record has a `started=` line; with that token changed, `--takeover` leaves the watcher running and exits 5 (#90). A pid file that names the test program (not `cq`) for 1 second, then the watcher again: `--takeover` stops the watcher. Unit tests in `src/platform.rs`: this process has a start token that does not change; only a known, different token counts as a reused ID. A pid file that names another name's watcher while the record names the holder: `--takeover` leaves that watcher and stops the holder once the pid file names it. Unit tests in `src/record.rs`: the `started` line round-trips; a failed record write removes the old record.

Not verified: the start token on macOS and Linux. That code was not compiled here; Linux CI builds and tests it.

## Small fixes from code reviews on Windows, 11 December 2026

cq 1.18.3: issues [#129](https://github.com/niklasrichardson/session-queue/issues/129) (items 1 and 2), [#130](https://github.com/niklasrichardson/session-queue/issues/130) and [#131](https://github.com/niklasrichardson/session-queue/issues/131). Checked on Windows 11 with `cargo build`, `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`. Nothing was run live.

- Unit tests in `src/list.rs`: `cq list` waits while a test holds the claim lock, and does not show a claim in progress as `STALE`. A lock held too long skips the claimed messages after one wait. No lock file is created (#129).
- `tests/dispatch.rs`: a job folder without `state.json`, or with a `state.json` that is not JSON, refuses the start with exit 5 and claims nothing (#129).
- Unit tests in `src/broker/session/tests.rs`: 4 invalid replies in a row stop a `--to-agy-session` watcher with exit 11, and the next message stays unclaimed. A valid reply resets the count (#130).
- `tests/setup_sh.rs`, macOS and Linux only: `tools/setup.sh` with a temporary `HOME` accepts a single-quoted or double-quoted `CQ_DEFAULT_ROOT`, reports another root, and leaves an extra file in an installed skill folder alone without copying the skill again (#131). On Windows the same steps were run by hand in Git Bash with a `uname` that prints `Linux`: the old script failed them and the new one passed.

Not verified: `tests/setup_sh.rs` was not compiled or run here, and the script was not run with BSD `sed`. macOS and Linux CI run it.

## Four fixes from code reviews on Windows, 11 December 2026

cq 1.18.1: issues [#127](https://github.com/niklasrichardson/session-queue/issues/127), [#91](https://github.com/niklasrichardson/session-queue/issues/91), [#92](https://github.com/niklasrichardson/session-queue/issues/92) and [#93](https://github.com/niklasrichardson/session-queue/issues/93). Checked on Windows 11 with `cargo build`, `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (529 tests with cq-top, 0 failed, 1 ignored). Each new test failed before its fix. Nothing was run live.

- `tests/dispatch.rs`: every dispatch test sets `CLAUDE_CODE_MESSAGING_SOCKET` and `CLAUDE_CODE_MESSAGING_TOKEN`, and the fake Codex fails if it sees either (#127).
- `tests/queue.rs`, Windows only: a claim that cannot read the message after the move (another handle denies read but allows write and rename) exits 70 and puts the message back in the inbox with its arrival time, and a later claim takes it (#91).
- `tests/queue.rs`: `cq done --reply` waits while the test holds the claim lock, then moves the message and sends one reply; a second run exits 6 and sends nothing (#92).
- `tests/queue.rs`: `cq send` and `cq done --reply` with stdout closed before they print exit 0 and do their work once (#93).

## Watcher scan and delivery fixes on Windows, 11 December 2026

Issues from the code review in [#83](https://github.com/niklasrichardson/session-queue/issues/83). Checked on Windows 11 with `cargo build`, `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`. Nothing was run live.

- `src/overdue.rs`: an overdue scan while a test holds a name's claim lock returns within a few seconds, reports the unclaimed task and skips the claimed ones (#89).
- `tests/to_codex.rs`: a coordinator in Codex mode with an overdue task makes no Codex call and writes no `heartbeat/<name>.overdue`. A unit test in `src/watch.rs` checks that a sink that takes only `CQ-NEW` gets no `CQ-OVERDUE` or `CQ-WAKE` line and nothing is recorded (#87).
- `src/watch.rs`: while the inbox, or `inbox/` itself, cannot be listed (a file stands in its place), the watcher forgets no announced message and no reported overdue task, and announces or reports nothing again once the listing works. `src/fsutil.rs`: a folder that cannot be listed is an error, and a missing one is empty (#85).
- `src/platform.rs`, Windows only: a 1 MiB write to an inbox named pipe that nobody reads fails with a timeout after 5 seconds. With the old synchronous write, the same test was still blocked after 15 seconds (#86).
- `tests/queue.rs`: `cq done` deletes the name's `done/` and `rejected/` files aged 15 days, and keeps a 13-day file, `dlq/` and another name's folder (#94).
- Review of [#134](https://github.com/niklasrichardson/session-queue/pull/134): a unit test in `src/watch.rs` checks that a sink that drops lock lines still gets one `locks.log` entry per orphaned take and records nothing as reported, and that saved keys from dropped lines are forgotten. `src/overdue.rs`: the busy claim lock names `worker-a` for the stderr note of `cq list --overdue`, with 9 claimed tasks in one wait. `tests/queue.rs`: a task claimed 20 days ago is still in `done/` after the next `cq done`.

## Antigravity App session mode in daily use on Windows, 19 to 30 November 2026

Owner-reported. Session mode (`cq watch --to-agy-session`) has been in daily use in the Antigravity App since about 19 Nov 2026. The user started each watcher by running the `/cq-start` skill in the App conversation.

- Two App sessions used session mode.
- From 19 to 30 Nov 2026 they finished 82 of 82 jobs: 73 for one session and 9 for the other.
- Source: `cq-top --report`. The figures were not measured again for this record.

So the end-to-end run in the App, not verified on [13 November 2026](#antigravity-session-mode-on-windows-13-november-2026), now passes in daily use. Not verified: an Antigravity update while the watcher runs.

## Codex queue resume on Windows, 9 December 2026

cq 1.18.0: `cq watch --to-codex THREAD --codex-resume`. Checked on Windows 11 with `cargo build`, `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (526 tests with cq-top, 0 failed, 1 ignored). Nothing was run live, and no real Codex was called.

- Unit tests in `src/codex.rs`: the `codex queue` arguments end with `--resume` only when the option is on, and keep their order otherwise. The warning of a queued call is the last stderr line, or else the last stdout line other than `Queued message`.
- `tests/to_codex.rs`: with `--codex-resume`, the fake Codex gets `queue --thread THREAD --message PROMPT --resume`. With `--codex-resume`, a fake Codex that exits 0 and writes a warning on stderr gives a `cq watch: codex queue queued the check with a warning (...)` line on the watcher's stderr, and the call still counts as queued. `--codex-resume` without `--to-codex`, or with `--to-inbox`, exits 64.

Live, by hand, with codex-cli 0.169.0 and Codex Desktop 0.174.0-alpha.17 (`codex queue` run directly, not through `cq`):

- A thread made by `codex exec`, loaded by no client: plain `codex queue` left the check waiting. `codex queue --resume` with no app-server warned `could not resume thread ...: start a local daemon or specify a server with --remote`, and the check still waited. With `codex app-server --listen unix://` running, `--resume` gave no warning, and all three waiting checks ran within 6 seconds.
- A chat made in the Desktop app, not opened again for 33 minutes: a plain `codex queue` check ran within 1 second, so the app had not unloaded it. `--resume` then failed with `already has an active writer`, and the app took the check once. Both turns started but ended with Codex's usage-limit error, so the chat gave no reply; the turn start is what this test checks.
- `codex app-server daemon start` from a Claude Code shell failed: "this Windows launcher prevents background processes from outliving it".

Not verified: `cq watch --codex-resume` live, and a Desktop chat that the app has unloaded (whether the app shows the app-server's turn, and whether the app can still write to the chat).

## Inbox mode long run on Windows, 29 to 30 November 2026

Owner-reported. Inbox mode (`cq watch --to-inbox`) is the default for Claude Code, and every Claude Code session has used it daily since 28 Oct 2026. One inbox watcher ran about 14.5 hours without a restart, from 29 to 30 Nov 2026. Source: the queue root's `watch-exits.log`. Not measured again for this record.

## Moves that never replace a file on Windows, 25 November 2026

cq 1.17.2: finding M3 of [issue #83](https://github.com/niklasrichardson/session-queue/issues/83), and the docs for P1 and L1. Checked on Windows 11 with `cargo build`, `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (522 tests with cq-top, 0 failed, 1 ignored). Nothing was run live.

- Unit tests in `src/fsutil.rs`: a move to a taken name fails as `Exists` and both files keep their text; a move to a free name moves the file; a missing source is `Gone` even when the name is taken; 8 threads that move their own file to one name at the same moment, with no lock, give exactly 1 winner, and the other 7 keep their file.
- `tests/queue.rs`: `cq done` and `cq done --reject` with a file of the same name already in `done/` or `rejected/` exit 70, replace nothing, and leave the message in `.processing/`.

Not verified: the macOS `renamex_np` path, the Linux `renameat2` path and the `Unsupported` error on other systems. Only CI compiles them; no Unix target is installed here, and they were not run on a Unix file system.

## Antigravity session mode on Windows, 13 November 2026

`cq watch --to-agy-session` (cq 1.17.0, [issue #104](https://github.com/niklasrichardson/session-queue/issues/104)). Checked on Windows 11 with `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test --workspace`. The live runs, including an end-to-end run of the watcher in the CLI, are below.

- `src/broker/session/tests.rs` (34 tests, fake session, fake link and fake clock): restart from each phase, never NEW-WORK once `started` exists and never RESUME twice; a valid reply; a reply copied from each shape in `request.json`'s `reply_format`; a restart of a `waking` or `woken` job whose request is `/1` (needs review, no wake, the file not written again); an info read; an invalid reply that stays the same for 60 seconds, and one that keeps changing; exit 8 after 3 wakes with no `started`, and exit 8 again with no NEW-WORK on the next plain start; a restart with no hold after the ack deadline (exit 8, no NEW-WORK, the record's deadline kept), after the reply deadline (the due RESUME once) and after the RESUME window (needs review); a restart while asleep or under `PAUSE` past the ack deadline (a new round once the hold ends); exit 8 on process exit, on 3 failed connects and on 4 failed agentapi calls (1, 2 and 4 s apart); exit 8 on process exit and on 3 failed connects with no job, with no job while asleep and with no job under `PAUSE`; an address that changed owner; an agentapi path that no longer opens the checked file (exit 8, no wake); nothing claimed and no deadline while asleep; `PAUSE` after the first wake (no retry, and a new round after it) and across the reply deadline (no RESUME until it is removed); `PAUSE` or sleep that appears during a failed NEW-WORK or RESUME call (no second call while held, the wake not counted, and sent once after); a restart of a `waking` job whose message went to `done/` and a `woken` one whose message went to `rejected/` (needs review, no wake); a sender outside `allow_from`; a print-mode record refused; the exact wake texts.
- `src/session/tests.rs` (21 tests, fake process tree and real folders): a hostile environment (every variable but the address and the cross-checks points at a decoy root) changes nothing; no build root; a Low-labelled root; an inheritable Modify entry on the root for a capability SID that the policy does not list (the live S1 finding); a config writable by the sandbox SID; a junction; no policy table; the strict policy; an agentapi variable that names another program; an agentapi folder writable by the sandbox SID, and a Low-labelled one; the held agentapi image cannot be renamed, deleted or written, nor its folder renamed, and a path that opens another file or none fails the check; no address, and an error that never shows the address; an address owned by another process; parents that started after their child; the nearest launcher; the conversation ID from `ANTIGRAVITY_CONVERSATION_ID`, the table's optional `conversation` as fallback, and exit 64 when they differ, when both are missing or when the variable is not one line; the real process and listener tables.
- `src/exchange.rs`: the trust check refuses a write grant (direct, inheritable or inherit-only) to any `S-1-15-...` SID, the Low SID, RESTRICTED, WRITE RESTRICTED and a listed SID, and passes the owner, users, Authenticated Users, administrators and SYSTEM.
- `src/main.rs`: `--to-agy-session` takes only `--as` and `--takeover`; the complete stop line for each exit, and for the exit 8 of a `waking` job past `ack_minutes` (the steps for a new round, then "Do not restart; tell the user.").

Live tests by the owner on 13 November 2026, CLI and App: see [Live gates](agents/ANTIGRAVITY.md#live-gates). S1 environment, S1 writes on a fixed root, A5, A6, A10 and A12 passed; A7 found `ANTIGRAVITY_CONVERSATION_ID`; A8 found that a wake is not an interrupt. S1 writes first failed on a root with a capability-SID Modify entry, which the start check now refuses. An end-to-end run in the CLI passed.

Not verified: an Antigravity update while the watcher runs; the Unix build (no Unix target here; CI builds it). An end-to-end run in the App was not verified on this date; it later passed in daily use ([19 to 30 November 2026](#antigravity-app-session-mode-in-daily-use-on-windows-19-to-30-november-2026)).

## cq-top context column on Windows, 12 November 2026

cq 1.16.0 / cq-top 0.5.0: the Overview Watchers table and the `--html` dashboard show each watcher's session context ([issue #102](https://github.com/niklasrichardson/session-queue/issues/102)). Checked on Windows 11 with `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (cq-top: 92 tests, 0 failed). CI passed on Windows, macOS and Linux. Not yet checked live in a terminal.

## Review fixes from issue #83 on Windows, 11 November 2026

cq 1.15.1: findings M1, M2, L2 and L5 of [issue #83](https://github.com/niklasrichardson/session-queue/issues/83). Checked on Windows 11 with `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (449 tests, 0 failed, 1 ignored). Nothing was run live.

- `tests/dispatch.rs`: unlisted tasks whose rejection reply the pair rate limit refuses are recorded `completed`, an allowed task in the same run still runs, and a second run starts and handles a new task. A Codex stderr cut inside a UTF-8 character at 4096 bytes still gives the detail.
- `tests/config.rs` (12 tests): a `tz_label` with a newline and a control character forges no line and is cut to 16 characters; `rules` with a newline is ignored with a warning and the reminder does not name it; a UTF-8 byte order mark is skipped; UTF-16 text with or without a byte order mark is ignored with a warning.
- `tests/rejected.rs`: a crafted `time` in a reason file prints as `rejected=?`.
- Unit tests in `src/timefmt.rs`, `src/record.rs` and `src/exitlog.rs`: the label filter, and a crafted version reads and logs as unknown.
- Each new test failed without its change, except the byte order mark test: the TOML parser already skipped the mark.

## Antigravity CLI broker mode shell on Windows, 11 November 2026

`cq watch --to-agy --agy-broker` (cq 1.15.0). Live test with the real `agy` on Windows 11, 2 turns: the turn could use the exchange folder through the sandbox SID, and `--add-dir` gave it the job folder. In both turns agy's sandboxed shell did not start: `exebox: creating sandbox: CreateProcessSecurityEnvironment: The process cannot access the file because it is being used by another process`. agy wrote `reply.json` with its file tool instead.

- **Cause, found with print turns on scratch folders.** With no handle open, the shell started, and afterwards the `--add-dir` folder and each folder above it (not the volume root) had a new entry that gives the sandbox SID traverse and synchronize. The process's current folder on the `--add-dir` folder (traverse access) did not stop the shell. A handle with the watcher's job folder access did, also with full sharing, and then no entry was added. The same handle without delete access did not. So agy's sandbox opens these folders without delete sharing, and the delete access of the watcher's held handles caused the failure. A direct test that changes a folder's DACL by name or through a `READ_CONTROL | WRITE_DAC` handle did not conflict with any held handle, because that access is not share-checked.
- **Fix.** The held exchange and job folder handles have no delete access. They still deny delete sharing. A job folder is deleted through a new handle after its identity is checked.
- **After the fix.** `live_agy_shell_starts_in_a_pinned_job_folder` (ignored by default; runs one real print turn) held the exchange and job folders through cq's exchange code, as the watcher does, with the job folder as agy's current folder and `--add-dir`. The shell started and wrote a file. agy added no entry to the exchange or job folder, where the sandbox SID already has Modify; the folders above them got the traverse entry. The exchange folder was accepted again afterwards.
- `src/exchange.rs`: a test opens the job folder, the exchange folder and a folder above them without delete sharing while they are held, adds the traverse entry, and checks that the folders still cannot be renamed, that the job folder is deleted, and that the exchange folder is accepted again. Without the fix, the open fails. The set comparison accepts the traverse entry for the sandbox SID and refuses it for another SID, with inherit flags, or with more access.
- The turn prompt now says that the turn may write `reply.json` with its shell or its file tool.
- Checked on Windows 11 with Rust 1.98.1: `cargo build`, `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (440 tests, 0 failed, 1 ignored), after a rebase onto cq 1.14.0 (`cq lock`).
- **Full watcher turn after the fix.** A `cq watch --agy-broker` turn with the real `agy` ran a task that told it to use the shell: the shell started, ran the command and wrote `reply.json`, and the watcher finished the message with that reply. The exchange folder's access did not change.
- **Not verified:** whether agy adds the traverse entry to an exchange folder when the configured sandbox SID is not the shell's SID.

## Named locks on Windows, 11 November 2026

[Issue #99](https://github.com/niklasrichardson/session-queue/issues/99), `cq lock`. Checked on Windows 11 with `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (398 tests, 0 failed). Nothing was run live in a session, or on macOS or Linux.

- `src/lock.rs` unit tests: take, already yours and held; bad names, `--for` and `PAUSE`; 24 threads taking one lock at once, 5 rounds, exactly one wins; only the holder releases; the owner hold; break; an unreadable lock file; the orphan rule at 89 and 90 seconds; alerts once per take; a new unreadable file under the same name reported again with no free scan between; a coordinator's watcher finds its own old lock stale, while other readers keep the reused-PID rule; a take whose flush fails, with a break and a new take started before its cleanup, does not remove the new hold (the injected failure test fails without the guard); wait free, at its limit and on release.
- `tests/lock.rs`: the same through the `cq` binary, with 16 processes taking one lock at once, 3 rounds; a session refused under another name; orphaned and stale in `status` and `list`, and `CQ_LOCK_STALE_MINUTES`; `cq status` with `locks=`; a coordinator's watcher prints `CQ-LOCK-ORPHAN` and `CQ-LOCK-STALE` once, not again after a restart, and again for a new take; a coordinator's watcher prints `CQ-LOCK-STALE` for its own old lock; a worker's watcher prints none; take, wait, release and status from Git Bash.
- Not verified: the forms under a Claude Code Monitor or `--to-inbox` in a live session, and the lock under real GUI test use.

## Antigravity CLI broker mode on Windows, 10 November 2026

`cq watch --to-agy --agy-broker` (cq 1.15.0). Checked on Windows 11 with Rust 1.98.1: `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (412 tests, 0 failed). No test ran the real `agy`.

- `src/exchange.rs` (8 Windows tests and 5 Unix tests, on a temp folder): a new exchange folder gets the Low label and the protected DACL, and its children inherit them; a file renamed in keeps its Medium label. An existing folder is compared as a set: reordered entries pass, with the token's default owner (BUILTIN\Administrators when elevated); a missing inherit flag, an extra entry, an unprotected DACL or no label is refused, as is a missing or invalid SID. Junctions at an ancestor (with missing folders below it: none is made at its target), a job folder or `reply.json` are refused, and a junction inside a job folder is deleted, not followed. Pinned folders cannot be renamed. A read is capped, and refuses a file open for writing, a second hard link and a folder. Resolving gives the real long name for another case and makes nothing; a junction is refused. On Unix, a symlink above the exchange folder is resolved, the walk itself follows no link, and missing folders are made 0700 at the target; an exchange folder that is itself a link is refused; a job folder path that leads to another folder is caught, and a link back to the same folder is not. The Unix trust rule: a folder above the exchange folder that group or others can write is refused before anything is made in it; a sticky shared folder with a folder of this user (or root) in it is accepted, and with another user's folder in it is refused; a folder of another user is refused; and a folder above the job folder (or the job folder itself) opened to group or others after start fails the check before the turn, also after it has moved.
- `src/broker.rs` (29 tests: 2 Windows only, 3 Unix only; fake turn runner and clock): the verdict table; `reply.json` checks (UTF-8 BOM, UTF-16, NUL, wrong id or nonce, unknown field, field rules per outcome, size); each shape in `reply_format` passes the reply check; the prompt and log never hold message text; the allow list; spawn retries after 1, 2 and 4 s and exit 11 after 4; timeout and a stop during a turn hold the job; a record write that fails after the spawn stops the turn once, and the next start holds the job without a second turn; PAUSE; start-up refusals (torn, unknown, missing record, claimed message without a record, two unfinished records, unexpected exchange entry) a start through a junction makes no folder at its target; an alias into the queue root (an 8.3 name on Windows, a symlink on Unix) is refused, and through an alias agy gets the resolved path; on Unix, an exchange path that moves before the turn holds the job with no turn, and one that group or others can write exits 64 at start and holds the job with no turn when it becomes so before the turn; and recovery from `claimed` with a leftover job folder (with and without `request.json`), `prepared`, `launching`, `running`, `ended` and `completing`; a `prepared` job with a `cq-agy-request/1` request (cq 1.15 or 1.16) still completes.
- `tests/agy_broker.rs` (6 Windows tests and 1 test elsewhere, fake `agy` binary): elsewhere, `--agy-broker` exits 64 (Windows only) and makes no exchange folder. On Windows: reply, reject, read, no reply and wrong nonce end to end; another sender's task is rejected without a turn; a held record stops the next start with exit 5; bad flags exit 64.
- `examples/start-watchers.ps1` with a fake `cq`: the broker fields become the right flags, and broker fields without `broker` are refused.
- **Release gates, live:** that a real turn's token has the sandbox SID and can write the exchange folder, and that `--add-dir` gives the turn the job folder, were tested on 11 November 2026 (see the section above). Not verified: Unix code paths of the exchange folder were not compiled or run here. Broker mode is Windows only; on Unix the trust rule reads no ACLs, which is why `--agy-broker` is refused there.

## Reply and hop limits, and CI, on Windows, 10 November 2026

Three `cq send` and `cq done` changes from a code review. Checked on Windows 11 with Rust 1.98.1: `cargo build`, `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (371 tests, 0 failed). All passed, with the Codex change below included.

- `tests/queue.rs`: `cq send --reply-to` a result or an info exits 5 and writes nothing, and a reply to a task is sent. A task with 4 hops gets its reply, its rejection and a `send --reply-to` result with 5 hops, and nothing can be sent about that answer. `cq done --reply` and `cq done --reject` on a claimed file that is not readable JSON move it and exit 4; plain `cq done` exits 0. Each of the three tests failed before the change.
- `tests/rejected.rs`: a reject notice to a message with 5 hops is refused, and the reject still succeeds.
- First CI run (`.github/workflows/ci.yml`, GitHub runners): Windows and Linux (`ubuntu-latest`) passed all four checks. This is the first Linux build and test run. macOS built and passed clippy, and failed one test: `stopping_an_agent_that_is_exiting_is_successful` in `tests/dispatch.rs`, with `stop agent process group: Operation not permitted (os error 1)`.
- After that run, `stop_agent` in `src/platform.rs` treats `EPERM` as "already gone" when the child has exited. Not verified: this macOS fix, until CI runs again. Nothing was run live on macOS or Linux.

## Codex wake without waiting on Windows, 10 November 2026

`cq watch --to-codex` no longer waits for `codex queue` in the watcher loop. Checked on Windows 11 with `cargo build`, `cargo fmt --all --check`, `cargo clippy -p cq --all-targets -- -D warnings` and `cargo test` (368 tests, 0 failed). All passed.

- Unit tests in `src/codex.rs` use a fake runner whose call can hang, and the fake clock. They check: no tick waits; a hung call is killed after 60 seconds and tried again with the lines that arrived meanwhile; retries start 1, 2 and 4 seconds later, not 1 ms before; a success resets the failure count; sleep kills a running call at once and reports the lines as not delivered; a normal stop waits for a running call, keeps the gap and the retries, and kills a hung call after 60 seconds.
- `tests/to_codex.rs`: with a fake `codex queue` that hangs and starts a helper, `cq sleep` stops the watcher with exit 7 within 5 seconds, and neither the call nor its helper runs on. Before the change, this test failed: the watcher did not exit.
- Not verified: the heartbeat during a hung call (the loop that writes it is the same one that noticed sleep, but no test waits 30 seconds for it); a real `codex queue`; macOS and Linux at run time.

## cq-top Antigravity desktop app rows on Windows, 7 November 2026

The Sessions screen reads the Antigravity desktop app's conversations (issue #71, see [cq-top](CQ-TOP.md#codex-and-antigravity-rows)). Checked on Windows 11 with `cargo test --workspace` (336 tests, 0 failed; 68 in cq-top), `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all --check`. All passed.

- The desktop app's `~/.gemini/antigravity/conversation_summaries.db` was opened read-only from a copy. Its `conversation_summaries` table has the same 21 columns as the CLI's, and `search_schema_version` is 3 in both. Only counts, times, `source` and `status` values were read, never titles, previews or summaries.
- The app's database also listed every CLI conversation, with the same ID, step count and modified time, no title, and `source` `CORTEX_TRAJECTORY_SOURCE_CLI`. Its own conversation had an empty `source`, as the CLI's rows do in the CLI's database.
- The app's `conversations/` folder holds one SQLite file per conversation, with protobuf steps. It is not read.
- Unit tests in `tools/cq-top/src/sessions/agents.rs` and `sessions.rs`: both databases, either one alone, CLI conversations listed by the app shown once as `gemini` rows, and an app database without a `source` column, without the table, or not SQLite, which gives no app rows and leaves the CLI's rows.

Not verified: the rows in a real terminal while the desktop app runs; macOS and Linux paths.

## Sandbox writes to the default root on Windows, 6 November 2026

A finding from live use on Windows 11, not a test of a cq change. See [Check that agents write the root for real](SETUP.md#check-that-agents-write-the-root-for-real).

- Claude Code's Bash tool ran in a sandbox that redirected writes under `%LOCALAPPDATA%` (`C:\Users\<user>\AppData\Local`) into a private overlay.
- Later Bash commands in that session saw the files. PowerShell and other programs did not. Whether other sandboxed sessions shared that copy was not checked.
- Writes under the project's working folders were real.
- A queue root at the default `%LOCALAPPDATA%\cq` therefore split into separate copies. Agents that ran `cq` through such a sandbox saw one queue. Real programs (watchers started elsewhere, Codex, `cq-top`) saw another.

Not checked:

- Whether this happens on every Claude Code install, or only with some sandbox settings.
- Whether two sandboxed sessions share one private copy.
- macOS and Linux.

## Root config.toml and the watcher script on Windows, 6 November 2026

`config.toml` in the queue root (see [Configuration](SETUP.md#configuration)) and `examples/start-watchers.ps1` (see [Watchers](WATCHERS.md)). Checked on Windows 11 with `cargo test --workspace` (330 tests, 0 failed), `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all --check`. All passed.

- Unit tests in `src/config.rs` (8 tests): every key is read; a relative `rules` path is joined to the root and an absolute one is kept; empty text and empty values give no settings; an unknown key is named in the warning and the other keys still apply; a wrong type or an unknown zone drops only that key; bad TOML ignores the whole file and gives the line; the order is environment variable, file, build default.
- `tests/config.rs` (8 tests then) runs the real `cq` against temporary queue roots. `tz` and `tz_label` from the file set the local time unless `CQ_TZ` and `CQ_TZ_LABEL` are set; `--help` shows the file's zone; the `session-start` reminder names the file's `rules` path unless `CQ_RULES` is set; with an unknown key, `list`, `watch`, `status`, `init` and `send` run as usual, each prints one warning line that names the file and the key, and the other keys still apply; a wrong type or an unknown zone gives a warning, the other key still applies and `CQ_TZ` still wins; bad TOML and a duplicate key ignore the whole file with a warning that gives the line; `session-start` prints the warning only with `--debug`; a missing or empty file changes nothing and prints nothing.
- The build-time defaults (`CQ_RULES_PATH`, `CQ_DEFAULT_TZ`, `CQ_DEFAULT_TZ_LABEL`) are set at compile time, so only the unit test checks their place in the order.
- The script was parsed with PowerShell 7.6 (0 errors). Its config checks were run against bad configs, and its output against a fake `cq` that echoes its arguments and exits 3. Six watchers were run against a fake `cq` that prints a start line, waits 5 seconds, then prints a done line: all six started within 0.1 seconds. Before the fix, the sixth started only after the first five ended, because `Start-ThreadJob` runs at most 5 jobs by default. It has not been run with real watchers, and closing the window or pressing Ctrl+C was not tested.

## Antigravity CLI findings on Windows, 6 November 2026

Found on Windows 11 with a real `agy`. Each finding starts with its scope.

- **Background command, one manual test.** An open interactive `agy` session started a shell command in the background and ended its turn. When the command finished, the session woke by itself and replied. Not yet tried: a long-running `cq watch` as the background command, and the Antigravity desktop app.
- **`agy agentapi send-message`, tried from outside `agy`.** The command needs the address of a running language server (`ANTIGRAVITY_LS_ADDRESS`) and a CSRF token. `agy` gives that token only to processes that it starts. Called from outside `agy`, it failed. So a watcher outside the session cannot use it.
- **Conversation stores.** The CLI and the desktop app keep separate conversation stores under `~/.gemini`. The desktop app's summary database also lists CLI conversations. Not known: whether `agy --conversation` can resume a conversation from the desktop app.
- **Hooks, read in the docs only.** The hooks docs bundled with the CLI describe 6 events, each given JSON on stdin with camelCase field names. No hook was tested with `cq`. What this means for `cq` is in [Antigravity setup](agents/ANTIGRAVITY.md#what-else-is-known).

## Antigravity CLI live use on Windows, 6 November 2026

Live use of `cq watch --to-agy` with a real `agy` on Windows 11. The automated tests, with a fake `agy`, and the hand tests of the `agy` command are in [Antigravity CLI wake](#antigravity-cli-wake-on-windows-6-november-2026).

- A test name's watcher woke a throwaway conversation. The turn ended with status `SUCCESS` after 22 seconds. That conversation had no queue rules, so it did not claim the message.
- A worker conversation with the queue rules in its context: one turn started 3 seconds after the message was sent and ended after 58 seconds. The message was claimed and done.
- A second message was sent while the same conversation was also open in an interactive `agy` window. The print-mode turn claimed and finished it. The open window did not show that turn. About 5 minutes later, the interactive session exited with `Read loop ... context canceled`. After it was reopened, the conversation history included the print-mode turn. The cause of the exit is not known.
- The `duration_seconds` value that `agy` reported did not match the turn's wall time: for example, 3600 for a 22-second turn. `cq` only logs this value.
- No way is known to send a prompt into an `agy` session that is already open. The CLI help was checked: `remote-control` and `acp` do not offer it. `agy agentapi send-message` was tried later: see [Antigravity CLI findings](#antigravity-cli-findings-on-windows-6-november-2026).

Not tested: the Antigravity desktop app with `cq`; a long run; macOS and Linux.

## Codex CLI with the native watcher on Windows, 3 and 6 November 2026

Live use with real agents on Windows 11: interactive Codex CLI chats, each woken by its own `cq watch --to-codex` watcher.

- 3 Nov 2026: two interactive Codex CLI chats each had their own native watcher. Each chat woke by itself on a queued message and handled it: one in 38 seconds, one in 2 minutes 23 seconds.
- 3 Nov 2026, after about 50 minutes idle: both chats marked a message done within 19 to 25 seconds. Neither watcher sent a "has not taken" warning. An idle time of several hours was not tested.
- 6 Nov 2026: a PC restart closed the CLI chats. The watchers were started again. They queued checks that nothing took, and each sent the `NAME: Codex chat has not taken a queued check` warning, as designed. Then `codex resume THREAD_ID` was run for each chat, and the chats took the waiting messages.

Not tested: macOS and Linux.

## Antigravity CLI wake on Windows, 6 November 2026

`cq watch --to-agy` (experimental, see [Commands](COMMANDS.md#wake-an-antigravity-cli-conversation)). Checked on Windows 11 with `cargo test --workspace` (315 tests, 0 failed), `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all -- --check`. All passed.

The `agy` command that the watcher runs was tested by hand on Windows on 6 November 2026, before the watcher was written:

- `agy --conversation CONVERSATION_ID -p PROMPT --output-format json` prints one JSON object with `conversation_id`, `status` (`SUCCESS`), `response`, `duration_seconds`, `num_turns` and `usage`. A line `root agent idle; waiting for 1 background task(s) to finish` can come before it.
- `--conversation` resumes the conversation from any folder. The turn's workspace stays the conversation's own.
- A print-mode turn ran `cq --version` without a permission prompt.
- Turns took 4 to 80 seconds, and up to about 3.5 minutes.
- Two print-mode turns on one conversation at the same time both succeeded.

Tests, all with a fake `agy`; no test runs the real one:

- Unit tests in `src/agy.rs` (16 tests) use a fake runner and the inbox's fake clock. They cover: one turn per 2-second batch, with the fixed prompt; lines during a turn give one turn after it; `CQ-WAKE` and `CQ-SLEEP` start nothing; held lines are dropped when asleep, and a normal stop starts a last turn, but not while a turn runs; retries 1, 2 and 4 seconds apart, then exit 11; a success resets the failure count; a failed start is retried; another conversation is not retried, whatever the exit code or status; a turn past the time limit is stopped and retried; usage errors for an empty or multi-line conversation ID and an empty prompt; the JSON is found after other lines; a non-zero exit, no JSON or a status other than `SUCCESS` fails; the summary and the failure reasons never hold the `response` or other stdout text, also with a cut-off JSON result; each turn gets new output files; output files over 30 minutes old are deleted, and other files are kept.
- `tests/to_agy.rs` (13 tests) runs the real `cq` against a temporary queue root and a fake `agy` (`tests/support/fake_agy.rs`) that records its arguments. The tests check: two waiting messages give one turn, and a later message a second; the arguments are exactly `--conversation ID -p PROMPT --output-format json`, and no subject, body, sender name or ID reaches them; the `response` text is never printed; the temporary output files are removed; old `cq-agy-*` output files in the temp folder are deleted at start and after each turn, and other files are kept; `cq sleep` stops the watcher with exit 7; a name asleep at start exits 7 with no turn; `--agy-prompt` replaces the prompt; a non-zero exit, a status other than `SUCCESS` and no JSON each give 4 turns, then exit 11; another `conversation_id` gives 1 turn, then exit 11; a slow turn does not block the watcher, messages during it give one more turn, and `cq sleep` stops the watcher within 3 seconds while a turn runs; bad flag combinations exit 64, `--codex-check-seconds` with `--to-agy` among them; the record is `members/agy-NAME` with mode `agy`, `CQ_SESSION_ID` sets the key, and `cq status` shows `mode=agy`; `cq session-start` for an `agy` key says not to start a watcher, both while the watcher runs and after it stops; `agy` gets `CQ_ROOT` but none of the session variables. Two tests run the turn runner directly with a fake `agy` that starts a descendant: the time-limit kill ends the descendant too, and a turn whose watcher stops runs on with its descendant. The fake `agy` fails if `CLAUDE_CODE_MESSAGING_TOKEN` reaches it.
- cq-top: `--to-agy` in a process's arguments and an `agy` record show the mode `agy` and the agent `gemini`; the conversation ID is read from `--to-agy ID` and `--to-agy=ID`; an `agy -p` turn is not counted as a conversation's process.

Not verified by these tests: `cq watch --to-agy` with a real `agy`; a turn while the same conversation is open in an interactive `agy --conversation CONVERSATION_ID`. Both were later tried in live use: see [Antigravity CLI live use](#antigravity-cli-live-use-on-windows-6-november-2026). Also not verified: a long run; macOS and Linux at run time.

## Monitor tasks and the idle alert on Windows, 6 November 2026

`cq turn-end` no longer counts a task of `type` `monitor` as background work (issue #50). In live use, a session's `background_tasks` held Monitor tasks with no command that Claude Code had armed by itself, so no idle alert was sent for it. Checked on Windows 11 with `cargo test --workspace` (289 tests, 0 failed), `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`. All passed.

- Unit tests in `src/idle.rs`: a running Monitor task does not count, with a `cq watch` description, with another description, or with none; a running subagent, or a shell task that is not the watcher, next to a Monitor still counts.
- `tests/idle.rs`: a Monitor next to the watcher records the turn end; a Monitor next to a subagent records nothing.
- Not tested live: a session with a Monitor task that gets the alert.

## Watcher status and exit log on Windows, 4 November 2026

`cq status` and `CQ_ROOT/watch-exits.log` (see [Watcher status and exit log](COMMANDS.md#watcher-status-and-exit-log)). Checked on Windows 11 with `cargo test --workspace` (286 tests, 0 failed), `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all --check`. All passed.

- `tests/status.rs` (7 tests) runs the real `cq` against temporary queue roots, with no session key for `cq status`. It covers: `stopped` (exit 10) with no pid file; `running` (exit 0) with the watcher's process ID and the mode from its `members/` record; `asleep` (exit 7) after `cq sleep`, then `stopped` after `cq wake`; a pid file with no heartbeat and with a 300-second-old heartbeat; a bad name (exit 5).
- The same file covers the log: one line on `--max-seconds` (exit 0) and on sleep (exit 7); no line for a start refused with exit 5 or asleep at start; after `--takeover`, a line for the old watcher written by the new one; after a kill, a `previous watcher ended without logging` line with the old watcher's last heartbeat; a log over 1 MiB renamed to `.old`.
- Unit tests in `src/exitlog.rs` cover the line format and quoting, and the rename. `concurrent_appends_rotate_once_and_keep_every_line` starts 64 writers at once on a full log, 10 times: each time the log is renamed once and every line is kept whole. Without the lock it failed in the first round. `an_exit_that_cannot_lock_writes_nothing_and_keeps_its_pid_file` holds the lock past the wait and rotates the log meanwhile: the waiting exit writes nothing to either file and keeps its pid file.
- `watch::tests::a_logged_console_or_panic_exit_is_not_logged_again_on_restart` writes the exit line from a console event and from a panic, then runs the start-up check: no `previous watcher ended without logging` line follows.

Not verified: the Windows console events (Ctrl+C, Ctrl+Break, close, logoff, shutdown) were not sent to a watcher; the signal lines on macOS and Linux; the Unix code was not compiled, because the bundled SQLite needs a C cross-compiler.

## Claude Code CLI with nobody typing on Windows, 29 October 2026

Live test L3 from the [spec](SPEC.md) ([#4](https://github.com/niklasrichardson/session-queue/issues/4)): send 25 tasks over the queue with no human typing.

- 29 Oct 2026, 11:22 to 12:00 UK: one Claude Code CLI session (2.1.303, Windows, auto mode) in inbox mode answered 25 of 25 tasks. Nobody typed after the folder trust prompt at start.
- A script sent the tasks from two sender names, about 95 seconds apart. Send to reply took 7 to 15 seconds (average 9.5).
- Tasks 11 to 25 went past the limit of 10 in a row on Claude Code's own cross-session messages, with no change. None was rejected, and none went to the dead letter queue.

Not checked: the receiving session's screen for a cap notice. A cap would have stopped the replies, and none stopped.

## macOS, 29 October 2026

Reported in [#1](https://github.com/niklasrichardson/session-queue/issues/1). Machine: macOS 26.7.1, Apple silicon, Rust 1.99.1, at commit 8565c92. Setup followed [Setup](SETUP.md).

Passed:

- `cargo build`, `cargo fmt --check` and `cargo clippy --workspace --all-targets -- -D warnings`.
- `cargo test --workspace`: every suite except `tests/dispatch.rs`, including the watcher, inbox, sleep and `to_codex` suites and cq-top (51 tests).
- `cargo install` for `cq` and cq-top, and `cq init` with the default root, which has a space in its path.
- A manual smoke test of `send`, `watch`, `claim`, `done --reply` and `list` in a temporary root.
- `cq watch --takeover` stopped the old watcher for the same name.
- Inbox mode in the Claude desktop app's Code tab: the watcher posted the `CQ-NEW` line into the session, and posted the stopped notice after SIGTERM.
- The local time label in `CQ-NEW` lines.

Failed or intermittent:

- `tests/dispatch.rs`: 2 to 5 tests fail on each run, a different set each time, all with `Codex timed out after 1s`. With `--test-threads=1`, one run had 4 failures and the next passed 13 of 13. The likely cause, not yet confirmed, is the macOS first-run check of the freshly built fake Codex binary.

Not checked on macOS: two Claude Code sessions handing tasks back and forth live; the Monitor fallback under the real Monitor tool; the `cq done` stdin check beyond the tests; the SessionStart hook with a bare `cq` (see [After `/clear` or a restart](agents/CLAUDE-CODE.md#after-clear-or-a-restart)); Codex chats and `cq dispatch` with a real Codex; the cq-top screens in a real terminal ([#17](https://github.com/niklasrichardson/session-queue/issues/17)).

## Rejection notices, list and requeue, 29 October 2026

`cq done --reject` notices for info and result messages, `cq list --rejected` and `cq requeue` ([issue #20](https://github.com/niklasrichardson/session-queue/issues/20), see [Rejections](COMMANDS.md#rejections)). Checked on Windows 11 with `cargo test --workspace` (197 tests after merging main, 0 failed; 51 in cq-top), `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`. All passed.

- Integration tests in `tests/rejected.rs`: the notice for an info and for a result (ID, subject, reason, `reply_to`, hops, no original body); a task still gets only its `rejected` result; rejecting a notice or a `rejected` result sends nothing; `PAUSE` and the hop limit block the notice but not the reject (exit 0, stderr warning); a 20 KB reason is cut to the body limit; `cq list --rejected` in both directions, with no bodies, and exit 64 with `--stale-minutes`, `--overdue` or the overdue limits; `cq requeue` keeps the ID, removes the reason file, and refuses messages outside the session's own `rejected/` (exit 6) or a path as an ID (exit 5); a running watcher announces a requeued message again, also when the claim, reject and requeue all happen between two scans; `cq requeue` waits for the recipient's claim lock; on Windows, a requeue that cannot set the message's time exits 70 and leaves it in `rejected/`. The three regressions (requeue between scans, claim lock, requeue time) failed before their fixes.

Not verified: live use by queue sessions; macOS and Linux.

## Overdue task warnings, 29 October 2026

`cq list --overdue`, the coordinator's `CQ-OVERDUE` line and the cq-top overdue marks ([issue #21](https://github.com/niklasrichardson/session-queue/issues/21), see [Commands](COMMANDS.md#overdue-tasks)). Checked on Windows 11 with `cargo test --workspace` (184 tests after merging main, 0 failed; 51 in cq-top), `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check`. All passed.

- Unit tests in `src/overdue.rs` (12 tests): a scan that meets a claim between its rename and its time update waits for the claim lock and does not report the task; on Windows, a claim lock that cannot be opened skips the claimed task; with no claim lock, the claimed time is trusted and no lock is created; the defaults; the limits at 29:59 and 30:00 unclaimed, and 119:59 and 120:00 claimed; only `task` messages count; the variables, empty values, bad values and flags; the line format; a scan that skips done, dead-lettered, `info` and young messages; a scan under `PAUSE`; one task going from unclaimed to claimed to finished.
- `tests/overdue.rs` (10 tests) runs the real `cq` against a temporary queue root. It checks: overdue tasks in two inboxes, unclaimed and claimed, with no bodies and nothing moved; `cq list --overdue` under `PAUSE`; flags win over variables; bad values and flag combinations exit 64; a coordinator's watcher prints one `CQ-OVERDUE` line per task, does not repeat them after a restart, reports a new one, and forgets a finished one; other watchers print none; no `CQ-OVERDUE` under `PAUSE` until it is removed; a bad limit stops a coordinator's watcher with exit 64 before it takes the name; a failed `--to-inbox` post (exit 8) leaves the tasks unmarked, and the next watcher reports them; a claim restarts the clock; on Windows, a claim that cannot set its time puts the message back and exits 70.
- cq-top (3 tests): a snapshot marks overdue tasks from the files' modified times, including under `PAUSE` and with tighter limits; in every theme the header count, the In flight mark and the Flow worker column use the theme's warning colour; the dashboard note and chip.

Not verified: a coordinator session acting on `CQ-OVERDUE` lines live; `CQ-OVERDUE` through `--to-inbox` in a real session; macOS and Linux at run time.

## cq-top screen order and Flow screen, 29 October 2026

Screens reordered to Overview, Sessions, Flow, Rejected, and the Flow screen restyled (see [cq-top](CQ-TOP.md#flow-screen)). Checked on Windows 11 with `cargo test --workspace` (154 tests, 0 failed; 44 in cq-top), `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check`. All passed.

- Unit tests in `tools/cq-top/src/main.rs`: the screen order on the tab bar, for the number keys and for next and previous; saved view files with screen names still load; pairs sort by count, then newest; the Workers table joins watchers and reply times. Render tests use ratatui's `TestBackend` with fake data: the Flow screen in every theme at 100 columns (figures, a Braille graph, header rows, names in separate columns, no message text), smaller sizes down to 1x1 without a panic, the columns kept at 60 columns, and the empty state.
- `cq-top --html` and `--html-screens` ran read-only against the live queue root, writing only to a temporary folder. The Flow export showed separate name columns and no message text.

Not verified: the keys pressed in a real terminal; the screens at run time on macOS and Linux.

## Codex wake on Windows, 28 October 2026

`cq watch --to-codex` (experimental, see [Commands](COMMANDS.md#wake-a-codex-chat)). Checked on Windows 11 with `cargo test --workspace` (149 tests, 0 failed), `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check`. All passed. `cargo clippy -p cq --all-targets -- -D warnings` also passed for `aarch64-apple-darwin` and `x86_64-linux-android` (a compile check of the Unix code; nothing ran).

- Unit tests in `src/codex.rs` (24 tests) use a fake runner and the inbox's fake clock. They cover: one call per 2-second batch, with the fixed prompt; `CQ-WAKE` and `CQ-SLEEP` give no call; the 5-second gap; held lines are dropped when asleep and queued on a normal stop; retries 1 and 2 seconds apart; exit 9 after 4 tries; usage errors for an empty or multi-line thread and an empty prompt. For the look-up in a fake Codex queue database: the item ID from the `Queued message` line; a pending item, also one still in the WAL, gives one "has not taken" line after the wait and never again for that item; that warning goes once as an `info` message to each coordinator, with the thread, the wait and the unclaimed count, never to the watcher's own name, once to a name listed twice, not at all without coordinators; a check queued only for a warning sends none when it stalls, so two unloaded Codex coordinators do not warn each other in a loop, but a batch with a real message still does; and a send refused by `PAUSE` leaves the line and the watcher running; a consumed item, a missing file, another schema or a file that is not a database gives no line; the missing file is not created; a zero wait turns the look-up off; the SQLite home comes from the root `sqlite_home` (also as a quoted key, not one in a table), then `CODEX_SQLITE_HOME`, then the Codex home; a `sqlite_home` line or a table-looking line inside a multi-line string is not read; a `config.toml` that is not TOML, or a `sqlite_home` that is not a string, falls back to the next source; a writer holding an exclusive lock makes the look-up fail within the 1-second busy timeout, with no line and no error; a writer that waits up to 5 seconds for a lock, as Codex does, commits all 50 inserts while look-ups run, and the test prints how many inserts had to wait.
- `tests/to_codex.rs` (13 tests) runs the real `cq` against a temporary queue root and a fake `codex` (`tests/support/fake_codex_queue.rs`) that records its arguments. The tests check: two waiting messages give one call, and a later message a second; the arguments are exactly `queue --thread THREAD --message PROMPT`, and no subject, body, sender name or ID reaches them; one stdout line per call; `cq sleep` stops the watcher with exit 7 and no call; a name asleep at start exits 7 with no call; `--codex-prompt` replaces the prompt; `--codex-resume` adds `--resume` after the other arguments, and shows the warning of a queued call on stderr; a non-zero exit, and exit 0 without `Queued message`, each give 4 calls then exit 9; bad flag combinations exit 64; the record is `members/codex-NAME` with mode `codex`, and a Claude Code session's own record is kept; `CQ_SESSION_ID` sets the key; `cq session-start` for a `codex` key says not to start a watcher, both while the watcher runs and after it stops; with `--codex-check-seconds 1`, an item still in a fake `queue_1.sqlite` in `CODEX_HOME` gives one "has not taken" line and a consumed one none; a missing database gives no line, the watcher keeps going, and `--debug` says why once; the database is found in a SQLite home apart from `CODEX_HOME`, through `sqlite_home` in `config.toml` (over a decoy `CODEX_SQLITE_HOME`), through `CODEX_SQLITE_HOME`, and through `--codex-queue-db`. Every test sets `CODEX_HOME` to a temporary folder, so no test reads the real Codex database.
- cq-top: a `codex` record and `--to-codex` in a process's arguments show the mode `codex`.

Live on Windows 11: on 28 Oct 2026, `cq watch --to-codex` woke two idle Codex Desktop chats, which each claimed a queued message within about 6 seconds; on 29 Oct 2026, a review task round trip (send, wake, claim, reply) took 52 seconds. When this entry was written, the native watcher was not tested with an interactive Codex CLI chat (`codex queue` alone woke one, see [issue #12](https://github.com/niklasrichardson/session-queue/issues/12)). It was on 3 Nov 2026: see [Codex CLI with the native watcher](#codex-cli-with-the-native-watcher-on-windows-3-and-6-november-2026). Not verified: a message queued while the Codex app is closed ([issue #25](https://github.com/niklasrichardson/session-queue/issues/25)); a long run; macOS and Linux at run time.

## Inbox mode on Windows, 28 October 2026

`cq watch --to-inbox` (experimental at the time; now the default for Claude Code, see [Commands](COMMANDS.md#watch-into-the-inbox)). Checked on Windows 11 with `cargo test --workspace` (127 tests, 0 failed), `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`. All passed. `cargo clippy --all-targets -- -D warnings` also passed for `aarch64-apple-darwin` and `x86_64-linux-android` (a compile check of the Unix code; nothing ran).

- Unit tests in `src/inbox.rs` (10 tests) use a fake transport and a fake clock, so nothing sleeps. They cover: the auth line first and the message line's shape and key order; escaping of quotes, newlines, backslashes and Unicode in the content; missing or empty variables (exit 64); a 2-second batch; the 5-second gap; a batch over 50 lines split in two; the stopped message for `--max-seconds`, asleep and an error, with held lines in the same message; retries 1 and 2 seconds apart; and exit 8 after 4 tries, with no token in the error.
- `tests/inbox.rs` (10 tests) runs the real `cq` against a temporary queue root and a fake inbox: a named pipe made with `CreateNamedPipeW` in the test. The tests check: a waiting message in the first post; a later message in a second post at least 5 seconds after the first; `cq sleep` gives one message with `CQ-SLEEP` and the asleep line, then exit 7; `--max-seconds 1` gives a stopped message and exit 0; a watcher that finds the name taken posts the exit 5 error; an address where nothing listens gives exit 8 after about 9 seconds; and missing variables give exit 64. For `cq session-start` after `/clear`, they check: a running inbox watcher is kept; a stopped one is restarted in the background; a Monitor watch replaces the inbox mark, and an older record gets the Monitor reminder; and liveness comes from the pid file and a heartbeat under 90 seconds (a half-written heartbeat uses its modified time), with no lock file made; a coordinator's `CQ-OVERDUE` line that goes out only in the stopped message (an early `--max-seconds 1` stop) is saved to the marker, and a restarted watcher does not repeat it. No test prints the token, and none writes to stdout.
- `Env::cmd` in the tests now removes `CLAUDE_CODE_MESSAGING_SOCKET` and `CLAUDE_CODE_MESSAGING_TOKEN`, so a test run inside Claude Code can never post into the session that runs it.

Verified later: a real Claude Code inbox, in daily use by every Claude Code session since 28 Oct 2026; and a long run, one watcher for about 14.5 hours ([Inbox mode long run](#inbox-mode-long-run-on-windows-29-to-30-november-2026)). On this date, the owner's earlier live test used a separate script.

Not verified: macOS and Linux at run time (the Unix socket test compiles but has not run); a stopped message after SIGTERM from `--takeover`; how the desktop app treats a long-running background Bash command.

## Idle alerts from a Stop hook on Windows, 30 October 2026

[Issue #50](https://github.com/niklasrichardson/session-queue/issues/50): `cq turn-end` and the idle check in `cq watch`. Checked on Windows 11 with `cargo test --workspace` (263 tests, 0 failed), `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`. All passed.

- Unit tests in `src/idle.rs` cover the decision: wait before `--idle-after`; alert after it; a final write inside the 30-second settle time still alerts; a write after it cancels; a missing transcript cancels; a watcher that starts late decides from the modified time alone.
- They cover the new-turn check: a `user` entry added 10 seconds after the turn end, inside the settle time, cancels; only `assistant` and `system` entries added still alert; a line with no newline is skipped; a transcript that shrank, cannot be read or grew by more than 1 MB cancels.
- They cover the hook input: `cq watch` and `cq.exe` watchers at any path and in quotes, with redirections such as `2>&1`, are exempt; a watcher with other work after it (`&&`, `||`, `|`, `;`, `&`, `$(`, `<(`, `>(`, a backtick, a line break) counts; `grep "cq watch"`, `echo cq watch`, other `cq` commands, and tasks with no command (a subagent described "review cq watch races", a Monitor; changed on 6 November 2026: a Monitor no longer counts) count as background work; a finished task; the field absent.
- They cover the locks and outcomes: `cq turn-end` writes and removes nothing while the marker lock is held; a check skips while the lock is held, and decides again on a marker replaced meanwhile; a failed removal is tried again with no send; a line delivered after the turn end cancels it, and one delivered before does not; in `src/watch.rs`, a fake sink that ends a new turn while it delivers, before it returns, leaves that turn end in place, for a line delivered at once and for one held until a tick; a recent alert; a failed send tried 3 times; the marker's 4 fields.
- `tests/idle.rs` runs `cq turn-end` with Stop hook JSON on stdin, and `cq watch` with planted turn ends: the marker holds only the time, generation, transcript path and length; input whose first byte comes 300 ms late is still read; background work, and a watcher task with no command, record nothing; a restarted watcher alerts once and prints nothing; a busy transcript and a recent turn end send nothing; a `CQ-NEW` line cancels the turn end; `--idle-after 30s` exits 64.
- Turn-end times are planted in the past, not waited for.

Not verified: the Stop hook in a live Claude Code session, its `background_tasks` field in practice (including whether a Monitor watcher has a command), the transcript entry types Claude Code writes after the hook, and how long it writes to the transcript after the hook.

## Idle alerts on Windows, 29 October 2026

[Issue #50](https://github.com/niklasrichardson/session-queue/issues/50): `cq idle-alert`. Checked on Windows 11 with `cargo test --workspace` (214 tests, 0 failed), `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`. All passed.

- `tests/idle.rs` (10 tests) runs the command with hook JSON on stdin and temporary queue roots. It covers: a listed worker sends one `info` message to its lead with the fixed subject and body and nothing from the hook input, and records the time; an unlisted name and a missing `idle-alerts`; no member record and no session key; once per hour, and `--every`; a sleeping name; `PAUSE` refuses the send and nothing is recorded; malformed config lines; `--debug`, and exit 64 for a bad `--every`; a held lock sends nothing; 8 hooks started at once send one alert. That last test makes each hook wait 500 ms between its check and its send (hidden `--hold-ms`); with the lock removed, it failed (4 alerts).
- The interval is tested by writing an older time to `idle/<name>`, not by waiting.

Not verified: the `Notification` hook with matcher `idle_prompt` in a live Claude Code session, and the documented 60-second timing of `idle_prompt`; macOS and Linux.

## Sleep and wake on Windows, 28 October 2026

Stage 1 of [issue #7](https://github.com/niklasrichardson/session-queue/issues/7): `cq sleep`, `cq wake`, exit 7, `CQ-SLEEP`, `CQ-WAKE` and the cq-top `asleep` display. Checked on Windows 11 with `cargo test --workspace` (112 tests, 0 failed), `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`. All passed.

- `tests/sleep.rs` (9 tests) uses temporary queue roots. It covers: a name sleeps and wakes itself; only a coordinator sleeps another name (exit 5 otherwise) and any name wakes; a root without `sleep/`; a watcher asleep at start exits 7 and writes no pid file; a running watcher exits 7 within 5 seconds of `cq sleep` and removes its pid file, and a new watcher takes the name after `cq wake`; `CQ-WAKE` for a coordinator only, once per message, only after 2 minutes, never for an awake name, and with no message moved; the `cq send` warning; `cq members` and `cq list`; and `cq session-start` for a sleeping name.
- The 2-minute rule is tested by setting the message file's modified time, not by waiting.
- `cq-top` tests check that a sleeping name is read with its folder, and that Overview, Sessions and both HTML exports show `asleep` and no stale warning.

Not verified: macOS and Linux; the `/cq-stop` and `/cq-start` skills in a live session; waking a session by a cross-session message; cq-top's Sessions row for a sleeping name in a real terminal.

## cq-top on macOS, 27 October 2026

`cq-top` is a read-only terminal view of the queue (see [cq-top](CQ-TOP.md)). It was built and checked on macOS 27.0.1 (Apple silicon) with Rust 1.99.1. No `cq` source file was changed. The root `Cargo.toml` gained a workspace table, so `cq-top` is a workspace member and a default member.

- At the repo root, the four required checks (cargo build, cargo fmt --check, cargo clippy --all-targets -- -D warnings and cargo test) passed: 70 tests in 7 test programs, no failures. 62 are the tests of `cq`, and 8 are the tests of `cq-top`.
- The `cq-top` tests read a temporary queue root and check that a snapshot moves no file. They check that `.reason.json` files are not counted as messages, that the last-hour count skips old queued and claimed messages and counts each message once, and that a bad heartbeat read keeps the last good value. They also draw both screens in all three themes into a test buffer. Each of these checks fails when its fix is removed.
- The program ran against a throwaway queue made with `cq init` and `cq send`. The Overview screen showed the two queued messages. A missing `CQ_ROOT` and a relative `CQ_ROOT` both printed `cq`'s own message and exited with code 70.
- An earlier standalone version of `cq-top` ran for about an hour beside four Claude Code sessions in the desktop app (Code tab) on the same Mac. Each session ran `cq watch` under the Monitor tool. It showed their heartbeats, claims and replies.

Not verified: the keys `b`, `Tab`, `1`, `2` and `t` were not pressed in a real terminal, and the saved view file was tested only through its read and write functions. I did not build `cq-top` on Windows or Linux. The maintainer tested the first commit on Windows 11 (see the pull request).

## Codex on Windows, 26 October 2026

The native dispatcher was built and tested in an isolated clone, with a separate build directory and TEMP/TMP inside that clone. No live queue was used.

- All four required checks passed: cargo build, cargo fmt --check, cargo clippy --all-targets -- -D warnings, and cargo test. The suite ran 66 tests with no failures.
- Thirteen native dispatcher integration tests use a compiled local fake Codex executable. They verify serial task handling, stdin transport, Unicode replies, no duplicate execution, sender rejection, non-task handling, invalid messages, failed/empty/oversized answers, agent rejection, timeout process-tree cleanup, unresolved completion refusal, shared watcher lock, PAUSE/resume, deferred completion, later arrivals, existing-job refusal before claim, PID/takeover, 30-second heartbeat cadence, forced dispatcher death and exit races.
- The session identity test verifies CQ_SESSION_ID precedence, empty-value fallback, sanitisation, the 64-character cap and membership lookup.
- A real read-only Codex CLI 0.162.0-alpha.2 task ran through the native cq dispatch command. It returned NATIVE CODEX ACK and delivered one correlated ok result.
- Earlier compatibility probes verified Git Bash quoted heredocs, native PowerShell 7.6.5 UTF-8 JSON pipelines, AGENTS.md loading and a bounded explicit app-server toolOutput bridge. One earlier headless run hit HTTP 429 and was reported as failed.

Not verified: native dispatcher execution on macOS/Linux, Ctrl+C handling in a foreground terminal, general tool-using write tasks, persistent app-server integration, long-running service operation, automatic recovery or exactly-once task side effects. Forced dispatcher death on Windows was tested: the kill-on-close Job Object stopped the agent and descendant. Unix SIGHUP handling compile-checked successfully for aarch64-apple-darwin; its conditional runtime test was not run here; Unix SIGKILL can still leave children. The dispatcher is a fresh-process worker; it does not wake an existing desktop/interactive CLI chat. Same-chat scheduled polling was tested separately, as described below.

### Review follow-up

The example rules are committed as docs/SESSION-RULES.example.md; the owner's private docs/SESSION-RULES.md stays ignored. Local findings, scratch/build folders and the test queue are ignored. Public documentation links were checked against the staged file list.

Windows regression tests passed for Job Object cleanup after forced dispatcher termination, timeout cleanup, stopping an already exiting agent, PID/watch takeover, heartbeat timing, PAUSE appearing during a run, and an existing job directory leaving the message unclaimed. The test fixture is rustfmt-formatted; its executable lives in the queue test's owned TempDir and is removed with that test.

One initial full run timed out on the continuous-worker test's five-second output deadline. The test now uses a fifteen-second non-performance deadline and includes process/state diagnostics. A separate three-second watcher-readiness assertion also failed; dispatcher test startup waits now consistently allow fifteen seconds, and fixture compilation happens before starting the lock-holder watcher. The final full suite passed. Process startup also checks that ResumeThread actually resumed a suspended thread instead of accepting a no-op on a running thread; the timeout's exact cause was not established.

The existing prune test also failed with its one-second watcher lifetime. It now waits for the prune outcome under a longer bounded watcher instead of measuring startup speed. No prune behaviour was changed. A later run exposed a real concurrent-claim failure: both processes returned exit 0. Claims now hold a per-recipient OS lock across the move/validation transaction; the existing two-claim regression verifies one exit 0 and one exit 1.

A real read-only Codex acknowledgement also passed under the Windows Job Object. No changes were made to the live queue, global settings or permissions.

### Same-chat scheduled polling and Claude interoperability

In the isolated Windows test root, a one-minute Codex desktop automation resumed the existing chat on schedule. Claude sent its test at 15:11:31 UTC; the scheduled trigger arrived at 15:11:45.720 UTC. Codex claimed the task and sent its reply at 15:12:17 UTC. Claude confirmed that its watcher woke on the result, then claimed and finished it with Unicode, dollar signs, backticks and the path literal intact. The automation was paused after success. An earlier Claude-to-Codex watch test also delivered a message, but required a later manual chat turn to process it; stdout alone did not wake Codex.

The first scheduled claim failed with Access is denied (os error 5), because the isolated root was outside the writable workspace. Approved escalation allowed the same claim to succeed. The queue root must be writable from the sandbox before unattended use. No global settings or filesystem permissions were changed.

Empty scheduled-run model-turn/usage cost is unverified: the only scheduled exchange had a pending task, and official scheduled-task guidance did not settle empty-check accounting. No controlled empty-run usage measurement was made. Use a longer interval than one minute for unattended operation until usage is checked. Unix runtime and long-running reliability also remain unverified. See [Waking Codex](agents/CODEX.md#waking-codex) for the route comparison.
