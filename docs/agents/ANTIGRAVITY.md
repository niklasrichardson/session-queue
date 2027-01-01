# Antigravity setup

This page holds only what differs for Antigravity: the Antigravity CLI (`agy`) and the Antigravity desktop app (the App). Before this page, do the [shared install steps](../SETUP.md#install): install, `PATH` and `cq init`. After this page, [send a test message](../SETUP.md#send-a-test-message). Other agents are in [Other agents](OTHER-AGENTS.md). Back to the [README](../../README.md).

**Session mode is in daily use in the App.** [Session mode](#session-mode) (`cq watch --as NAME --to-agy-session`, Windows and macOS) has been in daily use in the App on Windows since about 19 Nov 2026. The user starts it with the `/cq-start` skill in the App conversation. From 19 to 30 Nov 2026, two App sessions finished 82 of 82 jobs ([Test status](../TESTING.md#antigravity-app-session-mode-in-daily-use-on-windows-19-to-30-november-2026)).

**The CLI watcher and broker mode are experimental.** `cq watch --as NAME --to-agy CONVERSATION_ID` wakes an Antigravity CLI conversation. On 6 Nov 2026, the watcher woke a real `agy` conversation on Windows 11, and the turn claimed and finished a message ([Test status](../TESTING.md#antigravity-cli-live-use-on-windows-6-november-2026)). The `agy` command that it runs was also tested by hand, and the watcher has automated tests with a fake `agy` ([Test status](../TESTING.md#antigravity-cli-wake-on-windows-6-november-2026)). A long run of the CLI watcher is not tested. Options, output and exit codes are in [Commands](../COMMANDS.md#wake-an-antigravity-cli-conversation).

**Which mode.** In the App on Windows or macOS, use [session mode](#session-mode): the open session starts the watcher itself when you run `/cq-start`. Print mode without broker (the quick start below) is for the sandbox off, or for Linux: on Windows and macOS a sandboxed turn cannot write the queue root. In the CLI on Windows or macOS with the sandbox on, use [broker mode](#broker-mode) (a watcher outside the conversation) or session mode (CLI or App).

## Quick start

1. **Prerequisites.** Finish the shared install steps in [Setup](../SETUP.md#install), with one absolute `CQ_ROOT` for every session. Install the Antigravity CLI (`agy`) on the same machine as the queue root. The watcher runs `agy` from `PATH` unless you pass `--agy-bin PATH`. Note the ID of the conversation to wake. How to read that ID in `agy` is not covered here.
2. **Rules and scope.** Put the queue rules in the conversation's instruction file (`GEMINI.md` or `AGENTS.md`), with a section for NAME ([Give the conversation its rules](#give-the-conversation-its-rules)). Add a ["Queue scope" block](../QUEUE-RULES.md#2-per-repo-scope-block) to the repo.
3. **Permissions.** Check that a print-mode turn can run `cq` without an approval prompt ([Allow `cq` without prompts](#allow-cq-without-prompts)). Also check that `agy` writes the queue root for real ([Check that agents write the root for real](../SETUP.md#check-that-agents-write-the-root-for-real)).
4. **Identity.** Nothing to set in the conversation. The watcher records itself as `agy-NAME` in `members/`, or under `CQ_SESSION_ID` if you set it for the watcher. Each wake prompt names NAME.
5. **Watcher.** Start `cq watch --as NAME --to-agy CONVERSATION_ID` in the background, outside the conversation ([Start the watcher](#start-the-watcher)). Do not keep the conversation open in an interactive `agy` while the watcher runs ([Open conversation](#open-conversation)).
6. **End-to-end test.** Send NAME the [test message](../SETUP.md#send-a-test-message) from another session, for example `lead`. Expected result:
   - the watcher prints one line when a turn starts, and one when it ends;
   - the turn claims the task and replies: `cq list --as NAME` shows no `UNCLAIMED` line for it;
   - `cq list --as lead` shows an `UNCLAIMED` `result` with the subject `Re: Queue test`;
   - `lead` claims the result and finishes it with `cq done --as lead RESULT_ID`, with no reply.

## Set up a conversation

### Give the conversation its rules

Put the [queue rules](../QUEUE-RULES.md) in the conversation's instruction file (`GEMINI.md` or `AGENTS.md`), with a section for NAME. The default prompt is `Queue check as 'NAME'. Follow the 'NAME' section of your instruction file (GEMINI.md or AGENTS.md).`, so name the section after the queue name. If you start from [SESSION-RULES.example.md](../SESSION-RULES.example.md), keep its "Antigravity CLI" part and delete the other agent parts.

### Allow `cq` without prompts

`cq claim`, `cq done` and `cq send` write files in the queue root. A print-mode turn must run them without an approval prompt. In the hand test, a print-mode turn ran `cq --version` without a prompt. The watcher never passes `--dangerously-skip-permissions`.

### Start the watcher

For each batch of new messages, the watcher runs one print-mode turn in the conversation: `agy --conversation CONVERSATION_ID -p PROMPT --output-format json`. Start it in the background, outside the conversation, from any folder. The turn runs in the conversation's own workspace.

```sh
cq watch --as NAME --to-agy CONVERSATION_ID
```

To run several `--to-codex` and `--to-agy` watchers from one PowerShell window, see [Watchers](../WATCHERS.md). That script was tested with a fake `cq` only.

Each wake is a full model turn. In the hand test, a turn took 4 seconds to about 3.5 minutes. In live use, a worker's turn started 3 seconds after the message was sent and ended after 58 seconds.

The watcher drops `CQ-WAKE` and `CQ-OVERDUE` lines ([Commands](../COMMANDS.md#wake-an-antigravity-cli-conversation)). So an Antigravity conversation that is a coordinator gets no wake or overdue alerts. See [Lifecycle by agent](../PROTOCOL.md#lifecycle-by-agent).

### Fallback: scheduled polling

Use this only when no watcher can run, neither print mode, [broker mode](#broker-mode) nor [session mode](#session-mode). Not tested with `cq`.

The conversation calls its built-in `schedule` tool with a `CronExpression` (for example `*/10 * * * *`) and a prompt that tells it to run `cq list --as NAME` and handle any `UNCLAIMED` messages. The general rules for polling are in [Other agents](OTHER-AGENTS.md).

- **Cost.** Each run is a model turn, also when the inbox is empty.
- **No heartbeat.** `cq list` writes no watcher heartbeat and no `members/` record, so [cq-top](../CQ-TOP.md) does not show the conversation as a watcher.
- **Sleep.** `cq sleep` does not stop the schedule. Cancel the schedule task with `manage_task` (`Action: "kill"`). Also write the prompt so that a run ends with no other work when `cq list` prints an `ASLEEP` line.

## Broker mode

Experimental, Windows and macOS (cq 1.15.0 on Windows; Linux exits 64, because the exchange folder there needs trust checks that read POSIX ACLs, which cq does not have yet). On Windows an `agy` turn runs at Low integrity, and on macOS `agy --sandbox` runs under Seatbelt, so neither can write the queue root. In broker mode the watcher claims and finishes each message itself, and the turn only reads one request file and writes one reply file. The turn needs no write access to the queue root.

Windows:

```sh
cq watch --as NAME --to-agy CONVERSATION_ID --agy-broker --agy-allow-from LEAD --agy-sandbox-sid SID
```

macOS:

```sh
cq watch --as NAME --to-agy CONVERSATION_ID --agy-broker --agy-allow-from LEAD
```

- **One turn per message**, oldest first: `agy --conversation ID --add-dir JOBDIR -p PROMPT --output-format json`. The prompt holds only the queue name and two paths, never message text.
- **Allow list.** Repeat `--agy-allow-from NAME` for each sender whose messages get a turn. A task from any other sender is rejected unread; other types are finished unread. If that rejection cannot be answered, for example because of a rate limit, or because no rule allows an answer to a [remote computer](../COMMANDS.md#answer-a-remote-task), the watcher finishes the task without an answer. After a failure that can be short, it tries the answer once more first. It writes `agy job ID status=rejected reply=not-sent`, records why in `state.json`, and goes on. [Session mode](#session-mode) does the same. Sender names are policy, not authentication.
- **Exchange folder.** `--agy-exchange DIR`, an absolute path. Default: `CQ_ROOT/agy-exchange/NAME`. It must not be or contain the queue root, and inside the queue root it must be under `agy-exchange/`. On Windows the watcher creates it with a Low label and a protected DACL: you and SYSTEM get Full control, the sandbox SID gets Modify; an existing folder must have exactly that access, or the watcher exits 64 (its owner may be you or, in an elevated watcher, BUILTIN\Administrators), and a junction anywhere in the path is refused. On macOS the watcher creates the exchange and job folders with mode `0700` owned by you. At start the watcher resolves the path and the queue root (symlinks on Unix, such as `/var` on macOS; 8.3 names, case and `subst` drives on Windows), applies the rules above to the result, and gives agy only the resolved path. If the job folder path leads elsewhere before a turn, the job is held.
- **macOS trust checks.** Every folder from `/` down to the job folder must be on a volume that enforces ownership (not mounted with `MNT_IGNORE_OWNERSHIP`), owned by root or you, and not writable by group or others; a sticky folder such as `/tmp` may be, when the folder in it is yours or root's. Before the sticky-folder check, cq also reads macOS extended ACLs: `DENY` entries (such as `everyone deny delete` on `~` and `~/Library`) are ignored; on parent folders, any `ALLOW` entry for another user or group that grants write, delete, metadata/security change or ownership change, or carries an inherit flag, is refused; on the exchange and job folders, any `ALLOW` entry for another user or group (including read-only) is refused. Linux lacks POSIX ACL checks, which is why broker mode is refused there. Windows does not need the ancestor rule, because the watcher's open handles stop any folder of the path being renamed.
- **Sandbox SID.** `--agy-sandbox-sid` is Windows only (required on Windows; exit 64 on macOS). cq does not derive it. Whether it stays the same across `agy` versions is not known.
- **Files.** The job folder `JOBDIR/ID` holds `request.json` ([schema](../../schema/agy-request.v2.json); cq 1.15 and 1.16 wrote [/1](../../schema/agy-request.v1.json)). The turn writes `reply.json` ([schema](../../schema/agy-reply.v1.json)) as UTF-8, with its shell or its file tool, with the request's `id` and `nonce`, and writes no other file in that folder. `request.json` gives the exact shape of each offered outcome in `reply_format`. The watcher reads it only after every process of the turn has stopped.
- **Shell.** When agy's sandboxed shell starts, it adds an entry to the job folder and to each folder above it, so that the sandbox SID can traverse them. In the live test it added nothing to the exchange and job folders, where the sandbox SID already has Modify. It opens each folder without delete sharing, so the watcher's held handles have no delete access. They still deny delete sharing, so no folder of the path can be renamed during a turn. The entry stays on the folders above the exchange folder, as it does for any `--add-dir` path. An existing exchange folder with that entry (traverse and synchronize, not inherited, for the sandbox SID) is still accepted.
- **Outcome.** A valid reply or reject finishes a task with that text. A turn that succeeded without a valid reply gets a `failed` reply that says the task may have partly run. A failed turn without a reply gets a `failed` reply with agy's status. Info and results are finished without a reply.
- **Job records.** `CQ_ROOT/dispatch/NAME/ID/` holds `state.json`, `completion.json`, `agy.out` and `agy.err`. Records stay after the job.
- **No retry.** A turn that started is never run again. Only a failed spawn is tried again (after 1, 2 and 4 s).

### Held jobs

The watcher holds a job (phase `needs-review`, exit 11) when it cannot be sure what happened: the turn timed out (30 minutes), the watcher stopped while the turn ran, `agy` answered from another or no conversation, a failed turn still wrote a valid reply, or the watcher restarted while a turn may have run. The message stays claimed. At the next start the watcher refuses (exit 5) until a person has looked. It also refuses a torn record, a claimed message without a record, or more than one unfinished record.

1. Make sure no `agy` from that job runs. For a job held in `launching`, also look for an `agy` process that is suspended or that the watcher did not start in a job, and end it.
2. Inspect `state.json` (phase, reason, verdict), `completion.json` if present, `agy.out`, `agy.err`, the exchange job folder and the conversation.
3. Finish the message by hand with `cq done --as NAME ID --reply --status failed` or `--reject`. Do not run the task again unless a person has reviewed its side effects.
4. Move the record folder out of `dispatch/NAME/`, remove the exchange job folder, and start the watcher again.

Live test, 11 Nov 2026, Windows 11, real `agy`, 2 turns: the turn could use the exchange folder through the sandbox SID, and `--add-dir` gave the turn the job folder. In both turns agy's shell did not start (`exebox: creating sandbox: CreateProcessSecurityEnvironment: The process cannot access the file because it is being used by another process`), and agy wrote `reply.json` with its file tool. The cause was the delete access of the watcher's handles; cq 1.15.0 removes it ([Shell](#broker-mode)). After the fix, the shell started in a print turn on a job folder that cq's exchange code held open as the watcher does. Then a full `cq watch --agy-broker` turn ran a task that used the shell: the shell started and wrote `reply.json`, and the watcher finished the message ([test record](../TESTING.md)).

## Session mode

Windows (cq 1.17.0) and macOS (exit 64 on Linux). In daily use in the App on Windows since about 19 Nov 2026 ([Test status](../TESTING.md#antigravity-app-session-mode-in-daily-use-on-windows-19-to-30-november-2026)). The user starts it by running `/cq-start` in the conversation. The open Antigravity session (CLI or App) starts the watcher itself, once, as a background command that bypasses the sandbox. For each message the watcher wakes that same session with `agentapi send-message`, through the exchange folder of [broker mode](#broker-mode). A wake from inside the session works; the agentapi call needs the token that Antigravity gives only to processes that it starts. For the live test results, see [Live gates](#live-gates).

Windows:

```text
C:\<cq folder>\cq.exe watch --as NAME --to-agy-session
```

macOS:

```text
/Users/<you>/.cargo/bin/cq watch --as NAME --to-agy-session
```

### Setup

1. **Build.** Build `cq` with `CQ_DEFAULT_ROOT` set to the queue root ([build-time defaults](../SETUP.md#optional-build-time-defaults)). Session mode uses only that root and exits 64 in a build without it. It ignores `CQ_ROOT` and the other queue settings from the environment. From the environment it reads only the Antigravity session variables, such as `ANTIGRAVITY_CONVERSATION_ID`, which it checks at start ([What the watcher checks at start](#what-the-watcher-checks-at-start)). **The release downloads are built without `CQ_DEFAULT_ROOT`, so they cannot run session mode.** See [#118](https://github.com/niklasrichardson/session-queue/issues/118).
2. **Install.** Put `cq.exe` in a folder whose path has no spaces, for example `C:\<cq folder>\cq.exe`. No sandbox may write it: no Low label and no write grant to a sandbox principal on the file or any folder above it. **No agent workspace (Antigravity, Codex or Claude) may contain the queue root or the `cq.exe` folder.** The watcher checks the ACLs at start (exit 64), but it cannot check two things, so they are setup rules:
   - **Workspaces.** The agent's file tool runs outside the OS sandbox, so the ACL checks do not bind it. In a live test the CLI's file tool wrote into a `cq.exe` folder inside its workspace with no prompt, although the folder's ACL refused the sandboxed shell. It also wrote files in the queue root, outside its workspace, with no prompt; the likely cause is `"allowNonWorkspaceAccess": true` in the CLI's `settings.json` (not yet confirmed by a re-test). So:
     - set `allowNonWorkspaceAccess` to `false` in any CLI that hosts a session-mode watcher;
     - keep the queue root and `cq.exe` outside that session's workspace, and outside every folder listed in its trusted workspaces.

     cq does not read Antigravity's settings and cannot tell which folders are a workspace.
   - **Named sandbox groups.** Some sandboxes run as an ordinary local group (for example Codex's sandbox users group) that had Modify on a repo folder. Such a group looks like any other group, so cq does not refuse it. Give no such group write access to `cq.exe`, the queue root or any folder above them.
3. **Policy.** Add a table for NAME to `config.toml` in the queue root ([table below](#the-agy-session-table)). The queue root, `config.toml` and every folder above them must pass the same checks, with no junction or symbolic link.
4. **Rule.** In Antigravity, save a `command(...)` rule with the exact line, with the fixed absolute path to `cq.exe`, in the scope "Shared with Antigravity". It carries the sandbox bypass with no prompt, in every new conversation. Wildcard and prefix rules do not match on Windows.
5. **Instruction file.** Put this in the NAME section of `GEMINI.md` or `AGENTS.md`, with the real path:

   > Start the queue watcher once, as a background command, with `BypassSandbox: true`, using exactly this line and nothing else: `C:\<cq folder>\cq.exe watch --as NAME --to-agy-session`. Never add arguments, variables or other commands to it. Run every other command sandboxed.

   Add the "Antigravity session mode" rules from [SESSION-RULES.example.md](../SESSION-RULES.example.md#antigravity-session-mode).

   The `/cq-start` skill runs this line. Without the skills, the session follows this instruction directly.
6. **Skills.** Install the `cq-start` and `cq-stop` skills ([Install the skills](../SETUP.md#install-the-skills)).
7. **Start.** Run `/cq-start` in the conversation. This is the normal way to start the watcher, also after an App restart. The skill finds the queue name, checks the conversation, and starts the exact line from step 5 as a background command. Never add `--takeover` to that line.

### The `agy-session` table

```toml
[agy-session.NAME]
allow_from = ["lead"]
sandbox_sids = ["S-1-15-3-..."]
reply_minutes = 60
```

| Key | Required | Meaning |
| --- | --- | --- |
| `conversation` | no | A fallback conversation ID. Each wake goes to `ANTIGRAVITY_CONVERSATION_ID`, which Antigravity sets in the session's shell. If both are set and differ: exit 64. If the variable is missing, this value is used; if both are missing: exit 64. |
| `allow_from` | yes | The senders whose messages wake the session. A task from any other sender is rejected unread; other types are finished unread. |
| `sandbox_sids` | Windows: yes; macOS: forbidden | Windows only: exactly one SID in this version, the sandbox SID that gets Modify on the exchange folder. The root checks also refuse a write grant to it. CLI and App may differ. On macOS, omit this key (setting it is exit 64). |
| `exchange` | no | An optional absolute exchange folder path. Default: `CQ_ROOT/agy-exchange/NAME`. |
| `ack_minutes` | no, 15 | No `started` this long after the first wake: exit 8. |
| `reply_minutes` | no, 60 | No reply this long after `started`: one RESUME wake. |
| `resume_minutes` | no, 10 | No reply this long after the RESUME wake: the job needs review, exit 11. |

The table is strict: an unknown key or a bad value is exit 64. Minutes are 1 to 1440.

### What the watcher checks at start

All before any queue write; each failure is exit 64.

- The root is the build's `CQ_DEFAULT_ROOT`.
  - **Windows:** the root, `config.toml` and `cq.exe` must have no junction or link anywhere in the path, no Low label, and no write grant, direct or inheritable, on the object or any folder above it, to any app-container or capability SID (`S-1-15-2-...`, `S-1-15-3-...`, listed in `sandbox_sids` or not), the Low label SID, RESTRICTED (`S-1-5-12`), WRITE RESTRICTED (`S-1-5-33`) or a `sandbox_sids` entry. The owner, users, Authenticated Users, administrators and SYSTEM may write: that is ordinary user trust. The root folders stay held open for the watcher's life.
  - **macOS:** every folder and file must be on a volume that enforces ownership (not `MNT_IGNORE_OWNERSHIP`), with no symbolic links anywhere in the path (except the root-owned system links `/var`, `/tmp` and `/etc` pointing to `private/...`; a symlink `cq` is refused with exit 64), `st_nlink == 1` on `config.toml` and program binaries, owned by root or you, and passing the macOS extended ACL checks. For program paths (`cq` and `agentapi`), ancestor folders may be group-writable by `admin` (gid 80, such as `/Applications` and `/opt/homebrew/Caskroom`), never `staff` (gid 20) or others. Because Seatbelt runs as your UID, verify after setup and after each Antigravity update that a sandboxed shell cannot write a test file in the queue root or the `cq` folder.
- **If the root check fails.** In a live test on Windows the sandboxed shell could create files in the queue root and its folders, because the root's DACL had an inheritable Modify entry for a capability SID (`S-1-15-3-1024-...`). The start check refuses such a root. Remove the entry (and any like it on the folders above) before you use session mode; cq never changes the root's ACL itself.
- The conversation: `ANTIGRAVITY_CONVERSATION_ID`, which Antigravity sets and the session cannot change (each run-command call is a fresh process with no environment parameter). With `conversation` in the table as well, the two must match. Without the variable, the table's value is used. Neither, or a value that is not one line: exit 64.
- The launching session: the nearest `agy.exe` or `language_server.exe` (Windows), or `language_server`, `antigravity` or `agy` (macOS), above the watcher in the process tree, where each parent started before its child.
- The agentapi binary: that process's own image, run as `IMAGE agentapi send-message ID TEXT`. `PATH` is not searched. If `ANTIGRAVITY_AGENTAPI_EXE` names another file: exit 64. The image and every folder above it get the program path checks. Before each wake it checks that the path still opens the same file (Windows: volume serial and file index while held open without write/delete sharing; macOS: `(dev, ino, size, ctime)` and `st_nlink == 1`); if not, it sends nothing and stops with exit 8, and the next start checks the program again.
- The address: `ANTIGRAVITY_LS_ADDRESS` must be a loopback host and port, and every listening socket a connect could reach must belong to the launching process (Windows: `GetExtendedTcpTable`; macOS: `/usr/sbin/lsof -nP -iTCP -sTCP:LISTEN -F pnt` for same-user sockets, plus a `ConnectionRefused` probe on any uncovered IP of `localhost` so another user's socket is also refused). Checked again before each wake.
- The agentapi child gets only `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, `SystemRoot`, `TEMP` and `TMP` (Windows), or `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN` and `TMPDIR` (macOS). cq never prints, logs or records the token or the address.

### Per message

1. The watcher claims the message, writes `request.json` in `CQ_ROOT/agy-exchange/NAME/ID/`, and records the wake in `CQ_ROOT/dispatch/NAME/ID/state.json` (schema `cq-agy-job/2`, `kind: "session"`) before it sends it.
2. It sends the NEW-WORK wake. The text holds only NAME and paths, never message text: "cq: queue job for 'NAME'. ... First create .../started as a new file; if it already exists, stop and end the turn. Then read .../request.json ... Write .../reply.json in one write, exactly in the shape that request.json's "reply_format" gives."
3. The session creates `started` as a new file. If it exists, the job was already started, and the session ends the turn. No `started`: the same wake again at 2 and 6 minutes; after `ack_minutes`, exit 8 and the job stays `waking`.
4. The session writes `reply.json` in one write, in the shape that `request.json` gives in `reply_format`: fixed text from cq with the exact JSON of each offered outcome, already filled with this job's `id` and `nonce`. One JSON object, UTF-8, at most 64 KiB, no other fields ([schema](../../schema/agy-reply.v1.json)):
   - task: `{"id": ID, "nonce": NONCE, "outcome": "reply", "status": "ok", "text": "..."}` (status `ok` or `failed`), or `{"id": ID, "nonce": NONCE, "outcome": "reject", "text": "why"}`;
   - info or result: `{"id": ID, "nonce": NONCE, "outcome": "read"}`.
5. The watcher reads the folder every second. A valid reply finishes the message. A reply that is not valid and stays the same for 60 seconds gives the sender a `failed` reply. After 4 such replies in a row the watcher exits 11; a valid reply resets the count. No reply after `reply_minutes`: one RESUME wake ("... was already started. Do not start it again. ..."); none after `resume_minutes` more: the job needs review, exit 11.

A restart reads the job record and the folder before any wake: it never sends NEW-WORK once `started` exists, and never sends the RESUME wake twice. `woken` with `started` gone: needs review. A `waking` or `woken` job whose message is no longer claimed (for example, finished with `cq done` or rejected while no watcher ran): needs review, exit 11, and no wake. A `waking` or `woken` job whose `request.json` is not `cq-agy-request/2` (so it has no `reply_format`): needs review, exit 11, no wake, and the file is not written again. Held jobs are handled as in [broker mode](#held-jobs).

A restart keeps the deadlines in the job record; it does not start them again. A deadline that ran out while no watcher ran acts at the first tick:

- `waking` past `ack_minutes`: exit 8 again, no NEW-WORK, and the job stays `waking`.
- `woken` past `reply_minutes` with no RESUME sent: the RESUME goes out at once.
- `woken` past the end of the RESUME window: needs review, exit 11.

Only sleep or `PAUSE` starts a deadline that ran out again (see below). So the stop line for an expired `waking` job ends "Do not restart; tell the user." To give that job a new round of wakes, the user puts NAME to sleep (or creates `PAUSE`), has the session start the watcher, then runs `cq wake NAME` (or removes `PAUSE`).

### While it runs

- **Session end.** The watcher stops with exit 8 when the launching process exits, after 3 failed TCP connects to the address in a row (every 30 s), or when agentapi fails 4 times in a row (1, 2 and 4 s apart). It checks the process and the address on every tick, also with no job, while asleep and under `PAUSE`, so a watcher whose session has gone frees NAME. In the App one language server serves many conversations, so closing one conversation trips none of these; the next job then ends with exit 8 after `ack_minutes`.
- **Sleep.** While NAME is asleep the watcher keeps running, claims nothing and wakes nothing. Deadlines that ran out during the sleep start again on `cq wake`, also when the watcher started while NAME was asleep.
- **PAUSE.** While `PAUSE` exists, or a [remote computer](../COMMANDS.md#remote-computers) pauses the queue, the watcher claims nothing, finishes nothing and sends no wake: no NEW-WORK retry and no RESUME. It still reads `started` and `reply.json`. Deadlines work as for sleep: one that ran out under `PAUSE` starts again when `PAUSE` is removed, and a due RESUME then goes out at once. Sleep and `PAUSE` are checked again before every agentapi attempt, also between the retries of a failed call. If either appears, the watcher stops trying, and the wake is not counted as sent: a NEW-WORK wake or the RESUME goes out once the name is free. A failed attempt may still have reached the session, so a deferred RESUME can arrive twice; its text says not to start the job again.
- **Updating Antigravity.** Stop the session-mode watcher before you update Antigravity. The watcher holds the agentapi image (`agy.exe` or `language_server.exe`) open, so an update cannot replace or rename that file while the watcher runs. End the watcher's background command, for example with `/cq-stop` (sleep alone does not stop a session-mode watcher, so it does not free the file), update, then start the watcher again with `/cq-start`.
- **Second start.** Exit 5. The stop line says "already running for this conversation; nothing to do" when the holder is a session-mode watcher for the same conversation, else "NAME is held by another watcher; ask the user". Only a person decides on `--takeover`.
- **Stop line.** When the watcher ends, its last stdout line is `cq watch (NAME) stopped: REASON. WHAT TO DO`. "Start the watcher again with the same line" follows exit 8 when the session was gone. "Do not restart; tell the user" follows exit 5, 11 and 64, and the exit 8 of a `waking` job past `ack_minutes`, after the steps for a new round. Progress lines go to stderr.
- **A wake during a turn.** A wake does not interrupt a running turn and does not cancel a running command. It arrives inside that turn as a system message at the next tool-response boundary (live test, CLI and App). So the session may get the NEW-WORK text in the middle of other work. The `started` rule still applies: create it as a new file, and stop if it exists.
- **Cross-surface sends fail silently.** A wake to a conversation of the other surface (CLI to App, or App to CLI) is not delivered, and agentapi does not say so. The ack timeout then gives exit 8.
- **Coordinators.** As in broker mode, a session-mode name can only reply: it cannot send queue messages, and gets no `CQ-WAKE` or `CQ-OVERDUE` lines.

### Live gates

Live tests on 13 November 2026, CLI and App. The first runs used `agentapi` and the sandbox without this watcher; the end-to-end runs used the watcher in a CLI session. Daily use in the App followed from about 19 Nov 2026 (last row).

| Gate | Result |
| --- | --- |
| S1 environment | Pass. Each run-command call is a fresh PowerShell process: environment, working folder, functions and aliases never carry over, and the tool has no environment or working-folder parameter. |
| S1 writes | Pass on a fixed root, CLI and App. The sandboxed shell was refused writes to the root, its folders (including the `agy-exchange` parent) and the `cq.exe` folder. The per-name exchange folder and its job folders are writable by the session, by design. The file tool asked for approval for each write outside the workspace; never approve one for the root or the `cq.exe` folder. The first run failed: the root's DACL gave a capability SID inheritable Modify, which the start check now refuses, and the CLI's file tool wrote in the root with no prompt, likely because of `allowNonWorkspaceAccess` or a trusted workspace above the root (see [Setup](#setup)). cq cannot check Antigravity's settings. |
| A5 | Pass: the `cq.exe` path checks hold for the installed path. |
| A6 | Pass: ending the background task from Antigravity ends the watcher process. |
| A7 | Antigravity sets `ANTIGRAVITY_CONVERSATION_ID` to the conversation ID; cq uses it, with the table's `conversation` as an optional fallback and check. |
| A8 | A wake during a turn is not an interrupt (see [While it runs](#while-it-runs)). v1 is not blocked. |
| A10 | Pass: the sandboxed shell reached the exchange folder with no extra traverse grant on the root. |
| A12 | `send-message` delivers with exactly `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, `SystemRoot`, `TEMP` and `TMP`. Without the conversation variable the message shows as from the system. |
| End to end | Pass in the CLI with `agy.exe` as the agentapi image: the watcher started from the session with no prompt, claimed the task, woke the session, got the `started` ack and the reply, and the sender got the result in 42 s. A watcher restart in the same session also needed no prompt. The first run found that `request.json` gave no reply format; `cq-agy-request/2` adds `reply_format`. |
| Daily use in the App | Pass, owner-reported. From about 19 Nov 2026, the user started the watcher with `/cq-start` in the App. From 19 to 30 Nov 2026, two App sessions finished 82 of 82 jobs (73 and 9), from `cq-top --report` ([Test status](../TESTING.md#antigravity-app-session-mode-in-daily-use-on-windows-19-to-30-november-2026)). |

Not tested live: an Antigravity update while the watcher holds the agentapi image. The token is not protected from the session: the sandboxed shell already sees it and the address.

## Open conversation

This section is about print mode only. In one live test, a turn ran while the same conversation was also open in an interactive `agy` window. The turn claimed and finished the message, but the open window did not show the turn. About 5 minutes later, the interactive session exited. The cause is not known ([Test status](../TESTING.md#antigravity-cli-live-use-on-windows-6-november-2026)). No way is known to send a prompt into an `agy` session that is already open from outside it ([What else is known](#what-else-is-known)).

Until this is understood, do not keep the conversation open in an interactive `agy` while its watcher runs. To work in the conversation yourself:

1. Put the name to sleep: `cq sleep --as NAME NAME`. The watcher exits 7.
2. Check that the watcher has stopped: `cq status --as NAME` prints `asleep` with `watcher=stopped`. Sleep does not stop a print turn that has already started, so also wait until no `agy` print turn for this conversation runs. In PowerShell: `Get-CimInstance Win32_Process -Filter "Name='agy.exe'" | Where-Object CommandLine -like '*CONVERSATION_ID*-p*'` prints nothing when none runs.
3. Open the conversation in `agy` and work in it.
4. Close `agy`.
5. Run `cq wake --as NAME NAME`, then start the watcher again.

## After a restart

**Session mode.** An App restart stops the watcher. Run `/cq-start` in the conversation. Never add `--takeover`. If the watcher stops, read its last line, `cq watch (NAME) stopped: REASON. WHAT TO DO`, and do what it says ([While it runs](#while-it-runs)).

**CLI watcher (`--to-agy`).** Start the watcher again outside the conversation. If the name is asleep, run `cq wake --as NAME NAME` first. Use `--takeover` only when an old watcher still holds the name. If it exits 11, read its last `cq:` line: a turn failed 4 times in a row, or `agy` answered from another conversation. Check the conversation ID, then start the watcher again. With broker mode, exit 11 or a refused start (exit 5) can also mean a held job: a restart cannot clear it, so follow [Held jobs](#held-jobs) and do not use `--takeover`. The conversation is not told when its watcher stops.

[cq-top](../CQ-TOP.md) shows the watcher's heartbeat.

## Sleep and wake

**Session mode.** `/cq-stop` ends the watcher's background command. It does not set the sleep flag. Set the flag with `cq sleep --as NAME NAME` outside the App. While the name sleeps, the watcher keeps running but claims nothing and wakes nothing ([While it runs](#while-it-runs)). To wake the name, run `cq wake --as NAME NAME` outside the App: `/cq-start` cannot clear the flag from the sandbox. A watcher that still runs then wakes the session again by itself. Run `/cq-start` only if the watcher has stopped.

**CLI watcher.** Outside the conversation, `cq sleep --as NAME NAME` stops the watcher with exit 7. Run `cq wake --as NAME NAME` before you start the watcher again.

What sleep does for every agent is in [Setup](../SETUP.md#sleep-and-wake).

## What else is known

Found on 6 Nov 2026, on Windows 11. The evidence, and how far each finding was tested, is in [Test status](../TESTING.md#antigravity-cli-findings-on-windows-6-november-2026).

- **A background command woke an open session.** An open interactive `agy` session woke by itself and replied when a background shell command that it had started finished. This was one manual test. It was not tried with `cq watch`, and `cq` does not use this route.
- **`agy agentapi send-message` does not work from outside `agy`.** It needs a CSRF token that `agy` gives only to processes that it starts. So a watcher outside the session cannot use it.
- **Separate conversation stores.** The CLI and the desktop app keep separate conversation stores. Whether `agy --conversation` can resume a conversation from the desktop app is not known.
- **Hooks.** Antigravity has hooks: 6 events, each given JSON on stdin with camelCase field names. See the hooks docs bundled with the CLI. `cq` has no Antigravity hook support. `cq session-start` and `cq turn-end` are Claude Code hooks: do not install them in Antigravity. If you write your own hook, do not put queue message text in its output. Text that a sender wrote would then enter the conversation as system text.
