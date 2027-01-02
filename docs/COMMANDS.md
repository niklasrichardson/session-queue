# cq commands

Every command, its exit codes and the files it uses. Back to the [README](../README.md).

## Commands

Every command has `--help`. Message text never goes on the command line: `send` reads JSON from stdin (use a quoted heredoc, `<<'EOF'`) or from `--input FILE`. `done` reads JSON the same way, but only with `--reply` or `--reject`; without them it refuses input on stdin (exit 64, nothing moved).

| Command | What it does |
| --- | --- |
| `cq init` | Create the layout under `CQ_ROOT`. |
| `cq send --from A --to B --type task\|result\|info [--reply-to ID] [--parent ID] [--status ok\|failed\|rejected] [--input FILE]` | Read `{"subject": "...", "body": "..."}`, write the message, print its ID. When `B` is a session on [another computer](#remote-computers), the message is queued for the bridge. |
| `cq watch --as B [--takeover] [--max-seconds 1790] [--idle-after 5m] [--idle-every 1h] [--to-inbox \| --to-codex THREAD [--codex-bin PATH] [--codex-prompt TEXT] [--codex-check-seconds 60] [--codex-queue-db PATH] [--codex-resume] [--debug] \| --to-agy CONVERSATION_ID [--agy-bin PATH] [--agy-prompt TEXT] [--agy-broker --agy-allow-from NAME... [--agy-exchange DIR] [--agy-sandbox-sid SID]] \| --to-agy-session]` | Print one `CQ-NEW` line per new message. One watcher per name. While `B` is asleep, print `CQ-SLEEP` and exit 7 (a `--to-agy-session` watcher keeps running while asleep and wakes nothing). For a coordinator, also print `CQ-WAKE` lines (see [Sleep and wake](#sleep-and-wake)), `CQ-OVERDUE` lines (see [Overdue tasks](#overdue-tasks)), and `CQ-LOCK-ORPHAN` and `CQ-LOCK-STALE` lines (see [Locks](#locks)). `--to-inbox` posts the lines into the Claude Code session's own inbox instead, the default for Claude Code (see [Watch into the inbox](#watch-into-the-inbox)). `--to-codex` runs `codex queue` to wake a Codex chat instead, the default for Codex (see [Wake a Codex chat](#wake-a-codex-chat)). `--to-agy` runs an `agy` turn to wake an Antigravity CLI conversation instead (see [Wake an Antigravity CLI conversation](#wake-an-antigravity-cli-conversation)). `--to-agy-session` is started by an open Antigravity session and wakes that session, Windows and macOS; it takes only `--as` and `--takeover` (see [Session mode](#session-mode)). When `B` is listed in `CQ_ROOT/idle-alerts`, also send the idle alert after a turn end recorded by `cq turn-end`, once no activity is observed for `--idle-after` (see [Idle alerts](#idle-alerts)). |
| `cq dispatch --as B --codex FILE --workspace DIR --instructions FILE --allow-from NAME [--allow-from NAME ...] [--sandbox read-only\|workspace-write] [--timeout-seconds 600] [--once]` | Run one fresh Codex process per task, serially. See [Codex setup](agents/CODEX.md). |
| `cq claim --as B ID` | Move the message to `.processing/` and print its JSON. |
| `cq done --as B ID [--reply [--status ok\|failed] \| --reject] [--input FILE]` | Finish a claimed message. With no flag, sends no reply, and refuses (exit 64, nothing moved) if input is waiting on stdin. `--reply` reads `{"reply": "..."}` (tasks only); `--reject` reads `{"reason": "..."}` and tells the sender (see [Rejections](#rejections)). An answer to a session on [another computer](#remote-computers) is queued for the bridge. |
| `cq list --as B [--stale-minutes 60]` | List unclaimed, stale claimed and dead-lettered messages, oldest first. No bodies. Starts with a `HOLD by=... since=...` line for each remote computer that [pauses the queue](#remote-computers), then an `ASLEEP by=... reason="..."` line for each flag that keeps `B` asleep. A claimed message is checked under `B`'s claim lock, as for [overdue tasks](#overdue-tasks), so a claim in progress is never shown as stale. If that lock stays held for 1 second, or its file exists but cannot be opened or locked, claimed messages are not checked, and one line on stderr says so, for example `cq list: claimed messages not checked for B: the claim lock stayed held for 1s; run again`. It never creates the lock file. |
| `cq list --as B --rejected` | List the messages `B` rejected and the messages from `B` that others rejected, oldest first, with the reasons. No bodies. Cannot be combined with `--stale-minutes` or `--overdue`. See [Rejections](#rejections). |
| `cq list --as A --outgoing [--all]` | List the messages and control commands from `A` to [other computers](#remote-computers), oldest first, then a `TOTAL` line. No bodies. Finished ones show for 24 hours, with `--all` as long as they are stored. Cannot be combined with the other forms of `list`. |
| `cq requeue --as B ID` | Move a message from `rejected/B/` back to `inbox/B/`, with its original ID. See [Rejections](#rejections). |
| `cq list --overdue [--unclaimed-minutes 30] [--claimed-minutes 120]` | List the overdue tasks in every inbox, oldest first, then a `TOTAL` line. No bodies. Read only, and works under `PAUSE`. See [Overdue tasks](#overdue-tasks). |
| `cq leave --as B` | Forget which session owns `B` (remove its `members/` record). Exit 0 when there is none. |
| `cq members` | Print one `<session key> -> <name>` line per record, with ` (asleep)` after a sleeping name. A sleeping name with no record prints as `- -> <name> (asleep)`. |
| `cq sleep --as A B [--reason TEXT]` | Put `B` to sleep: write `sleep/B`. `A` may be `B` itself or a coordinator. |
| `cq wake --as A B` | Wake `B`: remove `sleep/B`, and the stop flags of remote computers for `B`. Any name may wake any name. Exit 0 when `B` was not asleep. |
| `cq status --as B` | Print one line saying whether `B`'s watcher runs: `running` (exit 0), `stopped` with the reason (exit 10), or `asleep` (exit 7). Reads only, and needs no session key: any session or the user may check any name. See [Watcher status and exit log](#watcher-status-and-exit-log). |
| `cq doctor [--as B] [--json]` | Check this install and its queue, and print `OK`, `WARN` or `FAIL` per check, with the fix. Exit 12 when a check fails; a `WARN` alone exits 0. Reads only, takes no lock, and works without a usable root and under `PAUSE`. See [Check an install](#check-an-install). |
| `cq lock take LOCK --as A --for TEXT [--owner]` | Take the named lock `LOCK`. Exit 0 when taken or already `A`'s, 1 when another name holds it (the holder is printed). Refused (exit 5) under `PAUSE`. `--owner` takes the user's hold; coordinators only. See [Locks](#locks). |
| `cq lock release LOCK --as A [--owner]` | Release `LOCK`. Exit 0 when released, 1 when it is not held or not `A`'s. |
| `cq lock status LOCK` | Print whether `LOCK` is free (exit 0) or held (exit 1), with the holder, time taken, `--for` text and age, and `orphaned` or `stale`. Reads only. |
| `cq lock wait LOCK [--max MINUTES]` | Wait until `LOCK` is free (exit 0), or still held at `--max` (exit 2). Reads every 15 seconds; sends nothing, takes nothing. |
| `cq lock list` | Print one line per held lock, with its holder. Reads only. |
| `cq lock break LOCK --as A --reason TEXT` | Break `LOCK`, whoever holds it, and log why. Coordinators only (exit 5). Exit 1 when it is not held. |
| `cq remote list [--json]` | Print one line per remote computer. Reads only. See [Remote computers](#remote-computers). |
| `cq remote show COMPUTER [TRANSFER_ID] [--json]` | Print everything the queue holds of one remote computer, without message texts, or one transfer with its text. Reads only. Exit 6 when it is not known. |
| `cq remote lift COMPUTER` | For the owner: end the pause that `COMPUTER` set. Asks for the computer's name in a terminal. Without a terminal it exits 5 and changes nothing. |
| `cq remote ask pause\|resume COMPUTER --as A [--json]` and `cq remote ask stop\|wake SESSION --as A [--json]` | Ask a remote computer to pause or resume its queue, or to stop or wake one of its sessions. Print the transfer ID. |
| `cq remote settle COMPUTER TRANSFER_ID --outcome OUTCOME` | For the owner: close a transfer whose outcome nobody knows, or drop a held result. Needs a terminal, as `lift`. |
| `cq remote clean COMPUTER` | For the owner: mark a computer as removed, and remove what is left of it. Needs a terminal, as `lift`. |
| `cq session-start [--debug]` | For the Claude Code SessionStart hook. Prints the rejoin reminder when this session owns a name, a "you are asleep" note when that name is asleep, else nothing. The text ends with a note that a subagent ignores it, because subagents share the host session ID. Always exits 0. |
| `cq turn-end [--debug]` | For the Claude Code Stop hook. When this session owns a name listed in `CQ_ROOT/idle-alerts`, record the turn end in `idle/<name>.turn-end` for the name's watcher. Records nothing when the hook input lists other running background work. A Monitor task does not count. Prints nothing and always exits 0. See [Idle alerts](#idle-alerts). |
| `cq idle-alert [--every 1h] [--debug]` | For the Claude Code Notification hook (matcher `idle_prompt`), or manual use. When this session owns a name listed in `CQ_ROOT/idle-alerts`, send its lead one fixed `info` message at once, at most once per `--every`. The desktop app does not send `idle_prompt`: use `cq turn-end` there. Prints nothing and exits 0. A bad `--every` value is a configuration error and exits 64. See [Idle alerts](#idle-alerts). |

Example:

```bash
cq send --from lead --to worker-a --type task <<'EOF'
{"subject": "Run the tests", "body": "Run `cargo test` in D:/Code/x and report failures."}
EOF
```

Reply to a task, or reject a message:

```bash
cq done --as worker-a 20261024T000615Z-lead-ab12 --reply <<'EOF'
{"reply": "cargo test passed."}
EOF

cq done --as worker-a 20261024T000615Z-lead-ab12 --reject <<'EOF'
{"reason": "Deploys are out of scope for this repo."}
EOF
```

Event line:

```text
CQ-NEW 2026-10-24T00:06:16Z (00:06 GMT) to=worker-a from=lead type=task id=20261024T000615Z-lead-ab12 subject="Run the tests"
```

The time is when the watcher saw the message: UTC first, then local time with its label, computed by `cq` (see `tz` and `tz_label` in `config.toml`, or `CQ_TZ` and `CQ_TZ_LABEL`, in [Setup](SETUP.md#configuration)).

## Rejections

[Issue #20](https://github.com/niklasrichardson/session-queue/issues/20). `cq done --reject` moves the message to `rejected/B/`, writes its reason file, and tells the sender.

- **Task.** The sender gets a `rejected` result: subject `Rejected: <subject>`, body the reason, `reply_to` the task's ID.
- **Info or result.** The sender gets an `info` notice: subject `Rejected: <subject>`, `reply_to` the rejected message's ID, and this body (the subject cut to 80 characters, the body cut to 20 KB):

  ```text
  worker-a rejected your info 20261024T000615Z-lead-ab12 (subject "Status").
  Reason: Sender not in scope.
  ```

- **No loops.** Rejecting a rejection sends nothing: not for a `rejected` result, and not for a notice (an `info` with a `Rejected: ` subject whose `reply_to` is a message from its recipient).
- **Send limits.** The notice goes through the same limits as `cq send`. If a limit or `PAUSE` blocks it, the reject still succeeds (exit 0, `reply=none`) and stderr says `cq: message <id> moved to rejected/B/, but <sender> was not told: <why>`. A task's `rejected` result is a reply, so a blocked one still exits 4.
- `done` prints the notice's ID as `reply=<id>`.

`cq list --as B --rejected` prints one line per rejected message, oldest first (by the time in the ID), then a total. `REJECTED-IN` is a message that `B` rejected (in `rejected/B/`). `REJECTED-OUT` is a message from `B` (by the sender in the file name) that another session rejected. `rejected=` is the time in the reason file, or `?` without one or when it is not a UTC time. It never prints bodies. It does not take `--stale-minutes` (exit 64).

```text
REJECTED-IN 2026-10-26T09:00:00Z (09:00 GMT) rejected=2026-10-26T09:01:12Z by=worker-a from=lead type=info id=20261026T090000Z-lead-ab12 subject="hello" reason="Sender not in scope."
REJECTED-OUT 2026-10-26T10:00:00Z (10:00 GMT) rejected=2026-10-26T10:00:40Z by=worker-b from=worker-a type=task id=20261026T100000Z-worker-a-cd34 subject="Deploy" reason="Deploys are out of scope."
TOTAL rejected_in=1 rejected_out=1
```

`cq requeue --as B ID` moves `rejected/B/ID.json` back to `inbox/B/`, for example after `B`'s allowed senders are fixed. The message keeps its ID and contents, so the watcher announces it again and `B` claims it as usual. Its modified time is set to now before the move, so overdue scans and `CQ-WAKE` count the wait from the requeue; if that fails, it exits 70 and moves nothing. The reason file is removed. It moves only from `B`'s own `rejected/` folder: for an ID anywhere else (another session's `rejected/`, the inbox, `.processing/`, `done/`), it exits 6 and moves nothing. It sends nothing to the sender, and `PAUSE` does not stop it. It prints `requeued id=<id> to=inbox/B/`.

## Sleep and wake

Stage 1 of [issue #7](https://github.com/niklasrichardson/session-queue/issues/7): manual commands only. Nothing puts a session to sleep by itself. The protocol is in [Protocol](PROTOCOL.md#sleep-and-wake).

```bash
cq sleep --as worker-a worker-a --reason "idle overnight"
cq wake --as lead worker-a
```

- `cq sleep` writes `sleep/<name>`: a small JSON file with `by`, `time` (UTC) and `reason` (null without `--reason`). It replaces an earlier one.
- A name may sleep itself. Only a coordinator may sleep another name; anyone else gets exit 5. Coordinators are listed one name per line in `CQ_ROOT/coordinators`, which the owner edits by hand. Blank lines and lines starting with `#` are skipped. Without the file, there are no coordinators.
- Any name may wake any name. Waking only costs tokens.
- While `sleep/<name>` exists, `cq watch --as <name>` prints one line and exits 7, at start or within 250 ms of the file appearing. It prints the line even under `PAUSE`, so the session does not re-arm. It releases its lock and removes its pid file as on a normal exit:

  ```text
  CQ-SLEEP by=lead reason="idle overnight"
  ```

  stderr: `cq watch: exiting: asleep`.
- A remote computer puts a name to sleep with a stop flag of its own, `bridge/stops/<registration>/<name>.json` (see [Remote computers](#remote-computers)). It counts like `sleep/<name>` everywhere. `cq wake` removes both. A flag that cannot be read counts too. When a watcher cannot look for these flags at all, for example because the folder cannot be listed, it says so once on stderr, prints no event line, keeps running and looks again every 250 ms. Other commands, such as `cq status`, count the name as asleep then.
- A watcher that stops for another reason (`--max-seconds`, a signal) looks once more. When the name is asleep by then, it stops as above, with exit 7. When it cannot look, it stops as it would have, with exit 0. In both cases it does not deliver event lines that it still holds (`--to-inbox`, `--to-codex`, `--to-agy`). The messages stay in the queue, and the next watcher announces them again.
- `cq send` to a sleeping name still delivers the message (exit 0) and prints `cq: <name> is asleep; wake it with /cq-start <name>` on stderr.
- A coordinator's watcher prints one `CQ-WAKE` line for each message that has been in a sleeping name's inbox for at least 2 minutes (`WAKE_AFTER` in `src/watch.rs`, by the file's modified time). It is a backup for when the sender did not wake the name. It prints each message at most once per watcher run, reports messages that have already waited 2 minutes when it starts, and checks every second. It never claims or moves the message. Under `PAUSE` it prints nothing, like `CQ-NEW`.

  ```text
  CQ-WAKE 2026-10-28T09:12:03Z (09:12 GMT) to=worker-a from=lead type=task id=20261028T091000Z-lead-ab12 subject="Run the tests"
  ```

## Idle alerts

[Issue #50](https://github.com/niklasrichardson/session-queue/issues/50). The lead hears when a chosen worker session has stopped working, without a timed check by the lead. Claude Code only: the hook setup is in [Claude Code setup](agents/CLAUDE-CODE.md#tell-a-lead-when-a-worker-is-idle).

`CQ_ROOT/idle-alerts` lists the workers, one `worker lead` pair per line. The owner edits it by hand:

```text
# worker lead
worker-a lead
```

- Blank lines, lines starting with `#`, and lines that are not exactly two valid names are skipped. When a worker is listed more than once, the first valid line wins.
Two ways send the alert. The Stop hook way works in the desktop app; `idle_prompt` does not fire there.

**Stop hook: `cq turn-end` and the watcher.**

- `cq turn-end` finds this session's name from its `members/` record, as `cq session-start` does. With no record, no listed name, a sleeping name, no `transcript_path` in the hook input, or a transcript it cannot read, it does nothing. It reads the hook input for up to 2 seconds in all, from the first byte to the end; input that is not complete by then counts as none.
- When the hook input has a `background_tasks` list with a task that is not finished, is not a Monitor and is not the `cq watch` watcher, it writes nothing and removes an older turn end: background work may wake the session later. The watcher is a task whose command runs `cq` or `cq.exe` (at any path, quotes allowed) with the first argument `watch`, and runs nothing else. A command with `&&`, `||`, `;`, `|`, a lone `&` (run in the background), `$(`, `<(` or `>(` (process substitution), a backtick or a line break is not the watcher, even when those characters are in quotes. A redirection such as `2>&1`, `> file` or `2>/dev/null` is allowed. A task with no command, such as a subagent, is never the watcher, whatever its description says. So a watcher run through a tool that reports no command blocks the alert. A task of `type` `monitor` never blocks the alert: Claude Code reports no command for it, and it can run for the whole session, either as a Monitor-mode watcher or as a Monitor that Claude Code arms by itself (for example for live updates). The cost: a session that waits on a Monitor is reported idle after `--idle-after`. When the field is absent, the background work is unknown, and it writes the turn end anyway. `session_crons` is not used: a scheduled wake that starts a new turn is detected like any new turn, from a new `user` entry in the transcript or a later transcript write.
- Otherwise it writes `idle/worker-a.turn-end`: a JSON object with a unique `generation`, the UTC `turn_end` time (with fractions of a second), the hook's `transcript_path`, and `transcript_len`, the transcript's length in bytes. Nothing else from the hook input or the transcript goes into it. It writes, or removes an older turn end, only under a lock on `idle/worker-a.turn-end.lock`. When that lock stays taken for 1 second, it changes nothing.
- The watcher for `worker-a` checks the file every 5 seconds, while the name is listed and `PAUSE` does not exist. It sends the alert as `cq idle-alert` would, once `--idle-after` (default `5m`, more than `30s`) has passed since the turn end with no activity observed. Activity is any of these:
  - a complete transcript entry with `type` `user` added after `transcript_len`: a new prompt, a tool result or a queued notification;
  - more than 1 MB added to the transcript;
  - a transcript that shrank, is missing or cannot be read;
  - a transcript modified time later than 30 seconds after the turn end.
- The watcher reads only the added bytes, at most 1 MB, and only each entry's `type`. It never keeps or prints transcript text. These checks use only the file and the transcript, so a restarted watcher decides the same way.
- Each line the watcher delivers (`CQ-NEW`, `CQ-WAKE`, `CQ-OVERDUE`, in any mode) wakes the session. The watcher records when it last delivered a line: written to stdout, or posted by `--to-inbox`, `--to-codex` or `--to-agy`. It cancels a turn end that is earlier than that time. `--to-codex` and `--to-agy` get only `CQ-NEW` lines (see below). While a line waits to be posted, the watcher sends no alert.
- Each check runs under the lock on `idle/worker-a.turn-end.lock`: the watcher reads the turn end, decides, sends and removes it while it holds the lock. When `cq turn-end` holds the lock, the watcher skips that check.
- The watcher removes the turn end after the alert is sent, after `Recent` (an alert within `--idle-every`, default `1h`), when it cancels it, or when the name is no longer listed or is asleep. When `idle/worker-a.lock` is taken or the send fails (a limit, I/O), it tries again after 90 seconds and 3 more minutes, then removes the turn end. When the removal fails, it tries the removal again on each check, and never sends for that turn end.
- The watcher prints nothing for this.
- Limits: a Stop hook does not run when the user interrupts a turn, and an API error runs `StopFailure` instead, so neither records a turn end. A session that waits on work the hook input does not report can be reported idle, at most once per `--idle-every`.

**`idle_prompt`: `cq idle-alert`.**

- `cq idle-alert` finds this session's name from its `members/` record, as `cq session-start` does. With no record, no listed name, or a sleeping name, it does nothing.
- Otherwise it sends the lead the message that `cq send --from worker-a --to lead --type info` would send, with the subject `worker-a is idle` and the body `Idle since 14:05 UK.` (the local time, as in `CQ-NEW` lines). The text is fixed: nothing from the session's work or the hook's input goes into it.
- After a send it writes the UTC time to `idle/worker-a`. It skips the alert while that time is less than `--every` ago (default `1h`; for example `--every 30m`). A time in the future does not count.
- Claude Code runs matching hooks in parallel. The check, the send and the record run under an exclusive lock on `idle/worker-a.lock`. A second `cq idle-alert` that finds the lock taken sends nothing and exits 0.
- Every `cq send` limit applies, and the alert counts towards them. When the send is refused (a limit, `PAUSE`) or fails, nothing is recorded, so the next idle tries again.
- It writes nothing to stderr without `--debug`. With `--debug` it prints the session key, the name and the result on one stderr line.

## Overdue tasks

A task is overdue when it has been unclaimed for 30 minutes, or claimed for 120 minutes without `cq done`. Only `task` messages can be overdue; `result` and `info` never are. The time is taken from the message file's modified time: when it arrived in the inbox, or when `cq claim` moved it to `.processing/`.

- **Limits.** Set them with `CQ_OVERDUE_UNCLAIMED_MINUTES` and `CQ_OVERDUE_CLAIMED_MINUTES` (whole minutes, 1 or more). Unset or empty means the default. Any other value is a usage error (exit 64). For `cq list --overdue`, the flags `--unclaimed-minutes N` and `--claimed-minutes M` override the variables. A task is overdue from the minute it reaches the limit: at 30 minutes, not after it.
- **Claim time.** `cq claim` moves the file into `.processing/` and then sets its modified time, both under the claim lock (`heartbeat/<name>.claim.lock`). Before it reports a claimed task, an overdue check waits up to 1 second for that lock and reads the time again, so a task is never reported in the moment between the two steps. If the lock is still held after 1 second (for example, a suspended `cq claim`), or the lock file exists but cannot be opened or locked, the check skips claimed tasks for that name until a later check succeeds. So a held lock never stops a coordinator's watcher. The check never creates the lock file. If `cq claim` cannot set the time, or cannot read the message after the move, it moves the message back to the inbox and exits 70. It also tries to set the message's arrival time again, so that the watcher does not announce it as new and its overdue time does not restart. If the file cannot be opened for that, the time is the time of the failed claim.
- **`cq list --overdue`.** Prints one line per overdue task in every inbox, oldest first, then one `TOTAL` line. It shows the ID, sender, recipient, subject, state and age, never the body. It needs no `--as`, and it cannot be used with `--as` or `--stale-minutes` (exit 64):

  ```text
  OVERDUE 2026-10-29T09:00:00Z (09:00 GMT) state=unclaimed age=45m from=lead to=worker-a id=20261029T090000Z-lead-ab12 subject="Run the tests"
  TOTAL overdue=1 unclaimed_after=30m claimed_after=120m
  ```

  The time after `OVERDUE` is when the message was created. If a name's claim lock stays held for 1 second, its claimed tasks are not checked, and one line on stderr names them, for example `cq list: claimed tasks not checked for worker-a: the claim lock stayed held for 1s; run again`. The stdout lines and the exit code do not change.
- **`CQ-OVERDUE` lines.** A coordinator's watcher (a name in `CQ_ROOT/coordinators`) prints one line per task when it becomes overdue. It checks at start and then every 30 seconds. It reports each task once: an ID is written to `heartbeat/<name>.overdue` after its line has been delivered (written to stdout, or posted with `--to-inbox`, including in the stopped message), so a restarted watcher does not repeat it. A line that was never delivered, for example because the post failed (exit 8) or the watcher stopped first, is reported again by the next watcher. An ID is removed from that file when its task is finished, rejected or dead-lettered. Other watchers print no `CQ-OVERDUE` lines and do not read the limits. A coordinator's watcher with a bad limit stops at start with exit 64.

  ```text
  CQ-OVERDUE 2026-10-29T09:45:02Z (09:45 GMT) state=unclaimed age=45m from=lead to=worker-a id=20261029T090000Z-lead-ab12 subject="Run the tests"
  ```

  The time after `CQ-OVERDUE` is when the watcher saw that the task was overdue.
- **Nothing moves.** `cq` never resends, reclaims or moves an overdue task. The coordinator decides what to do (see [Protocol](PROTOCOL.md#overdue-tasks)).
- **`PAUSE`.** `cq list --overdue` and `cq-top` still report overdue tasks under `PAUSE`, because they only read. A coordinator's watcher prints no `CQ-OVERDUE` lines under `PAUSE`, like `CQ-NEW`; it reports the tasks once `PAUSE` is removed.

## Locks

[Issue #99](https://github.com/niklasrichardson/session-queue/issues/99). A named lock says which session uses a shared resource, for example the desktop that GUI tests drive. Sessions read the lock instead of messaging its holder. The protocol is in [Protocol](PROTOCOL.md#locks).

```bash
cq lock take desktop --as worker-a --for "GUI test of the settings window"
cq lock status desktop
cq lock wait desktop --max 60
cq lock release desktop --as worker-a
```

- **Names.** A lock name follows the queue-name rule: `a-z`, `0-9` and `-`, starting with a letter or digit, at most 32 characters. A bad name exits 5. `--as` must be a valid queue name too, and not `owner`. When this session's key is recorded in `members/` for another name, the command is refused (exit 5), so a session cannot act under another session's name.
- **One holder.** `take` creates `locks/LOCK.lock` with an exclusive create, so of many takes at once exactly one wins. A take by the current holder exits 0 and changes nothing (the first `--for` text stays). Any other take exits 1 and prints the holder on stdout. `--for` is required, at most 200 characters (longer exits 5).
- **The file.** `locks/LOCK.lock` is JSON: `lock`, `id` (the take, in the message ID format), `holder`, `by` (the name that ran `take`), `taken` (UTC), `taken_local` (for a person reading the file), `for`, and `session_key` when the taker has one. A file that cannot be read as this is held by `?`: it blocks takes, cannot be released, and a coordinator can break it.
- **Release.** Only the holder releases (exit 1 for any other name, or when the lock is not held). Release and break hold `locks/LOCK.guard` while they read and remove the file, so neither removes a lock that was broken and taken again in between.
- **The user's hold.** The holder `owner` is the user's hold, for example while the user uses the desktop. A coordinator (a name in `CQ_ROOT/coordinators`) takes and releases it with `--owner`: `cq lock take desktop --as lead --owner --for "user testing"`. Any coordinator may release it. Nobody else can take the lock while it is held; `--owner` from another name exits 5, and `--as owner` exits 5. The owner hold is never orphaned or stale.
- **Break.** `cq lock break LOCK --as A --reason TEXT` removes the lock whoever holds it. Only a coordinator may break (exit 5); `--reason` must not be empty (exit 64). Exit 1 when the lock is not held.
- **Orphaned.** A held lock is orphaned when its holder's watcher is stopped (as `cq status` sees it) and the last sign of life, the heartbeat or the take itself, is at least 90 seconds old. So a lock taken by a name with no watcher is orphaned 90 seconds after the take. An unreadable lock file is orphaned once its modified time is 90 seconds old.
- **Stale.** A held lock is stale when its holder's watcher runs and it has been held 120 minutes or more. Set `CQ_LOCK_STALE_MINUTES` (whole minutes, 1 or more; unset or empty means the default; any other value exits 64 for every `cq lock` command and a coordinator's watcher).
- **Status and list.** `status` prints `free lock=LOCK` (exit 0) or one `held` line (exit 1). `list` prints one `held` line per lock, by name, and nothing when none is held:

  ```text
  held lock=desktop holder=worker-a since=2026-11-11T10:00:00Z (10:00 UK) age=12m for="GUI test of the settings window"
  held lock=desktop holder=owner since=2026-11-11T10:00:00Z (10:00 UK) age=3m by=lead for="user testing"
  held lock=desktop holder=worker-a since=2026-11-11T08:00:00Z (08:00 UK) age=130m for="GUI test" why="heartbeat 340s old" orphaned
  held lock=desktop holder=worker-b since=2026-11-11T08:00:00Z (08:00 UK) age=130m for="GUI test" stale
  ```

- **Wait.** `wait` checks every 15 seconds whether `locks/LOCK.lock` exists, and exits 0 with `free lock=LOCK` once it does not. With `--max MINUTES` (1 or more) it exits 2 with the `held` line when the lock is still held then. Without `--max` it waits until the lock is free. It sends no message, does not take the lock, and works under `PAUSE`. Run it in the background and take the lock after it returns: another session may take it first.
- **Reports.** A coordinator's watcher checks the locks at start and every 15 seconds, and prints one line per take of a lock that is orphaned or stale. It reports each take once per state: a key is written to `heartbeat/<name>.lock-alerts` after its line is delivered, as for [overdue tasks](#overdue-tasks), so a restarted watcher does not repeat it. A new take of the same lock is reported again. Under `PAUSE` it prints nothing. Other watchers print no lock lines. With `--to-codex` or `--to-agy`, the watcher makes no lock lines and records no take as reported, as for `CQ-OVERDUE`. It still logs each take to `locks.log`, once per watcher run, so a restarted watcher logs it again.

  ```text
  CQ-LOCK-ORPHAN 2026-11-11T10:05:02Z (10:05 UK) lock=desktop holder=worker-a since=2026-11-11T10:00:00Z (10:00 UK) age=5m for="GUI test" why="no pid file" orphaned
  CQ-LOCK-STALE 2026-11-11T12:00:10Z (12:00 UK) lock=desktop holder=worker-b since=2026-11-11T10:00:00Z (10:00 UK) age=120m for="GUI test" stale
  ```

- **Nothing breaks by itself.** `cq` never breaks or releases a lock. The coordinator decides (see [Protocol](PROTOCOL.md#locks)).
- **`locks.log`.** `CQ_ROOT/locks.log` gets one line per take, release and break, and per orphan or stale report, appended and rotated as `watch-exits.log` is (`locks.log.lock`, `locks.log.old` over 1 MiB). A line that cannot be written goes to stderr; the command's result does not change.

  ```text
  2026-11-11T10:00:00Z event=take lock=desktop holder=worker-a id=20261111T100000Z-worker-a-ab12 for="GUI test"
  2026-11-11T10:05:02Z event=orphan lock=desktop holder=worker-a id=20261111T100000Z-worker-a-ab12 age=5m seen_by=lead
  2026-11-11T10:06:00Z event=break lock=desktop holder=worker-a id=20261111T100000Z-worker-a-ab12 by=lead age=6m reason="session ended"
  2026-11-11T10:07:00Z event=release lock=desktop holder=owner id=20261111T100700Z-lead-cd34 by=lead age=1m
  ```

- **`cq status`.** `cq status --as B` ends with `locks=a,b` when `B` holds locks.

## Watch into the inbox

`cq watch --as B --to-inbox` posts its lines into the Claude Code session that started it, instead of printing them. A message to an idle session starts a new turn, so the session needs no Monitor and no re-arm every 30 minutes. It is the default way for Claude Code sessions to receive queue events. How a session runs it is in [Protocol](PROTOCOL.md#inbox-mode). Claude Code documents the inbox in [The session's inbox socket](https://code.claude.com/docs/en/cross-session-messaging.md#the-sessions-inbox-socket).

- **Inbox address.** Claude Code exports `CLAUDE_CODE_MESSAGING_SOCKET` (a Unix socket, or a named pipe such as `\\.\pipe\LOCAL\cc-msg-<hex>` on Windows) and `CLAUDE_CODE_MESSAGING_TOKEN` to Bash commands and hooks. If either is missing or empty, `cq watch` exits 64. It never prints the token or the address.
- **One post.** Connect, write `{"type":"auth","token":"..."}`, then `{"type":"user","from":"cq","message":{"role":"user","content":"..."}}`, each followed by a newline, then close. `cq` connects only when the message is ready, because Claude Code closes a connection that sends no complete line within 30 seconds.
- **Content.** The header line `cq watch (B): queue events`, then the event lines unchanged (`CQ-NEW`, `CQ-WAKE`, `CQ-OVERDUE`, `CQ-SLEEP`), one per line.
- **Batching.** Lines that arrive within 2 seconds of the first held line go in one message. Posts are at least 5 seconds apart. One message holds at most 50 event lines; the rest follow in the next post. Messages already waiting at start go in the first post. The values are `BATCH_WINDOW`, `MIN_GAP` and `MAX_LINES` in `src/inbox.rs`.
- **No time limit.** With `--to-inbox`, `--max-seconds` has no default. The flag still works when given.
- **Stopped message.** When the watcher stops, it posts one last message. Lines still held go in the same message, before the stopped line. When its last look finds `B` asleep or fails (see [Sleep and wake](#sleep-and-wake)), it drops them instead:

  ```text
  cq watch (B) stopped: <reason>. Run /cq-start to re-arm.
  cq watch (B) stopped: B is asleep. Do not re-arm; run /cq-start only when asked to wake.
  ```

  The reason is `--max-seconds N reached`, `stopped by a signal (<signal>)` (for example `SIGTERM` or `CTRL_C_EVENT`), or `error: <the cq: message>` (for example exit 5, another watcher is running). The lock, pid file, heartbeat, `PAUSE` and `--takeover` work as without `--to-inbox`.
- **Signals.** In this mode the watcher catches SIGINT, SIGTERM and SIGHUP (macOS and Linux) and Ctrl+C and Ctrl+Break (Windows console), and posts the stopped message. So on macOS and Linux, a watcher replaced by `--takeover` (SIGTERM) says so. On Windows, `--takeover` ends the old watcher at once, and it posts nothing; the new watcher writes its line in the [exit log](#watcher-status-and-exit-log).
- **Unreachable inbox.** Each post is tried 4 times, 1, 2 and 4 seconds apart. If every try fails, the session has probably ended: the watcher exits 8 with a `cq:` line on stderr, and posts nothing more.

## Wake a Codex chat

`cq watch --as B --to-codex THREAD` wakes an idle Codex chat when `B` has new messages. It runs `codex queue --thread THREAD --message PROMPT`. Codex stores the message, and the Codex Desktop app starts a turn in that thread when the thread is idle. A message queued during a turn runs after that turn. `THREAD` is the thread ID or its exact name. How to set it up is in [Codex setup](agents/CODEX.md#wake-a-codex-chat-with-cq-watch---to-codex).

- **Fixed prompt.** The message is always the same text, never anything from a queue message. By default it is `Queue check as 'B'. Follow the 'B' section of AGENTS.md. If there are no UNCLAIMED messages, end with no other work and no update.` `--codex-prompt TEXT` replaces it. Do not put text from a queue message in it: subjects, bodies and sender names are written by other sessions.
- **The executable.** `--codex-bin PATH` names the Codex executable. The default is `codex` on `PATH` (on Windows, `codex.exe`). `cq` runs it directly, without a shell, with each argument passed separately. If it cannot be found at start, the watcher exits 64.
- **One call per batch.** `CQ-NEW` lines are batched as in [Watch into the inbox](#watch-into-the-inbox): lines within 2 seconds of the first go in one batch, and calls are at least 5 seconds apart. Each batch runs `codex queue` once, however many messages it holds, because one Codex turn handles every `UNCLAIMED` message. Messages already waiting at start give one call.
- **Other lines.** Only `CQ-NEW` lines queue a check. If `B` is a coordinator, its watcher makes no `CQ-WAKE`, `CQ-OVERDUE`, `CQ-LOCK-ORPHAN` or `CQ-LOCK-STALE` lines in this mode. So it records no task or lock take as reported, and the next watcher that delivers these lines reports them. When `B` is asleep, the watcher stops with exit 7 and queues nothing; messages wait until `B` wakes.
- **Output.** After each call, one line on stdout: `cq watch (B): <UTC time> queued a check for N new message(s): <the line codex printed>`.
- **Not taken.** Codex Desktop takes a queued check only while the chat is loaded in the app ([issue #25](https://github.com/niklasrichardson/session-queue/issues/25)). `--codex-check-seconds` after each call (default 60; 0 turns it off), the watcher looks up the item ID from the `Queued message ID for thread ...` line in the `queued_items` table of Codex's `queue_1.sqlite`. The file is in Codex's SQLite home: `sqlite_home` in `CODEX_HOME/config.toml`, else `CODEX_SQLITE_HOME`, else `CODEX_HOME` (default `~/.codex`). `--codex-queue-db PATH` names the file instead. It opens the database read-only and never changes its contents; SQLite may create the `-wal` and `-shm` files and takes shared locks. It looks up each item once. A look-up waits at most 1 second for a lock, and can briefly delay a Codex write, which waits for the lock. If the item is still there, it prints one line on stdout, once per item: `cq watch (B): <UTC time> codex thread THREAD has not taken the queued check after SECS s (the chat may be unloaded): open the chat in the Codex app`. It also sends one `info` message, subject `B: Codex chat has not taken a queued check`, from `B` to each coordinator except `B`, through the same path as `cq send` (limits and `PAUSE` apply). The body gives the thread, the wait, how many unclaimed messages wait for `B`, and says to open the chat in the Codex app. A send that fails prints one line on stderr; no coordinators means no message. If every message behind a check is such a warning, a stall of that check sends none, so two Codex coordinators do not warn each other in a loop. If the database, the table or the ID cannot be read, it skips the look-up and prints nothing; `--debug` prints the reason once on stderr. The look-up never stops the watcher. What to do is in [Codex setup](agents/CODEX.md#if-a-wake-does-not-start-a-turn).
- **Resume.** `--codex-resume` adds `--resume` after the other arguments: `codex queue --thread THREAD --message PROMPT --resume`. codex-cli 0.169.0 then tries to resume the thread after it queues the check, so that an unloaded chat can take it. Only codex-cli 0.169.0 was tested. A failed resume is a warning from Codex, and Codex still prints the `Queued message` line. When a call with `--resume` succeeds but Codex also prints other output, the watcher shows its last line on stderr as `cq watch: codex queue queued the check with a warning (...)`. That line comes from stderr, or else from stdout. The call still counts as queued. Older Codex releases reject `--resume`, so the flag is off by default. With codex-cli older than 0.169.0, every call fails, and the watcher exits 9 after 4 tries on the first message. The resume works only while a Codex app-server runs on the local control socket; the Codex Desktop app does not count (see [Codex setup](agents/CODEX.md#if-a-wake-does-not-start-a-turn)). Not verified for a Desktop chat that the app has unloaded.
- **Success.** A call succeeds when `codex queue` exits 0 and prints a line with `Queued message`. A call that takes over 60 seconds is stopped, with every process it started, and counts as failed.
- **Never waits.** The watcher does not wait for `codex queue`. It starts the call and checks on each tick whether it has ended. While a call runs, the watcher still writes its heartbeat and notices sleep, `PAUSE` and signals within a second. One call runs at a time. Lines that arrive during a call, or while a failed call waits to be tried again, go into the next call.
- **Failure.** A failed call is tried 4 times, 1, 2 and 4 seconds apart, with a `cq watch:` line on stderr for each retry. If every try fails, the watcher exits 9 with a `cq:` line on stderr. A retry after a non-zero exit can queue a second check, if Codex stored the first one; the second turn then finds nothing to do.
- **No time limit.** As with `--to-inbox`, `--max-seconds` has no default. When the watcher stops for another reason (`--max-seconds`, a signal), it first waits for a call that still runs and queues any batch it holds, with the same gap and retries. It waits at most 60 seconds for this, then stops the call. When the name falls asleep, or when the last look for a sleep fails, it stops a call that still runs at once and queues nothing; the messages wait in the queue. It tells the Codex chat nothing about stopping: watch its heartbeat in [cq-top](CQ-TOP.md).
- **Session record.** The watcher records `codex` as the mode in `members/<key>`. The key is `CQ_SESSION_ID` if set, else `codex-B`. It never uses the Claude Code session IDs, because the watcher usually runs outside the Codex chat, and the session that started it must keep its own record.
- `--to-codex` and `--to-inbox` cannot be used together (exit 64). `--codex-bin`, `--codex-prompt`, `--codex-check-seconds`, `--codex-queue-db`, `--codex-resume` and `--debug` need `--to-codex` (exit 64).

## Wake an Antigravity CLI conversation

Experimental. `cq watch --as B --to-agy CONVERSATION_ID` wakes an Antigravity CLI conversation when `B` has new messages. For each batch it runs one print-mode turn: `agy --conversation CONVERSATION_ID -p PROMPT --output-format json`. The turn resumes that conversation, with its context, and `agy` exits when the turn ends. Run the watcher in the background, outside the conversation. How to set it up is in [Antigravity setup](agents/ANTIGRAVITY.md).

- **Fixed prompt.** The prompt is always the same text, never anything from a queue message. By default it is `Queue check as 'B'. Follow the 'B' section of your instruction file (GEMINI.md or AGENTS.md). If there are no UNCLAIMED messages, end with no other work and no update.` `--agy-prompt TEXT` replaces it. Do not put text from a queue message in it: subjects, bodies and sender names are written by other sessions.
- **The executable.** `--agy-bin PATH` names the Antigravity CLI executable. The default is `agy` on `PATH`. `cq` runs it directly, without a shell, with each argument passed separately, and without `CLAUDE_CODE_MESSAGING_SOCKET` and `CLAUDE_CODE_MESSAGING_TOKEN`. It also removes the session variables `CQ_SESSION_ID`, `CODEX_THREAD_ID`, `CODEX_SESSION_ID`, `CLAUDE_CODE_HOST_SESSION_ID` and `CLAUDE_CODE_SESSION_ID`, as `cq dispatch` does, so the turn never reads as the session that started the watcher. Each turn runs in its own process group (on Windows, a Job Object, with no console window). It never passes `--dangerously-skip-permissions`. If the executable cannot be found at start, the watcher exits 64.
- **One turn per batch.** `CQ-NEW` lines are batched as for `--to-codex`: lines within 2 seconds of the first go in one batch, and a turn starts at least 5 seconds after the last one ended. Each batch runs one turn, however many messages it holds. Messages already waiting at start give one turn.
- **No waiting.** A turn takes seconds to minutes, so the watcher never waits for one. It starts `agy` and checks every 250 ms whether it has exited. One turn runs at a time; lines that arrive during a turn give one more turn after it. `agy` writes to two temporary files (`cq-agy-<pid>-<n>.out` and `.err` in the system temp folder), not to pipes. The watcher reads and deletes them when the turn ends. At start and after each turn, it also deletes `cq-agy-*.out` and `cq-agy-*.err` files there that are over 30 minutes old: the output of turns that still ran when an earlier watcher stopped. It ignores a file it cannot delete; on Windows, that is a file that a turn still writes.
- **Other lines.** Only `CQ-NEW` lines start a turn. If `B` is a coordinator, its watcher makes no `CQ-WAKE`, `CQ-OVERDUE`, `CQ-LOCK-ORPHAN` or `CQ-LOCK-STALE` lines in this mode, as with `--to-codex`. When `B` is asleep, the watcher stops with exit 7 and starts no turn; messages wait until `B` wakes.
- **Output.** When a turn starts, one line on stdout: `cq watch (B): <UTC time> started an agy turn for N new message(s)`. When it ends: `cq watch (B): <UTC time> agy turn for N new message(s) ended after S s: status=SUCCESS duration_seconds=X num_turns=N`. `duration_seconds` is the value that `agy` reports. In live use it did not match the turn's wall time (for example, 3600 for a 22-second turn), so `cq` only logs it. The watcher never prints the turn's `response`, or any other text from `agy`'s stdout. A failure quotes only the last line of `agy`'s stderr.
- **Success.** A turn succeeds when `agy` exits 0 and prints a JSON object whose `status` is `SUCCESS`. A turn that takes over 30 minutes is stopped and counts as failed. The stop ends the whole turn: `agy` and every helper or command it started.
- **Failure.** A failed turn is tried again 1, 2 and 4 seconds later, with a `cq watch:` line on stderr for each retry. After 4 failed turns in a row, the watcher exits 11 with a `cq:` line on stderr. A retry can run a second turn if the first one did some work; the second turn then finds nothing to do.
- **Another conversation.** If the JSON names another `conversation_id`, `agy` did not resume the conversation. Whatever the exit code and `status`, the watcher exits 11 at once and does not try again, so that it does not start a new conversation on every wake.
- **Open conversation.** In one live test on 6 Nov 2026, a turn ran while the same conversation was open in an interactive `agy` window. The turn claimed and finished its message, and the window did not show the turn. About 5 minutes later, the interactive session exited; the cause is not known. Until this is understood, do not keep the conversation open while its watcher runs: see [Open conversation](agents/ANTIGRAVITY.md#open-conversation). Two print-mode turns on one conversation at the same time both succeeded.
- **Stopping.** As with `--to-codex`, `--max-seconds` has no default. When the watcher stops for another reason (`--max-seconds`, a signal), it starts a last turn for any batch it holds and does not wait for it. It starts none when `B` is asleep by then, or when the last look for a sleep fails. If a turn still runs, it starts no last turn, because only one turn runs at a time: the messages wait in the queue. The running turn runs `cq list` and may take them. A turn that still runs when the watcher stops ends on its own: its process group or Job Object does not end with the watcher. Only the 30-minute limit stops a turn. The watcher tells the conversation nothing about stopping: watch its heartbeat in [cq-top](CQ-TOP.md).
- **Session record.** The watcher records `agy` as the mode in `members/<key>`. The key is `CQ_SESSION_ID` if set, else `agy-B`, for the same reason as with `--to-codex`.
- `--to-agy` cannot be used with `--to-inbox` or `--to-codex` (exit 64). `--agy-bin` and `--agy-prompt` need `--to-agy`.

### Broker mode

Experimental, Windows and macOS (cq 1.15.0 on Windows; Linux exits 64, because the exchange folder there needs trust checks that read POSIX ACLs, which cq does not have yet). `--agy-broker` changes `--to-agy`: the watcher claims and finishes each message itself, and the `agy` turn only reads `request.json` and writes `reply.json` in an exchange folder. Without `--agy-broker`, `--to-agy` works as above. Setup, the exchange folder's access and the operator steps are in [Broker mode](agents/ANTIGRAVITY.md#broker-mode).

| Flag | Meaning |
| --- | --- |
| `--agy-broker` | Broker mode, Windows and macOS (exit 64 on Linux). Needs `--to-agy`. |
| `--agy-allow-from NAME` | Repeat for each sender whose messages get a turn. At least one. A task from another sender is rejected unread; other types are finished unread. |
| `--agy-exchange DIR` | The exchange folder, absolute. Default: `CQ_ROOT/agy-exchange/B`. Not the queue root, not a folder that contains it, and inside it only under `agy-exchange/`. |
| `--agy-sandbox-sid SID` | The SID of `agy`'s sandbox. Windows only (required on Windows; exit 64 elsewhere). It gets Modify access to the exchange folder. |

- **One turn per message**, oldest first: `agy --conversation ID --add-dir JOBDIR -p PROMPT --output-format json`. The prompt holds the name and two paths that `cq` made, never message text. `--agy-prompt` replaces it and must contain `{request}` and `{reply}` (and may contain `{name}`), else exit 64.
- **Job record.** `CQ_ROOT/dispatch/B/ID/state.json`, written durably at each phase: `claimed`, `prepared`, `launching`, `running`, `ended`, `completing`, `completed` or `needs-review`. `completion.json` holds the completion before `cq done` runs. `agy.out` and `agy.err` hold the turn's output. Records are not pruned.
- **Verdict.** A valid reply or reject from a successful turn finishes the task with its text. A successful turn without a valid reply gives a `failed` reply that says the task may have partly run. A failed turn without a reply gives a `failed` reply with `agy`'s status or exit code. Info and results are finished without a reply.
- **Held job.** A timeout, a stop during the turn, another or no `conversation_id`, or a failed turn that wrote a valid reply leaves the message claimed in phase `needs-review`, and the watcher exits 11.
- **Start.** The watcher checks every record before the first job. It refuses (exit 5) a torn or unknown record, a record that needs review, a claimed message without a record, and more than one unfinished record. A record left in `launching` or `running` is held (exit 11). One left in `prepared` is prepared again, `ended` is decided from its stored verdict, and `completing` is finished if its `completion.json` matches.
- **Retries.** A spawn failure is tried again after 1, 2 and 4 s. After 4 failed spawns or failed turns in a row the watcher exits 11. A started turn is never run again.
- **PAUSE.** While `PAUSE` exists, the watcher claims nothing, starts no turn and finishes nothing.
- **Output.** `cq watch (B): <UTC time> started agy job ID`, then `cq watch (B): <UTC time> agy job ID status=ok|failed|rejected|read|unread`.

### Session mode

Windows (cq 1.17.0) and macOS (exit 64 on Linux). `cq watch --as B --to-agy-session` is started by the open Antigravity session itself, as a background command, and wakes that session with `agentapi send-message` for each message. It uses the exchange folder and job record of broker mode, with `kind: "session"`. The user normally starts it by running the `/cq-start` skill in the conversation. Setup, the checks and the operator steps are in [Session mode](agents/ANTIGRAVITY.md#session-mode).

- **Arguments.** Only `--as B` and `--takeover`. Every other flag is exit 64. All settings come from the `[agy-session.B]` table in `config.toml` in the build's `CQ_DEFAULT_ROOT`; `CQ_ROOT` and other settings from the environment are ignored. The conversation ID comes from `ANTIGRAVITY_CONVERSATION_ID`, with the table's optional `conversation` as fallback and check. On Windows `sandbox_sids` is required; on macOS `sandbox_sids` is refused (exit 64). An optional absolute `exchange` key overrides the default `CQ_ROOT/agy-exchange/B`.
- **Start checks.** Root, `config.toml` and `cq` trust, the launching `agy.exe`/`language_server.exe` (Windows) or `language_server`/`antigravity`/`agy` (macOS), the agentapi binary and the language-server address. Each failure is exit 64, before any queue write.
- **Per message.** Claim, write `request.json`, record the wake, send the NEW-WORK wake. The session creates `started`, then writes `reply.json`. No `started` after `ack_minutes` (default 15): exit 8. No reply after `reply_minutes` (default 60): one RESUME wake; none after `resume_minutes` (default 10) more: needs review, exit 11. A `reply.json` that is not valid and stays the same for 60 seconds finishes the message (a task gets a `failed` reply) but counts as a failed turn. After 4 failed turns in a row the watcher exits 11, and the next messages stay unclaimed. A valid reply resets the count.
- **Asleep.** The watcher does not exit 7. It keeps running, claims nothing and wakes nothing until `cq wake`.
- **PAUSE.** The watcher claims nothing, finishes nothing and sends no wake while `PAUSE` exists. Deadlines work as for sleep.
- **Session gone.** The watcher checks the launching process and the address on every tick, also with no job, while asleep and under `PAUSE`, and exits 8 when the session has gone.
- **Stop line.** The last stdout line is `cq watch (B) stopped: REASON. WHAT TO DO`. Progress lines go to stderr.
- **Status.** `cq status` shows `mode=agy-session`.

## Remote computers

[Issue #157](https://github.com/niklasrichardson/session-queue/issues/157). The program `cq-bridge` will pass messages between computers. It is in development and not ready to use: `cq-bridge run` passes messages and control commands between two computers, but it has run only in tests. Its commands so far (`init`, `fingerprint`, `key`, `computer`, `session`, `allow`, `deny`, `listen`, `set`, `accept`, `check`, `can`, `run`, `status` and `doctor`) are in its [README](../tools/cq-bridge/README.md). Without a running bridge no message leaves this computer. `cq` already reads and writes the files that both programs share, in `bridge/` in the queue root. A queue without a bridge has no `bridge/` folder, and nothing in this section changes it. The full text is in the [cq-bridge specification](BRIDGE.md).

- **Aliases.** `bridge/remotes.json` lists the remote computers and an alias for each remote session: `mac-admin` is the session `admin` on the computer `mac`.
- **Reserved names.** An alias, also a removed one, and `cq-bridge` are reserved while `bridge/remotes.json` or its history `bridge/names.json` exists. The history has every name that was ever reserved, and keeps it also when the list is lost, has another format, or is an older one from a backup. When the history is damaged, every name that it still has stays reserved. When it cannot be read, or shows no name at all, a new name is refused as with a damaged `remotes.json`. No session here can use such a name: `watch`, `claim`, `done`, `sleep`, `wake`, `dispatch`, `lock`, `requeue`, `leave`, `status`, `list --as`, `doctor --as` and `send --from` refuse it with exit 5. A command that makes the first folder of a name checks this again under the lock of the alias list, and can wait for `cq-bridge` for a moment. So a name never belongs to a session here and to a remote one. A queue that had no bridge has no such lock.
- **Sending.** `cq send` to an alias stores the message in the outbox, `bridge/outbox/<computer>/`, for the bridge. See [Send to a remote session](#send-to-a-remote-session).
- **Tasks from a remote session.** A message that came through the bridge has a `remote` field. `done` without a flag works as always. The answer of `done --reply`, and of `done --reject` of a task, goes into the outbox. See [Answer a remote task](#answer-a-remote-task). `done --reject` of an info or result works, and tells nobody.
- **Holds.** A remote computer pauses the queue with a hold, `bridge/holds/<registration>.json`. A hold does all that `PAUSE` does. It never touches `PAUSE`, and removing `PAUSE` does not end it. The refusal names the computer: `queue paused by mac: the owner can run cq remote lift mac, or resume it from mac`. A hold that cannot be read still pauses the queue and shows as `by=? since=-`. When an update of `cq` or `cq-bridge` must come before `lift`, the refusal says so.
- **Bridge format.** `cq --version` prints the version in its first line, and in a second line the formats of the bridge files that this `cq` supports: `bridge format 1`. An older `cq` has no second line, and knows no alias, hold or stop flag. `cq-bridge doctor` looks at this line.
- **Another format.** `remotes.json` has a `format` number. With a number that this `cq` does not support, commands for remote sessions, and every `cq remote` command but `list`, exit 5 and say which versions fit. Local messages still work. The reserved names, holds and stop flags still count, and `cq remote list` still works.
- **A damaged or lost `remotes.json`.** It counts as lost when it is missing and `bridge/names.json` is there. The names that can still be read in either file stay reserved. A command that would make the first folder of a new name (`send`, `watch`, `claim`, `done`, `requeue`, `dispatch`) is refused, because the name could be an alias. So is `send --from` a name that is not in use. An empty folder in `inbox/` alone does not show that a name is in use. `cq remote ask`, `settle` and `clean` are refused too. `lift` still works, so a hold always has an end. `cq-bridge` repairs the list from the history when it runs `accept` or a command that changes the rules, for example `cq-bridge allow`. The same is refused when `names.json` is there but cannot be read, for example because another program has it open, or shows no name at all. Names in use go on. When `names.json` is damaged, nothing repairs it: bring back an undamaged copy, and do not delete it. Without a backup, see [what each way out loses](BRIDGE.md#33-alias-list-remotesjson). When `names.json` has another format, update the older program.

`cq remote list` prints one line per computer:

```text
COMPUTER name=mac state=active waiting=2 unclear=0 held=0 hold=2026-12-31T10:15:00Z bridge=stopped
```

- `state` is `active`, `prepared` (not accepted yet), `removed`, or `unknown` when the alias list does not have the computer. `waiting` counts messages that are not sent yet, or were tried with no answer, `unclear` transfers whose outcome nobody knows, and `held` results that were not delivered. `hold` is the time since when the computer pauses the queue, or `-`. `bridge` is `running`, `stopped` or `unknown`. `unreadable=N` follows when files cannot be read.
- A `HOLD by=? since=- file=...` line stands for a hold that cannot be read. An `UNCLEAR` line at the end is a transfer of a computer that nothing names any more.
- When `remotes.json` cannot be used, the first line says why, and `RESERVED` lists the reserved names that could be read.

`cq remote show COMPUTER` starts with the same line. Then come lines that start with `ALIAS`, `HOLD`, `STOP`, `OUTGOING`, `UNCLEAR`, `HELD` and `UNREADABLE`. They show subjects, but no message text. Give the ID after `transfer=` as `TRANSFER_ID` to see one transfer with its text. A message past its `expires` time shows as `expired`, or as `unclear` when it was tried, also while no bridge runs.

`cq remote lift COMPUTER` shows the holds and asks the owner to type the computer's name. It removes every hold of that computer. It also removes every hold that cannot be read, unless its file name or its contents name another computer. It leaves `PAUSE`, the holds of other computers and all stop flags. When a hold changed while the owner was reading, it changes nothing and exits 5. That is also so when a hold names two computers, or when the folder of the holds is a link or a junction. `cq-bridge` cannot change a hold while `lift` removes one. It compares each file again directly before it removes it. It leaves one that changed since, removes the others, and exits 5. When it cannot be sure that a removal lasts, it exits 70 and says to run it again. When both happen, it reports both and exits 70. When the computer has no hold, it says so and exits 0. Without a `remotes.json`, or when it or `names.json` cannot be used, that holds for every valid computer name. In the second case it says which file cannot be used, and goes by what the holds say. When something else still pauses the queue, the last line names it.

`--json` prints the same as one object. Neither `list` nor `show` takes a computer's lock or creates a file. Both try the bridge's own lock for a moment, to see whether a bridge runs.

### Send to a remote session

`cq send` prints the message ID and exits 0 when the message is in the outbox. On stderr it says:

```text
cq: queued for mac, not delivered yet. To follow it: cq list --as queue-admin --outgoing
```

It refuses the message with exit 5, and writes nothing, in these cases:

- The alias is not accepted yet, was removed, or changed while `cq` was working.
- No rule in `remotes.json` lets this sender send this type to the alias. The error gives the `cq-bridge allow` command.
- `--parent` is given. A `result` has no `--reply-to`, or another type has one. The task that `--reply-to` names is not from that session, or another task took its place while `cq` was working.
- The subject is over 1024 bytes, or an [hourly limit](PROTOCOL.md#storm-limits) is reached. Messages in the outbox and in `sent/` count.
- The outbox of that computer is full: `max_waiting` entries in `remotes.json`, or 8 MiB.
- An answer to the same task is queued or was sent. Another one is possible only after a `refused` or `expired` one.
- A folder of that computer in `bridge/` is a link or a junction.

An entry that still waits after its `expires` time was never sent. When `cq` needs its place in the outbox, or a second answer depends on it, `cq` records it as `expired` first. It never does that for a `tried` entry, because that message may have arrived.

It exits 70 when it cannot store the message. For a `result`, that is also so when a power cut could bring the finished task back: then nothing is queued. When nobody can tell whether the message is in the outbox, the error has its ID. Then look at `cq list --as A --outgoing` before you send it again.

`cq list --as A --outgoing` prints one line per message or control command:

```text
OUTGOING id=20261231T101500Z-queue-admin-3f9a to=mac-admin type=task state=waiting tries=0 last_try=- next_try=- expires=2027-01-01T10:15:00Z code=- transfer=5b0c1a52e4c94f0d8a6be3b1f9d2c847 subject="Review the diff"
TOTAL outgoing=1 waiting=1 tried=0 unclear=0 finished=0
```

| `state` | Meaning |
| --- | --- |
| `waiting` | Not sent yet. |
| `tried` | Sent, but no answer came. The bridge tries again. |
| `stored` | In the inbox of the remote session. |
| `applied` | The control command was carried out. |
| `held` | The result arrived, but was put aside there, not delivered. |
| `refused` | The other computer does not take it. `code` says why. |
| `expired` | Its time ran out, and it was not delivered. |
| `unclear` | Nobody knows whether it arrived. The owner closes it with `settle`. |

A control command has `id=-`, `type=control`, and its name as `subject`. A file that cannot be read gives a warning on stderr.

### Answer a remote task

`cq done --reply`, and `--reject` of a task, check first whether the answer can be queued. If not, they exit 5, the message stays claimed, and the error says what to do. The cases are those of `cq send` to an alias, and these:

- The computer or the session was removed, or the alias now stands for another session. Finish the message with `cq done --as B ID`. No answer can be sent.
- `PAUSE` or a hold is active. Run the same command again after it. For a local task, `done --reply` still finishes the task and exits 4.
- The claimed file cannot be read. Finish it with `cq done --as B ID`.
- `remotes.json` or `names.json` cannot be read. Run the same command again when it can be.

They exit 70, and the message stays claimed too, when the check itself fails. Examples are a full disk, or a file in the outbox or in `sent/` that cannot be read: nobody can tell whether it is an earlier answer. The error names the file.

When the task has moved but the answer could not be queued, `done` exits 4. The task is finished: do not run it again. The error gives the `cq send --type result --reply-to` command that sends the answer. That command is safe to run: it is refused when the first answer is queued. `done` also exits 4 when a power cut could undo the move of the task. It never queues an answer then, because the task could come back and run again.

A crash of `cq done` leaves one of these states:

- **Before the move:** the message is still claimed, and the same command works.
- **Between the move and the queueing:** the task is finished, and its answer is lost. Nothing sends it later. The caller sees no success. Send the answer by hand with `cq send --type result --reply-to`.
- **After the queueing:** the answer is in the outbox.

`cq list --outgoing` shows whether the answer is queued.

### Ask a remote computer

`cq remote ask pause mac --as A` asks `mac` to pause its queue, and `resume` ends that pause. `cq remote ask stop mac-builder --as A` puts that session to sleep, and `wake` ends that sleep. The command goes into the outbox as a message does, so it works only once the bridge delivers it. Commands for one computer arrive in the order in which they were asked for. When the clock was set back by more than 10 minutes, and a command from before that is not finished, a new one is refused (exit 5). When a file in the outbox cannot be read, nobody can tell which command goes first. Then nothing is queued (exit 70): run the same command again. If that does not help, the message says when that file stops to count, or what to do with it. It prints the transfer ID. `--json` prints an object with `transfer_id`, `computer`, `command`, `target`, `state` and `expires_at`.

It works also while this queue is paused. It needs a rule for this command, else it exits 5. An unknown computer or session is exit 6. A session for `pause`, or a computer for `stop`, is exit 64.

### Close an unclear transfer

`cq remote settle COMPUTER TRANSFER_ID --outcome OUTCOME` is for the owner. A transfer is `unclear` when no program can tell whether it arrived. Look at the other computer first, then say what happened. The command shows the transfer and asks the owner to type the computer's name.

| Case | `--outcome` |
| --- | --- |
| Outgoing `task` or `info` | `stored`, `not-stored` |
| Outgoing `result` | `stored`, `held`, `not-stored` |
| Outgoing control command | `applied`, `not-applied` |
| Incoming message | `stored`, `not-stored` |
| Incoming result that was to be held | `held`, `not-stored` |
| Incoming control command | `applied`, `not-applied` |
| Held result | `drop`: the result is deleted |

- An outcome that does not fit exits 64 and lists those that do.
- It only records the outcome. It never sends, delivers or takes back anything.
- An outcome is final. The same command again exits 0. Another outcome exits 5.
- When the transfer changed while the owner was reading, or it is not unclear, it exits 5 and changes nothing.
- It must be certain whose transfer it is. When a file names another computer than its folder, when nobody can tell which computer a record belongs to, or when a folder is a link or a junction, it exits 5 and changes nothing.
- A `tried` transfer whose time is over is unclear too, also while no bridge runs.
- When it cannot be sure that the outcome lasts, it exits 70. Run the same command again.
- It exits 0 once the outcome is recorded for good. When the entry could not be moved to `sent/`, a note on stderr says so, and `cq-bridge` moves it later.
- `drop` exits 0 with `nothing is held under the transfer ID ID` when neither the result nor its record is there. So it can run again after exit 70. It does not say that the result was ever there.

### Remove what is left of a computer

`cq remote clean COMPUTER` is for the owner. First run `cq-bridge computer remove COMPUTER`: `clean` exits 5 while the computer is `active` and a bridge runs. When no bridge runs, for example because it was uninstalled, it goes on and says so.

- It shows the aliases, the messages in the outbox, held results, holds, stop flags, and the messages from that computer in local inboxes. Then it asks the owner to type the computer's name.
- It first writes the registrations of the computer and its aliases, with their names, into the history, `bridge/names.json`. Then it marks them as `removed` in `remotes.json`, and drops their rules. So they stay out also when the list is lost later. Then it removes the files of that computer from `outbox/`, `sent/`, `staging/`, `held/`, `holds/`, `stops/` and `limits/`.
- Messages in local folders stay. They can no longer be answered. Finish a claimed one with `cq done --as NAME ID`.
- The records of received transfers stay, so no message can arrive twice. The aliases stay reserved.
- When something changed while the owner was reading, or there is no `remotes.json`, or `names.json` is damaged or has another format, it exits 5 and changes nothing.
- A file is removed only when nothing in it names another computer. When its place and its contents name different computers (also in the name of the remote session), or when a folder that `clean` uses is a link or a junction, it exits 5 and changes nothing. The error names the path.
- When a folder cannot be listed, it exits 70 and changes nothing. Only a missing folder counts as empty.
- After a crash or exit 70, run it again. It does the rest. When nothing is left, it does not ask.
- It also works when `names.json` is full, because `cq-bridge` always keeps room in it for removals. When `remotes.json` would get larger than 4 MiB, it exits 70, leaves the full file as it is, and says what to do ([specification](BRIDGE.md#33-alias-list-remotesjson)).
- A hold that cannot be read and has an unknown registration stays. `cq remote lift` removes it.

## Watcher status and exit log

`cq status --as B` prints one line from the files of `B`'s watcher or dispatcher. It uses the rule that `cq session-start` uses: the watcher runs when `heartbeat/B.pid` exists, the heartbeat is less than 90 seconds old, and the process in the pid file still runs. A watcher that was killed counts as stopped at once; where the process cannot be checked, it counts as running until its heartbeat is 90 seconds old. It never opens the lock file and writes nothing.

```text
running name=B pid=4242 heartbeat=12s mode=inbox version=1.11.0
running name=B pid=4242 heartbeat=12s mode=inbox version=1.11.0 stale-target
running name=B pid=4242 heartbeat=12s mode=monitor version=unknown outdated
stopped name=B why="no pid file" heartbeat=340s mode=inbox
stopped name=B why="process 4242 is not running" pid=4242 heartbeat=20s mode=inbox version=1.11.0
stopped name=B why="heartbeat 340s old" pid=4242 heartbeat=340s mode=inbox version=1.10.2 outdated
asleep name=B by=lead reason="done for today" watcher=stopped why="no pid file" heartbeat=900s mode=inbox
```

- The first word is the state; the exit code says the same: 0 `running`, 10 `stopped`, 7 `asleep`. A sleeping name is `asleep` even while its watcher still runs (it stops within 250 ms).
- `why` is `no pid file`, `no heartbeat`, `heartbeat Ns old` or `process N is not running`. `pid` is the process ID in the pid file, and `heartbeat` the age of the last heartbeat, when there is one. `mode` is the mode in the `members/` record that names `B` (`monitor`, `inbox`, `codex`, `agy` or `agy-session`), or `unknown` without one.
- With a pid file, the line ends with what the watcher or dispatcher recorded in `heartbeat/B.watcher`. `version` is its `cq` version, or `unknown` for one started by a `cq` older than 1.11.0. `outdated` follows when that is not the version of the `cq` that runs `cq status` (`unknown` counts). `stale-target` follows in `inbox` mode when the caller has `CLAUDE_CODE_MESSAGING_SOCKET` and `CLAUDE_CODE_MESSAGING_TOKEN` and the watcher's recorded address or token hash is another, or missing: its posts may not reach the caller's session. It is only checked when the caller's session key is recorded in `members/` for B (B's own session, also after `/clear`); any other caller has its own inbox, which never matches. Restart it with `cq watch --as B --to-inbox --takeover`. These words do not change the exit code.
- The line ends with `holds=mac,lab` while remote computers [pause the queue](#remote-computers), in every state. The exit code stays the same.
- A bad name exits 5; a root that is not initialised exits 70.

`cq watch` appends one line to `CQ_ROOT/watch-exits.log` when a watcher that held the lock ends. A start refused with exit 5, and a start while the name is asleep, write nothing. The line never holds message text:

```text
2026-11-04T09:15:02Z name=B pid=4242 mode=inbox version=1.11.0 exit=0 reason="--max-seconds 60 reached"
2026-11-04T09:20:11Z name=B pid=4300 mode=inbox version=1.11.0 exit=0 signal=SIGTERM reason="stopped by a signal (SIGTERM)"
2026-11-04T09:25:30Z name=B pid=4350 mode=inbox version=1.11.0 exit=7 reason="asleep"
2026-11-04T09:31:40Z name=B pid=4400 mode=monitor version=1.11.0 signal=CTRL_CLOSE_EVENT reason="console event CTRL_CLOSE_EVENT"
2026-11-04T09:40:00Z name=B pid=4500 mode=inbox version=1.11.0 reason="stopped by --takeover from PID 4600"
2026-11-04T09:52:13Z name=B pid=4600 mode=inbox version=unknown reason="previous watcher ended without logging (last heartbeat 2026-11-04T09:51:50Z); found by PID 4700"
```

- The fields are the UTC time, the name, the process ID, mode and `cq` version of the watcher that ended, the exit code when the watcher knows it, the signal or console event when there was one, and the reason. An error gives `exit=<code> reason="error: <the cq: message>"`.
- **Caught.** Every normal exit (`--max-seconds`, asleep, stdout closed, an error after the lock). With `--to-inbox`, `--to-codex` or `--to-agy`: Ctrl+C and Ctrl+Break on Windows, SIGINT, SIGTERM and SIGHUP on macOS and Linux. On Windows in every mode: a console close, logoff or shutdown, and, under a Monitor, Ctrl+C and Ctrl+Break; the line is written, then the process ends as before.
- **When.** A watcher that stops writes its line and removes its pid file after its last post (the stopped message in inbox, Codex or Antigravity mode, which can take seconds of retries). Until then `cq status` shows it as running, and `--takeover` can stop it; the new watcher then writes the line `stopped by --takeover from PID N` for it.
- **Not caught.** A watcher that is killed outright cannot write its line: `TerminateProcess` on Windows (Task Manager, a stopped Monitor, `--takeover`), SIGKILL, and under a Monitor on macOS and Linux any signal. Its pid file stays; every exit that writes its line removes it. The next watcher for the name finds it and writes the line for it: `stopped by --takeover from PID N` after `--takeover`, else `previous watcher ended without logging (last heartbeat T)`. Holding the lock proves that the old process is gone. The `mode` of such a line is read from the `members/` record before the new watcher writes its own, and its `version` from the old watcher's `heartbeat/<name>.watcher`; `version=unknown` when it wrote none (a `cq` older than 1.11.0).
- **Size.** When the log is over 1 MiB, the next watcher exit renames it to `watch-exits.log.old`, replacing the last one, and starts a new file. Watchers lock `watch-exits.log.lock` around the size check, the rename and the append, so exits at the same time rename once and keep every line. A watcher waits at most 0.5 seconds for the lock when it writes its own exit line, because a console event leaves it only a few seconds. It waits up to 5 seconds when it writes a line at start for an old watcher, because several watchers can start at once, for example after the computer resumes. After that wait it drops its line and writes nothing to either file; its pid file stays, so the next watcher for the name reports the exit as `previous watcher ended without logging`.

## Check an install

`cq doctor` checks an install and its queue. For each problem it says what is wrong and how to fix it. Run it after the install, after an upgrade, or when sessions do not get their messages.

```text
cq doctor 1.19.0

Queue root
  OK    D:/queue (from CQ_ROOT)
  OK    the layout is complete

Messages
  WARN  worker-b: 1 dead letter
        fix: read why with `cq list --as worker-b`; have the sender send again if it still matters. A file here can be the only copy of its message: only the owner removes it, never a session

Summary: 2 OK, 1 WARN, 0 FAIL
```

The example is shortened. When several names have the same problem and the same fix, the text prints them on one line, `worker-a, worker-b: ...`, with the fix once. The summary still counts each name. `FAIL` means that something is broken. `WARN` means that something needs a look, but `cq` works.

| Check ID | What it checks |
| --- | --- |
| `cq.version`, `cq.path` | The version and path of this `cq`, and whether `cq` on `PATH` is the same file. When you run a new build by its path, a `WARN` here is normal. |
| `root.path`, `root.exists`, `root.layout` | Which queue root is used and why, and whether it is an absolute path to a folder with the full layout. |
| `root.readable`, `root.writable` | Whether the access rights let you read the root's folders and add files to them. |
| `root.private_copy` | Windows only. Warns when the root is under `AppData`, where Windows can give an app a private copy ([marker test](SETUP.md#check-that-agents-write-the-root-for-real)), or when `LOCALAPPDATA` or `APPDATA` is not an absolute path, so that it cannot tell. |
| `config.file`, `config.setting` | Whether `config.toml` is valid, and where each setting comes from. A value is never printed. Warns when the rules path is relative or names no file. |
| `config.send_limits` | The send limits in use. They are fixed, so this is always `OK`. |
| `watcher.state`, `watcher.version` | For each name: running, stopped, ended without a clean stop, asleep or a stale heartbeat, with the count of unclaimed and claimed messages when nothing runs and there are any, and whether a running watcher has an older or newer version than this `cq`. |
| `messages.unclaimed`, `messages.claimed` | Tasks that wait longer than the [overdue limits](#overdue-tasks). |
| `messages.unread` | Info and result messages, and messages whose type cannot be read, that wait unclaimed for 24 hours or more. |
| `messages.dead`, `messages.tmp`, `messages.readable` | Dead letters, files left in `tmp/` for an hour or more, and message folders that cannot be read. The last one is listed only when it fails. |
| `queue.pause`, `locks.state` | Whether `PAUSE` exists, each hold of a [remote computer](#remote-computers), and each held, stale or orphaned [lock](#locks). |
| `agents.claude_hook`, `agents.claude_idle_hook` | Whether the user's Claude Code settings run `cq session-start`, and `cq turn-end` when `idle-alerts` lists a worker. The command can be part of a longer shell line. When there are hooks but none names the command, for example because a script runs it, the check says that it cannot tell. It says the same, with the reason, when `disableAllHooks` is `true` or when the SessionStart matcher may leave out `startup`. Project settings are not read. |
| `agents.skills` | Whether the installed `cq-start` and `cq-stop` skills are the same as in this `cq`. |
| `agents.home` | Listed only when the home folder is unknown, so the hooks and skills were not checked. |

- **One name.** `--as B` limits the watcher, message and lock checks to `B`. A bad name exits 5.
- **No usable root.** Without a root that it can open, `cq doctor` leaves out the checks of settings, watchers, messages and locks. It still checks `cq` and the agent setup.
- **Dead letters.** The count is that of `cq list`. Other files in `dlq/B/`, whose names are not a message ID, are counted apart.
- **What it never prints.** Message subjects and bodies, session keys, tokens, the `--for` text of a lock, and values from settings files.
- **Limits.** `root.writable` looks at access rights only. A sandbox or antivirus software can still refuse a write or redirect it. An `OK` for `root.private_copy` says where the root is, not that every agent writes it for real.

`--json` prints one object with the same results. The field names and check IDs are stable, and every field is always there. New checks can be added. A check that runs for several names has the same ID for each, with the name in `subject`. The JSON never puts several names in one entry:

```json
{
  "program": "cq doctor",
  "version": "1.19.0",
  "summary": { "ok": 2, "warn": 1, "fail": 0 },
  "checks": [
    {
      "id": "messages.dead",
      "group": "Messages",
      "subject": "worker-b",
      "status": "warn",
      "detail": "1 dead letter",
      "fix": "read why with ..."
    }
  ]
}
```

`status` is `ok`, `warn` or `fail`. `subject` and `fix` can be `null`; `fix` is `null` for `ok`. Do not parse `detail` and `fix`: their text can change.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | OK |
| 1 | `claim`: the message is no longer in the inbox (another claim won, or a duplicate event). Ignore it. `lock take` and `lock status`: another name holds the lock. `lock release`: the lock is not held, or not by this name. `lock break`: the lock is not held. |
| 2 | A rename still failed after 3 retries over 1 second. `lock wait`: the lock is still held at `--max`. |
| 3 | `claim`: the message is invalid and went to `dlq/`. The sender was told, when known. |
| 4 | `done` or `dispatch` completion: the message is finished, but the reply was not sent. This includes `done --reply` or `done --reject` on a claimed file that cannot be read. For a remote task: the answer could not be put into the outbox, or a power cut could undo the move of the task. |
| 5 | Refused: bad name, body over 20 KB, hop limit, a pair, recipient or sender limit, `PAUSE`, a hold of a [remote computer](#remote-computers), missing parent, a name reserved for the bridge, bridge files in a format that this `cq` does not support, a remote session or computer that is not registered or has no rule for this, a full outbox, a second answer to a remote task, a watcher already running, `done --reply` or `send --reply-to` on a `result` or `info`, or `sleep` of another name by a name that is not a coordinator. `lock`: a bad lock name, `--as owner`, `--for` over 200 characters, `--owner` or `break` by a name that is not a coordinator, or a session acting as a name other than its recorded one. `remote lift`, `settle` and `clean`: also no terminal, a wrong answer, something that changed meanwhile, a file that names two computers, or a folder that is a link or a junction. `remote clean`: also an active computer while a bridge runs. `watch --agy-broker`: a job record that is torn, unknown or needs review, a claimed message without a record, or more than one unfinished record. `watch --to-agy-session`: also a watcher that already holds the name. |
| 6 | `done`: the message is not claimed by this session. `requeue`: the message is not in this session's `rejected/` folder. `remote`: the computer, the session or the transfer is not known. |
| 7 | `watch`: the name is asleep (`sleep/<name>` or a stop flag of a remote computer exists). Do not re-arm. `status`: the name is asleep. |
| 8 | `watch --to-inbox`: the session's inbox could not be reached, or took no data for 5 seconds, after 4 tries. The session has probably ended. `watch --to-agy-session`: the launching process exited, the address failed 3 connects in a row, agentapi failed 4 times in a row, the agentapi path no longer opens the file checked at start, or no `started` came within `ack_minutes`. `--to-inbox`: start the watcher again with the same line. `--to-agy-session`: follow the stop line it prints last; when no `started` came, it says not to restart, because a restart would stop again at once. |
| 9 | `watch --to-codex`: `codex queue` failed 4 times in a row. Nothing wakes the Codex chat until the watcher is started again. |
| 10 | `status`: no watcher runs for the name, and it is not asleep. |
| 11 | `watch --to-agy`: an `agy` turn failed 4 times in a row, or ran in another conversation. Nothing wakes the conversation until the watcher is started again. With `--agy-broker`: a job needs review, or `agy` could not start 4 times in a row. With `--to-agy-session`: a job needs review, or 4 replies in a row were not valid. |
| 12 | `doctor`: at least one check has the status `FAIL`. |
| 64 | Bad arguments or bad JSON input, `done` input without `--reply` or `--reject`, `watch --to-inbox` without `CLAUDE_CODE_MESSAGING_SOCKET` or `CLAUDE_CODE_MESSAGING_TOKEN`, or `watch --to-codex` with an empty thread, an empty prompt or a Codex executable that cannot be found, or `watch --to-agy` with an empty conversation ID, an empty prompt or an `agy` executable that cannot be found, or `watch --agy-broker` without `--agy-allow-from`, with a bad exchange folder or path, a prompt without `{request}` and `{reply}`, on Windows without a valid `--agy-sandbox-sid`, or off Windows with `--agy-sandbox-sid`. `watch --to-agy-session` with any other flag, on Linux, in a build without `CQ_DEFAULT_ROOT`, with a missing or bad `[agy-session.NAME]` table (including `sandbox_sids` off Windows or a relative `exchange`), with no conversation ID (neither `ANTIGRAVITY_CONVERSATION_ID` nor `conversation` in the table) or two that differ, or when a start check fails. A bad `CQ_OVERDUE_UNCLAIMED_MINUTES` or `CQ_OVERDUE_CLAIMED_MINUTES` value for `list --overdue`, a coordinator's `watch` or `cq-top`. A bad `CQ_LOCK_STALE_MINUTES` value for `lock` or a coordinator's `watch`. A problem in `config.toml` in the queue root is not an error: `cq` warns on stderr and ignores the bad part (see [Setup](SETUP.md#configtoml)). |
| 70 | Dispatch timeout/interruption (task stays claimed), or any other error (I/O, `CQ_ROOT` missing or not initialised). |

`send` and `done` exit 0 once the message is written or moved, even when stdout or stderr is closed and the ID, the `done` line or a note cannot be printed. The `remote` commands do the same once their change is made. Before 1.18.1 they could exit 101 here, and a retried `send` sent a duplicate.


## Layout

```text
CQ_ROOT/
  config.toml                optional settings: rules, tz, tz_label (edited by the owner; see Setup)
  tmp/                       temp files, renamed into inboxes
  inbox/<name>/              new messages
  inbox/<name>/.processing/  claimed messages
  done/<name>/               finished messages (pruned after 14 days by cq done and cq watch; kept at least 1 day after cq done)
  rejected/<name>/           declined messages and reason files (pruned after 14 days, as done/)
  dlq/<name>/                invalid messages and reason files (never pruned)
  heartbeat/<name>           time of the watcher/dispatcher heartbeat (every 30 s)
  heartbeat/<name>.lock      locked by the running watcher or dispatcher
  heartbeat/<name>.claim.lock serialises claim, done and requeue for this recipient
  heartbeat/<name>.pid       the running watcher/dispatcher process ID
  heartbeat/<name>.watcher   its record: pid, cq version, the supported formats of the bridge files and, for --to-inbox, the inbox address and a 16-digit SHA-256 prefix of the token (never the token)
  heartbeat/<name>.overdue   overdue task IDs a coordinator's watcher has reported, one per line
  heartbeat/<name>.lock-alerts orphaned and stale lock takes a coordinator's watcher has reported, one per line
  dispatch/<name>/<id>/       Codex logs and completion state, or agy broker job records (not auto-pruned)
  agy-exchange/<name>/        default agy broker exchange folder (Low label on Windows)
  members/<key>              the name owned by a session (a Claude Code session, `codex-NAME` for a `--to-codex` watcher, or `agy-NAME` for a `--to-agy` or `--to-agy-session` watcher), the UTC time it was recorded, the watcher's working folder, and its mode (monitor, inbox, codex, agy or agy-session)
  sleep/<name>               while it exists, the name is asleep (by, time, reason)
  coordinators               names that may sleep other names, one per line (edited by the owner)
  idle-alerts                `worker lead` pairs for cq idle-alert, one per line (edited by the owner)
  idle/<name>                the UTC time of the last idle alert for the name
  idle/<name>.lock           locked by cq idle-alert while it checks, sends and records
  idle/<name>.turn-end       the last turn end, written by cq turn-end and removed by the name's watcher
  idle/<name>.turn-end.lock  locked while the turn end is written, checked or removed
  PAUSE                      while it exists, watchers print nothing and cq send refuses
  bridge/                    shared with cq-bridge: aliases, holds, stop flags and messages of remote computers, and its state and log (see Remote computers; no folder without a bridge)
  watch-exits.log            one line per watcher exit (see Watcher status and exit log)
  watch-exits.log.lock       locked while a watcher appends its line or renames the log
  watch-exits.log.old        the previous log, once it passed 1 MiB
  locks/<lock>.lock          while it exists, the lock is held (JSON: holder, time, --for text)
  locks/<lock>.guard         locked while a lock is released or broken (never removed)
  locks.log                  one line per lock take, release, break and report (see Locks)
  locks.log.lock             locked while a line is appended or the log renamed
  locks.log.old              the previous log, once it passed 1 MiB
```

`cq` and `cq-top` read only the files and folders listed above. They ignore any other file or folder in the root, so your own files, such as `SESSION-RULES.md` and `watchers.json`, can live there.

The control files (`coordinators`, `idle-alerts`, `sleep/`, `PAUSE` and `config.toml`) are cooperative. `cq` does not authenticate who writes them: any process with write access to the root can edit them, so trust them as much as a message. Sessions without a sandbox run as the same OS user and can all edit them. An OS or agent sandbox, such as Antigravity broker and session mode, still applies. See the [safety model](OVERVIEW.md#safety-model).

Moves into and between these folders never replace an existing file. See [Messages](DESIGN.md#messages).

Message format: [`schema/message.v1.json`](../schema/message.v1.json). One file per message, `<id>.json`, UTF-8 without BOM. IDs are `<UTC yyyymmddThhmmssZ>-<from>-<4 hex>`. Readers ignore unknown fields.

To stop all queue traffic at once, create a file named `PAUSE` in the queue root (for example `touch "$CQ_ROOT/PAUSE"`). While it exists, watchers announce nothing, and every `cq send` and `cq lock take` is refused (exit 5). Release, break, status, list and wait still work. Remove the file to resume; waiting messages are then announced. `cq list`, `cq list --overdue` and `cq-top` still work under `PAUSE`, because they only read. A hold of a [remote computer](#remote-computers) does the same as `PAUSE`; end it with `cq remote lift`.

## Codex dispatch

`dispatch` requires an explicit executable, workspace, trusted scope file and sender allowlist. Paths must be absolute. It holds the same lock as `watch`; it has no takeover option. It scans every second, observes PAUSE and the holds of [remote computers](#remote-computers), and handles the current inbox once with --once. Each task starts `codex exec` with stdin data, structured output, no interactive approvals and an explicit read-only (default) or workspace-write sandbox. Hooks and user configuration are disabled for that invocation. Info/result messages finish without starting Codex. Disallowed senders are rejected. If that rejection cannot be answered, for example because of the hop or rate limit, or because no rule allows an answer to a remote computer, the message still goes to `rejected/` with the reason. The job is recorded `completed`, the dispatcher prints `CQ-DISPATCH id=ID status=rejected reply=not-sent`, and it continues.

Agent failures become failed results; a successfully delivered failed result leaves dispatch running (exit 0 with --once). Timeout/interruption leaves work claimed and exits 70. Completion failures preserve their existing cq exit code. Claimed tasks and unresolved dispatch records refuse restart with exit 5. A job folder whose `state.json` is missing or not valid JSON counts as unresolved. See [recovery](agents/CODEX-DISPATCH.md#failure-handling-and-recovery) before restarting. No automatic retry occurs.

A dispatcher waits for PAUSE to clear before completion if it appeared during a run. Its PID file allows an explicitly requested watch --takeover to stop it. Heartbeats occur at startup and every 30 seconds. A pre-existing job directory refuses the message before claim.
