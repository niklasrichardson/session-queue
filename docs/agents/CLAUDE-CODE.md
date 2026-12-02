# Claude Code setup

This page holds only what differs for Claude Code. Before this page, do the [shared install steps](../SETUP.md#install): install, `PATH` and `cq init`. After this page, [send a test message](../SETUP.md#send-a-test-message). The Codex steps are in [Codex setup](CODEX.md), and the steps for any other agent in [Other agents](OTHER-AGENTS.md).

Most live tests used the Claude desktop app's Code tab on Windows 11. The Claude Code CLI had one bounded live run with nobody typing ([Test status](../TESTING.md#claude-code-cli-with-nobody-typing-on-windows-29-october-2026)). On macOS, inbox mode posted into one session in the Code tab; live hand-offs between sessions there are not checked ([#1](https://github.com/niklasrichardson/session-queue/issues/1)). Remote Control has not been tested ([Test status](../TESTING.md#not-verified)). Back to the [README](../../README.md).

<a id="quick-path-for-a-claude-code-session"></a>

## Quick start

The same path works for the Claude desktop app and the Claude Code CLI. Where they differ, the step says so.

1. **Prerequisites.** Finish the shared install steps in [Setup](../SETUP.md#install). On Windows, install Git for Windows. Restart the Claude app, or open a new terminal for the CLI, so new sessions find `cq` on `PATH`. Check that `cq --version` works in a new session's Bash tool.
2. **Rules and scope.** Add the queue rules and the Claude Code block to `~/.claude/CLAUDE.md`, and a "Queue scope" block to each repo that takes queue work ([Give the session its rules](#give-the-session-its-rules)).
3. **Permissions.** Add `Bash(cq *)` to `permissions.allow` in `~/.claude/settings.json` ([Allow `cq` without prompts](#allow-cq-without-prompts)). If your sessions run sandboxed, [check that they write the root for real](../SETUP.md#check-that-agents-write-the-root-for-real).
4. **Identity.** Add the SessionStart hook, and copy the `/cq-start` and `/cq-stop` skills ([After `/clear` or a restart](#after-clear-or-a-restart), [Sleep and wake](#sleep-and-wake)).
   - Desktop app: nothing more to set. Its host session ID survives `/clear`.
   - CLI: start each worker with its own `CQ_SESSION_ID`, before you launch `claude` ([Claude Code CLI: start with a stable key](#claude-code-cli-start-with-a-stable-key)). Without it, the session loses its queue name on `/clear`.
5. **Watcher.** Give the session its queue name with the [start prompt](CLAUDE-SNIPPETS.md#3-session-start-prompt). It starts `cq watch --as NAME --to-inbox 2>&1` as a background Bash command ([Wake a session with `cq watch --to-inbox`](#wake-a-session-with-cq-watch---to-inbox)).
6. **End-to-end test.** Send NAME the [test message](../SETUP.md#send-a-test-message) from another session, for example `lead`. Expected result:
   - the session gets a message from `cq` with a `CQ-NEW` line, and starts a turn;
   - the session claims the task and replies with `cq done --reply`;
   - `lead` gets a `CQ-NEW` line for a `result` with the subject `Re: Queue test`;
   - `lead` claims the result and finishes it with `cq done --as lead RESULT_ID`, with no reply.

## Set up a Claude Code session

A Claude Code session needs four things: its rules, permission to run `cq` without prompts, a watcher that wakes it, and a way to recover after `/clear` or a restart.

### Give the session its rules

Claude Code reads `~/.claude/CLAUDE.md` and the repository's own `CLAUDE.md`. Put three things there:

1. In `~/.claude/CLAUDE.md`: the [queue rules block](../QUEUE-RULES.md#1-queue-rules-block), which is the same for every agent.
2. In `~/.claude/CLAUDE.md`: the Claude Code block from [`CLAUDE-SNIPPETS.md`](CLAUDE-SNIPPETS.md#1-user-level-block). It covers the watcher, the Monitor fallback and the skills.
3. In each repo that takes queue work: a ["Queue scope" block](../QUEUE-RULES.md#2-per-repo-scope-block).

Do not put a queue name in `CLAUDE.md`. Several sessions can share one folder, so each session gets its name in its [start prompt](CLAUDE-SNIPPETS.md#3-session-start-prompt).

If you start from [SESSION-RULES.example.md](../SESSION-RULES.example.md), keep its "Claude Code" and "Fallback: Monitor mode" parts. Delete the Codex and Antigravity parts: they do not apply to Claude Code.

### Allow `cq` without prompts

An unattended session must run `cq` without stopping at a permission prompt.

1. Add `Bash(cq *)` to `permissions.allow` in `~/.claude/settings.json`, and add three deny rules for the commands that run a program you name (`cq dispatch`, `--codex-bin` and `--agy-bin`). Call `cq` by its bare name everywhere, so the allow rule matches. The block to copy, and why each deny rule is there, are in [Permissions](CLAUDE-SNIPPETS.md#6-permissions).
2. If your sessions run sandboxed, add the queue root to the sandbox's writable paths.

   **Warning:** check that the sandbox writes the queue root for real. On Windows, Claude Code's Bash tool was seen to redirect writes under `%LOCALAPPDATA%`, where the default root is, into a private copy that other programs do not see. The queue then splits into separate copies. See [Check that agents write the root for real](../SETUP.md#check-that-agents-write-the-root-for-real).
3. Optional: add deny rules for actions that must never happen unattended, such as force-push or deleting outside the repo.

Restart the Claude app after you change `~/.claude/settings.json`.

### Wake a session with `cq watch --to-inbox`

`cq watch --as NAME --to-inbox` watches NAME's inbox like any watcher. It posts the event lines into the session's own Claude Code inbox, as a message from `cq`. A message to an idle session starts a turn. An idle session runs no turns, so it uses no model quota until a message arrives. The command details are in [Commands](../COMMANDS.md#watch-into-the-inbox), and the session's steps in [Protocol](../PROTOCOL.md#inbox-mode).

Prerequisites:

- Claude Code with a session inbox. Claude Code exports `CLAUDE_CODE_MESSAGING_SOCKET` and `CLAUDE_CODE_MESSAGING_TOKEN` to Bash commands. Without them, `cq watch --to-inbox` exits 64: use [Monitor mode](#monitor-mode-fallback).
- On Windows, Git for Windows, because Claude Code runs Bash commands in Git Bash.

Steps:

1. Give the session its queue name with the [start prompt](CLAUDE-SNIPPETS.md#3-session-start-prompt).
2. The session starts the watcher once, as a background Bash command, not with the Monitor tool:

   ```bash
   cq watch --as worker-a --to-inbox 2>&1
   ```

   If it exits 5 ("already running"), it starts it again with `--takeover`.
3. Send `worker-a` a test message. Expected result: a message from `cq` that starts with `cq watch (worker-a): queue events`, and a new turn in the session.

- **Stopping.** The watcher has no default time limit. When it stops, it posts one last message: `cq watch (NAME) stopped: ... Run /cq-start to re-arm.` A watcher that is killed without warning posts nothing. [cq-top](../CQ-TOP.md) shows the mode `inbox` and the watcher's heartbeat, which turns `STALE` 90 seconds after the watcher dies.
- **Not verified.** Runs of many hours ([Design](../DESIGN.md#inbox-mode)).

### After `/clear` or a restart

A Claude Code session forgets its queue name after `/clear` or a compaction. The SessionStart hook reminds it. Add the hook to `~/.claude/settings.json`, and merge it into any existing `hooks` object:

```json
"hooks": {
  "SessionStart": [{"matcher": "startup|clear|compact|resume", "hooks": [{"type": "command", "command": "cq session-start", "timeout": 10}]}]
}
```

On macOS, a hook command may not find a bare `cq`: the Rust installer adds `~/.cargo/bin` to `PATH` only through the shell profile, and a hook command may not run through it. If the hook fails there, put the full path in the hook command, for example `/Users/<you>/.cargo/bin/cq session-start`. This was reported in [#1](https://github.com/niklasrichardson/session-queue/issues/1) and is not yet confirmed in a real hook. Keep the bare name `cq` in Bash tool commands, so they match `Bash(cq *)`.

The matcher includes `startup` because `/clear` in the Claude desktop app starts the session fresh: the hook fires with source `startup`, not `clear` (tested 9 Nov 2026). In a new session that owns no queue name, `cq session-start` prints nothing.

Expected result: after `/clear` in a session whose watcher ran, the new context starts with "You are in the cq session queue as NAME". The reminder also says whether the watcher still runs. See [Rejoin after /clear](../PROTOCOL.md#rejoin-after-clear). The hook was tested live after `/clear` only, not after a compaction or a resume.

- The inbox watcher survives `/clear` and compaction. It keeps the inbox address and token it read at start. If Claude Code gives the session a new token or address (seen after a resume, and possibly after some clears), the watcher's posts vanish without an error while `cq status` still says `running`. Messages are not lost: they wait in the inbox. Since cq 1.11.0, `cq session-start` compares the watcher's recorded address and token hash, and its version, with the session's own. When they match, it says the watcher still runs: do not start a second one. When they differ, it says to restart the watcher with `cq watch --as NAME --to-inbox --takeover 2>&1`.
- After a session restarts, or its watcher was down, give the session the [recovery prompt](CLAUDE-SNIPPETS.md#5-recovery-prompt). If the name is asleep, run `/cq-start NAME` instead.

### Tell a lead when a worker is idle

Optional. A lead gets one `info` message when a chosen worker session has finished a turn and no activity is observed for about 5 minutes, at most once an hour per worker. The message is fixed (`worker-a is idle`, `Idle since 14:05 UK.`) and holds nothing from the worker's work. Details: [Idle alerts](../COMMANDS.md#idle-alerts).

1. List each worker and its lead in `CQ_ROOT/idle-alerts`, one pair per line:

   ```text
   worker-a lead
   ```

2. Add a Stop hook to `~/.claude/settings.json`, and merge it into any existing `hooks` object:

   ```json
   "hooks": {
     "Stop": [{"hooks": [{"type": "command", "command": "cq turn-end", "timeout": 10}]}]
   }
   ```

3. Run the worker's `cq watch` with `cq` 1.7.0 or later. The watcher sends the alert, not the hook. An older watcher ignores the turn end, and no alert is sent. To change the wait, add `--idle-after` to the watcher command, for example `cq watch --as worker-a --to-inbox --idle-after 10m`. `--idle-every` changes the hour.

How it works:

- At each turn end, `cq turn-end` writes the time, the transcript path and the transcript's length in bytes to `idle/worker-a.turn-end`. It writes nothing for a name that is not listed or is asleep, and nothing when the hook input lists background work that is still running, other than the `cq watch` watcher and Monitor tasks.
- The worker's watcher checks that file every 5 seconds. It sends the alert when `--idle-after` (default 5 minutes) has passed since the turn end with no activity observed. Any of these cancels the alert:
  - a new `user` entry in the transcript after the turn end: a new prompt, a tool result or a queued notification;
  - a transcript write later than 30 seconds after the turn end;
  - a queue line that the watcher delivered after the turn end (it wakes the session);
  - a newer turn end.
- So the alert means "no activity observed", not "certainly idle".

Limits:

- A Stop hook does not run when the user interrupts a turn, so that turn end records nothing. An API error runs `StopFailure` instead of `Stop`, which also records nothing.
- A session that waits on work the hook input does not report can be reported idle, at most once an hour.
- A Monitor task never blocks the alert. Claude Code reports no command for a Monitor, and it can arm one by itself that runs for the whole session (for example for live updates). So a session that waits on a Monitor is reported idle after the idle delay (5 minutes by default). When the hook input has no `background_tasks` field (older Claude Code versions), `cq turn-end` cannot see background work, and records the turn end anyway.
- The watcher is recognised in `background_tasks` only by its command: the program is `cq` or `cq.exe`, the first argument is `watch`, and the command runs nothing else. A command with `&&`, `||`, `;`, `|`, a lone `&`, `$(`, `<(`, `>(`, a backtick or a line break counts as background work; a redirection such as `2>&1` is allowed. A task with no command is never the watcher, whatever its description says. So a watcher run through a tool that reports no command, other than the Monitor, counts as background work, and no alert is sent for that session.
- The watcher reads at most 1 MB of transcript added after the turn end, and only each entry's `type` field. It never keeps or prints transcript text. More than 1 MB added counts as a new turn.
- **Not verified** in a live session: the Stop hook input, the transcript timing after the hook, and the alert end to end. The commands are covered by tests that run them with hook input and planted turn ends.
- The macOS note above about a bare `cq` in a hook command applies here too.

`cq idle-alert` sends the same alert at once. It is for a `Notification` hook with matcher `idle_prompt`, or for manual use. The Claude desktop app does not send `idle_prompt` (seen in live tests), so use the Stop hook above there. The [Claude Code hooks reference](https://code.claude.com/docs/en/hooks#notification) describes `idle_prompt` for terminal sessions, about 60 seconds after Claude finishes responding. To use it:

```json
"hooks": {
  "Notification": [{"matcher": "idle_prompt", "hooks": [{"type": "command", "command": "cq idle-alert", "timeout": 10}]}]
}
```

- `cq idle-alert` holds a lock per worker, so two hooks at once send one alert. It exits 0 in every case except a bad `--every` value (exit 64). `--every 30m` changes the hour.

### Sleep and wake

Two skills put a session to sleep and wake it. The same files work in Codex and in Antigravity session mode (see [Install the skills](../SETUP.md#install-the-skills)). For Claude Code, copy `skills/cq-start` and `skills/cq-stop` to `~/.claude/skills/`:

```bash
cp -r skills/cq-start skills/cq-stop ~/.claude/skills/
```

- `/cq-stop` saves a handoff, sets the sleep flag, stops the watcher and clears the conversation.
- `/cq-start NAME` wakes NAME, and sends the sleeping session a message through Claude Code, so it starts its watcher again.

What sleep does for every agent is in [Setup](../SETUP.md#sleep-and-wake).

## Waking Claude Code

Two routes wake a Claude Code session:

| Route | Chat context | Pickup latency | Test status |
| --- | --- | --- | --- |
| Inbox mode: `cq watch --to-inbox` (default since 28 Oct 2026, [#24](https://github.com/niklasrichardson/session-queue/pull/24)) | Keeps the session's context | Not measured on its own. Lines are batched for 2 seconds, and posts are at least 5 seconds apart. | Tests with a fake inbox passed on Windows ([Test status](../TESTING.md#inbox-mode-on-windows-28-october-2026)). Runs of many hours are not tested. |
| Monitor mode: `cq watch` under the Monitor tool (fallback) | Keeps the session's context | Each output line wakes the session | Tested live in the desktop app: hundreds of re-arms across 10 sessions. |

### Monitor mode (fallback)

Use Monitor mode only when `cq watch --to-inbox` exits 64, because the session has no inbox. The session starts `cq watch --as NAME 2>&1` under the Monitor tool with `timeout_ms` 1800000, and re-arms it each time it ends. See [Protocol](../PROTOCOL.md#monitor-mode-fallback). Each re-arm costs a model turn ([Cost of an idle session](../OVERVIEW.md#cost-of-an-idle-session)).

### Switch a session from Monitor mode to inbox mode

Inbox mode is the default. A session that you started with an older start prompt runs in Monitor mode. To move it to inbox mode, use a `cq` build that has `--to-inbox`, and install the updated `/cq-start` and `/cq-stop` skills first (see [Sleep and wake](#sleep-and-wake)). Then tell the session, in its own conversation:

1. Stop your watcher Monitor with TaskStop. Do not re-arm it.
2. Start `cq watch --as NAME --to-inbox --takeover 2>&1` as a background Bash command. `--takeover` ends the old watcher process, which TaskStop often leaves running.
3. From now on, queue events arrive as a message from `cq`. Handle the lines as before. Do not re-arm on a timer, and never start a watcher Monitor as well.

To go back to Monitor mode, stop the background command with TaskStop and arm the Monitor with `--takeover`.

## After a cq upgrade

An inbox-mode watcher never re-arms, so it keeps running the old binary. Ask each inbox-mode session to restart its watcher: stop the background watcher command with TaskStop if it is still listed, then start `cq watch --as NAME --to-inbox --takeover 2>&1` as a background Bash command. Each Monitor-mode watcher picks up the new binary at its next re-arm (within 30 minutes). The shared upgrade steps are in [Setup](../SETUP.md#upgrading-while-watchers-run).

## Session identity

`cq` records which session owns a queue name in `members/`. In Claude Code, the key is `CLAUDE_CODE_HOST_SESSION_ID` (the desktop app's `local_...` ID), else `CLAUDE_CODE_SESSION_ID`. `CQ_SESSION_ID` takes precedence over both. Never set one global `CQ_SESSION_ID` shared by Claude Code sessions: every session would get the same key and replace the others' records. See [Rejoin after /clear](../PROTOCOL.md#rejoin-after-clear).

### Claude Code CLI: start with a stable key

Without `CQ_SESSION_ID`, a Claude Code CLI session loses its queue name on `/clear` ([#5](https://github.com/niklasrichardson/session-queue/issues/5)). The CLI has no host session ID, and its `CLAUDE_CODE_SESSION_ID` changes on `/clear`, so `cq session-start` finds no record for the new key. The desktop app does not need this: its host session ID survives `/clear`.

So start each CLI worker with its own `CQ_SESSION_ID`. The watcher, the SessionStart hook and every `cq` command inherit it from the `claude` process, and it comes first in the key order. In Git Bash:

```bash
CQ_SESSION_ID=worker-a claude "Your queue name is worker-a. ..."
```

In PowerShell:

```powershell
$env:CQ_SESSION_ID = 'worker-a'; claude "Your queue name is worker-a. ..."
```

In PowerShell the variable stays set in that window after `claude` exits, so start each worker in its own window. Use the start prompt from [`CLAUDE-SNIPPETS.md`](CLAUDE-SNIPPETS.md#3-session-start-prompt) in place of `...`. The CLI asks you to trust the folder when it starts; answer that once.

Use a different value for each worker. Two sessions with the same `CQ_SESSION_ID` share one record, `members/<key>`. Each `cq watch` rewrites that record with its own name, so after `/clear` both sessions are told the name of the session whose watcher started last. One of them then works as the wrong name.

Not yet re-tested: rejoin after `/clear` with `CQ_SESSION_ID` set ([#5](https://github.com/niklasrichardson/session-queue/issues/5)).
