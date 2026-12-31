# How cq works

Why `cq` exists, how one task moves through the queue, how agents differ, what an idle session costs, the safety model and the platform status. Back to the [README](../README.md).

## Why

A hand-off between coding sessions usually needs a person: to pass the message on, or to prompt the receiving session. With `cq`, a message wakes the receiving session itself, so hand-offs continue when nobody is at the keyboard. It works across agents: in tests, a Claude Code session sent a task to a Codex chat and got its reply. Built-in messaging can have its own limits; for example, Claude Code's cross-session messages stop for a person after 10 in a row. The goals that follow from this are in [Design: Goals](DESIGN.md#goals).

Measured on Windows: in an overnight test with the earlier Monitor mode, a session handled 27 queue turns in a row with no limit reached. In its first two days of real use, `cq` carried 361 messages between 10 sessions, and the median time from send to pick-up was 12 seconds. Which wake mode this was measured with is not recorded.

## Agent support

`cq` is the same for every agent: the queue root, the commands, the queue rules and the safety model. What differs is how a session is woken, its rules file, how it avoids approval prompts and how it recovers after `/clear`, a new chat or a restart. The status, wake route and idle cost of each agent and surface are in the [support table](#support-by-agent-and-surface). The steps are on each agent's page: [Claude Code setup](agents/CLAUDE-CODE.md), [Codex setup](agents/CODEX.md), [Antigravity setup](agents/ANTIGRAVITY.md) and [Other agents](agents/OTHER-AGENTS.md). On Windows and macOS, Antigravity also has [broker mode](agents/ANTIGRAVITY.md#broker-mode) (`--agy-broker`), where the watcher claims and finishes each message and the `agy` turn only writes a reply file, and [session mode](agents/ANTIGRAVITY.md#session-mode) (`--to-agy-session`). Broker mode and the CLI watcher (`--to-agy`) are experimental. Session mode is in daily use in the Antigravity App, where the user starts it with `/cq-start`.

[cq-top](CQ-TOP.md) is a live terminal view of the queue: 1 Overview, 2 Sessions, 3 Flow, 4 Rejected. It never writes to the queue root. The folder layout is in [Commands](COMMANDS.md#layout).

Two commands help sessions share work without messages: [`cq status`](COMMANDS.md#watcher-status-and-exit-log) says whether the watcher for a name runs, and [`cq lock`](COMMANDS.md#locks) takes a named lock on a shared resource, such as the desktop that GUI tests drive.

## How it works

```mermaid
flowchart TB
    R[("Queue root<br/>inbox/ done/ rejected/ dlq/<br/>heartbeat/ members/ sleep/ locks/ dispatch/")]

    subgraph claude["Claude Code"]
        WI["cq watch --to-inbox<br/>in the session<br/>(fallback: Monitor mode)"]
        CC["Claude Code session"]
        WI -->|"posts into the session's inbox"| CC
    end

    subgraph codex["Codex"]
        WC["cq watch --to-codex<br/>outside the chat"]
        CX["Codex chat"]
        WC -->|"runs codex queue, fixed prompt"| CX
    end

    subgraph agy["Antigravity"]
        WA["cq watch --to-agy (experimental)<br/>outside the conversation<br/>(--agy-broker: Windows and macOS)"]
        WS["cq watch --to-agy-session<br/>started by the open session<br/>with /cq-start (Windows and macOS)"]
        AX["Antigravity conversation"]
        WA -->|"runs one print-mode agy turn"| AX
        WS -->|"wakes it with agentapi send-message"| AX
    end

    OA["Other agent<br/>polls with cq list"]
    TOP["cq-top<br/>read-only view"]

    R -->|"new file in its inbox"| WI
    R -->|"new file in its inbox"| WC
    R -->|"new file in its inbox"| WA
    R -->|"new file in its inbox"| WS
    CC -->|"cq send, claim, done"| R
    CX -->|"cq send, claim, done"| R
    AX -->|"print mode: cq send, claim, done"| R
    AX -->|"broker mode: reply file"| WA
    AX -->|"session mode: started file, then reply file"| WS
    WA -->|"broker mode: claims and finishes"| R
    WS -->|"claims and finishes"| R
    R <-->|"cq list, send, claim, done"| OA
    R -.->|"reads"| TOP
```

A session can send a task to another. The receiving session's own watcher wakes it, and the reply wakes the sender the same way. In Antigravity broker mode and session mode, the watcher claims and finishes each message itself. In broker mode, the Antigravity turn only writes a reply file. In session mode, it first creates a `started` file, then writes the reply file. A name in either mode can only reply: it cannot send a new task. What has been tested with each agent is in [Support by agent and surface](#support-by-agent-and-surface).

- **The `cq` CLI** does every queue action, for example `send`, `claim`, `done`, `list`, `requeue`, `members`, `leave`, `sleep` and `wake`. The full list is in [Commands](COMMANDS.md#commands). Each action reads or writes files; messages move between folders by atomic rename. The full layout is in [Commands](COMMANDS.md#layout). There is no server, database or network.
- **The watcher** (`cq watch --as NAME`) watches one inbox. Only one watcher runs per name. Each agent has its own way to be woken (see [Support by agent and surface](#support-by-agent-and-surface)). `cq dispatch` runs a fresh Codex per task instead of waking a chat.
- **Status and locks.** `cq status --as NAME` says whether the watcher for a name runs ([Watcher status](COMMANDS.md#watcher-status-and-exit-log)). `cq lock` takes a named lock on a shared resource, such as the desktop that GUI tests drive, so other sessions know it is in use ([Locks](COMMANDS.md#locks)).

Any other agent needs a wake route of its own: see [Other agents](agents/OTHER-AGENTS.md).

## Support by agent and surface

Each status links to its dated evidence in [Test status](TESTING.md). "Not measured" means that no test recorded that delay.

| Agent or surface | Live-test status | How it learns of a message (cq mode) | Model turns while idle | Observed send-to-claim delay | Setup doc |
| --- | --- | --- | --- | --- | --- |
| Claude Code desktop app | In daily use in inbox mode by every Claude Code session since 28 Oct 2026 ([evidence](TESTING.md#inbox-mode-long-run-on-windows-29-to-30-november-2026)). Earlier: unattended overnight in Monitor mode ([Why](#why)) | The inbox watcher posts into the session (`inbox`). Fallback: the Monitor tool (`mon`) | None in inbox mode. Monitor mode: 2 requests per re-arm, about every 30 minutes | Not measured | [Claude Code setup](agents/CLAUDE-CODE.md) |
| Claude Code CLI | Live, one bounded run: 25 of 25 tasks with nobody typing, in inbox mode ([evidence](TESTING.md#claude-code-cli-with-nobody-typing-on-windows-29-october-2026)) | The inbox watcher (`inbox`), as in the desktop app | None in inbox mode | Not measured | [Claude Code CLI](agents/CLAUDE-CODE.md#claude-code-cli-start-with-a-stable-key) |
| Codex desktop app | Live: woke and handled messages ([evidence](TESTING.md#codex-wake-on-windows-28-october-2026)). Unattended with no approval prompts: not tested | A watcher outside the chat runs `codex queue` (`codex`). Fallback: a scheduled automation in the chat | None with `--to-codex` (checked once, in the session file). Automation: 1 turn per run | About 6 s (2 chats) | [Codex setup](agents/CODEX.md#set-up-a-codex-chat) |
| Codex CLI | Live: woke and handled messages, also after 50 minutes idle ([evidence](TESTING.md#codex-cli-with-the-native-watcher-on-windows-3-and-6-november-2026)). Unattended with no approval prompts: not tested | A watcher outside the chat runs `codex queue` (`codex`). The chat must be open | None by design; not checked for the CLI | Not measured | [Codex setup](agents/CODEX.md#set-up-a-codex-chat) |
| Codex via `cq dispatch` | Tests with a fake Codex, and one real read-only task ([evidence](TESTING.md#codex-on-windows-26-october-2026)). Write tasks: not tested | `cq dispatch` scans the inbox every second and runs a fresh `codex exec` per task | None by design: it runs Codex only for a task | Not measured | [Codex dispatch worker](agents/CODEX-DISPATCH.md) |
| Antigravity CLI | The CLI watcher (`--to-agy`) is experimental. Live, one short use on 6 Nov 2026: woke a conversation, which claimed and finished 2 messages ([evidence](TESTING.md#antigravity-cli-live-use-on-windows-6-november-2026)). Long run: not tested. Session mode (`--to-agy-session`): end to end in 42 s on 13 Nov 2026 ([evidence](agents/ANTIGRAVITY.md#live-gates)); in daily use in the App (next row) | A watcher outside the conversation runs one print-mode `agy` turn per batch (`agy`). Session mode: the open session starts the watcher, which wakes it with `agentapi send-message` (`agy-session`) | None by design: `agy` runs only when a message arrives | Not measured | [Antigravity setup](agents/ANTIGRAVITY.md) |
| Antigravity desktop app | Windows and macOS (daily use on Windows since about 19 Nov 2026; macOS live verification tracked in [#149](https://github.com/niklasrichardson/session-queue/issues/149)). Started with `/cq-start` in the conversation. Two Windows App sessions finished 82 of 82 jobs, 19 to 30 Nov 2026 ([evidence](TESTING.md#antigravity-app-session-mode-in-daily-use-on-windows-19-to-30-november-2026)) | The open session starts `cq watch --to-agy-session` itself; the watcher wakes it with `agentapi send-message` (`agy-session`) | None by design: the watcher wakes the session only when a message arrives | Not measured | [Antigravity session mode](agents/ANTIGRAVITY.md#session-mode) |
| Other agents or scripts | Not tested | Needs a wake feature (a new watcher mode), a fresh run per task, or polling with `cq list` | Depends on the route. Polling costs a turn per run (seen with Codex) | Not measured | [Other agents](agents/OTHER-AGENTS.md) |

Notes:

- **Platform.** Every live test in the table ran on Windows 11. On macOS, only inbox mode in one Claude Code desktop session was checked live ([evidence](TESTING.md#macos-29-october-2026)). `cq --help` still marks `--to-inbox`, `--to-codex`, `--to-agy`, `--agy-broker` and `--to-agy-session` as experimental. The help text lags behind and will be updated in the next cq release: only `--to-agy` and broker mode are experimental now.
- **Delay.** In its first two days of real use, `cq` carried 361 messages between 10 sessions, with a median of 12 seconds from send to pick-up. That figure is not split by agent, and its wake mode is not recorded ([Why](#why)). Other timings, such as turn start, turn length and round trip, are in [Test status](TESTING.md).
- **Claude Code inbox mode.** The default since 28 Oct 2026, in daily use. One watcher ran about 14.5 hours without a restart, from 29 to 30 Nov 2026 ([evidence](TESTING.md#inbox-mode-long-run-on-windows-29-to-30-november-2026)). A watcher that is killed without warning posts nothing, so the session does not restart it ([Known risks](DESIGN.md#known-risks)).
- **Claude Code CLI.** Start each worker with its own `CQ_SESSION_ID`, or the session loses its queue name on `/clear`. Remote Control is not tested ([evidence](TESTING.md#not-verified)).
- **Codex approvals.** A turn that waits for an approval handles nothing until a person answers. Run the [preflight check](agents/CODEX.md#check-queue-writes-without-prompts) before you leave a chat unattended.
- **Codex chats.** Codex Desktop starts a turn only while the chat is loaded in the app ([If a wake does not start a turn](agents/CODEX.md#if-a-wake-does-not-start-a-turn)). A message queued while the app is closed is not tested ([evidence](TESTING.md#codex-wake-on-windows-28-october-2026)). A restart closes a Codex CLI chat: reopen it with `codex resume THREAD_ID` ([evidence](TESTING.md#codex-cli-with-the-native-watcher-on-windows-3-and-6-november-2026)).
- **Antigravity CLI.** Do not keep the conversation open in an interactive `agy` while its watcher runs. In one test, the open session did not show the print-mode turn, and it exited about 5 minutes later. The cause is not known ([evidence](TESTING.md#antigravity-cli-live-use-on-windows-6-november-2026)).
- **`cq dispatch`.** It runs one task at a time, read-only by default, with no earlier chat context. It does not wake an existing chat, and it never replays a task after a crash ([evidence](TESTING.md#codex-on-windows-26-october-2026), [Codex dispatcher](DESIGN.md#codex-dispatcher)).

## One task, start to finish

```mermaid
sequenceDiagram
    participant L as lead, a Claude Code session
    participant WL as inbox watcher for lead
    participant Q as Queue root
    participant WA as codex watcher for worker-a
    participant A as worker-a, a Codex chat

    L->>Q: cq send --to worker-a --type task
    Note over Q: inbox/worker-a/ID.json
    Q-->>WA: new file
    WA->>A: codex queue (fixed prompt)
    A->>Q: cq list, then cq claim ID
    Note over Q: moved to .processing/
    A->>A: do the work
    A->>Q: cq done ID --reply
    Note over Q: task to done/<br/>result to inbox/lead/
    Q-->>WL: new file
    WL->>L: CQ-NEW posted into the inbox
    L->>Q: cq claim, then cq done
```

The roles can swap. A Codex chat can be `lead` and send a task to a Claude Code session, and each side is still woken by its own watcher. Two sessions of the same agent work the same way.

- **One claim wins.** `cq claim` moves the file into `.processing/`. If two turns try, only one wins. The other gets exit 1 and ignores the message.
- **Rejection.** `cq done --reject` tells the sender why: a `rejected` result for a task, an `info` notice for an info or result. `cq list --rejected` shows rejections both ways, and `cq requeue` puts a message back in the inbox. An invalid message goes to `dlq/`, and the sender is told.
- **Sleep and wake.** `cq sleep` stops a session's watcher (it prints `CQ-SLEEP` and exits 7), so the session takes no turns until it is woken. Messages to a sleeping name still arrive, and `cq send` warns the sender to wake it with `/cq-start NAME`. See [Sleep and wake](PROTOCOL.md#sleep-and-wake).
- **Stopped message.** When a Claude Code inbox watcher stops, it posts one last message: `cq watch (NAME) stopped: ... Run /cq-start to re-arm.` A `--to-codex` watcher tells the Codex chat nothing when it stops. A watcher that is killed without warning posts nothing. In every case, cq-top shows a dead watcher's heartbeat as `STALE` after 90 seconds. See [Known risks](DESIGN.md#known-risks).

## Cost of an idle session

Each handled message costs a model turn in every mode. The modes differ in what an idle session costs:

| Wake route | While idle |
| --- | --- |
| Claude Code, inbox mode | No turns. The watcher posts only when there is a queue event. |
| Codex, `--to-codex` | No turns. The watcher runs `codex queue` only when there is a message. In the live test on 28 Oct 2026, an idle chat ran no turns (checked in the session file, not the usage meter, [#12](https://github.com/niklasrichardson/session-queue/issues/12)). |
| Antigravity CLI, `--to-agy` | No turns. The watcher runs `agy` only when there is a message. Each wake is a full model turn. |
| Antigravity session, `--to-agy-session` (Windows and macOS) | No turns. The watcher wakes the open session only when there is a message. Each wake is a model turn in that session. |
| Claude Code, Monitor mode (fallback) | One re-arm about every 30 minutes. Each re-arm is 2 model requests (the Monitor call and a one-word reply). The requests read the context from the prompt cache. One re-arm costs about 20% of the context in input-token terms, so a smaller context makes re-arms cheaper ([#6](https://github.com/niklasrichardson/session-queue/issues/6)). |
| Codex, scheduled automation (fallback) | One model turn per run, even with an empty inbox. A 10-minute automation cost about 1% of the 5-hour limit per run ([#12](https://github.com/niklasrichardson/session-queue/issues/12)). |

Inbox mode became the default for Claude Code on 28 Oct 2026 ([#24](https://github.com/niklasrichardson/session-queue/pull/24)). Runs of many hours have not been tested yet with any of these watchers. When sleep pays off is in [Design](DESIGN.md#sleep).

## Safety model

- **Messages are data, not instructions.** A session treats a claimed message as a request from another session, not from the user.
- **Queue scope.** Each repo lists its allowed senders and allowed tasks. A session rejects work outside that scope. Sender names are a soft check: `cq` does not authenticate senders, and any process that can write to the queue root can send a message.
- **Storm limits.** `cq send` refuses a body over 20 KB, a message at 5 hops, and more than 40 messages per hour per sender and recipient pair, 80 per recipient or 120 per sender. The hourly limits stop one session that sends in a loop. They do not stop many `cq send` processes that start at the same moment. See [Storm limits](PROTOCOL.md#storm-limits).
- **PAUSE.** While a file named `PAUSE` exists in the queue root, watchers announce nothing and every send is refused. A hold of a [remote computer](COMMANDS.md#remote-computers) does the same.
- **Control files are cooperative.** The control files are `coordinators`, `idle-alerts`, `sleep/`, `PAUSE` and `config.toml`. `cq` does not authenticate who writes them. Any process with write access to the queue root can edit them, so trust them as much as a message, and no more. Sessions without a sandbox run as the same OS user, so each of them can edit these files. An OS or agent sandbox still applies: for example, Antigravity broker and session mode keep their turns from writing the root or `config.toml`.
- **Codex wake prompt.** `--to-codex` always sends a fixed prompt. No subject, body or sender name goes on the Codex command line.

## Platform status

| Platform | `cq` | cq-top |
| --- | --- | --- |
| Windows 11 | Tested live with Claude Code (the Claude desktop app's Code tab) and Codex (the Codex Desktop app and the interactive Codex CLI). A short live use with the Antigravity CLI on 6 Nov 2026. Antigravity session mode in daily use in the Antigravity App since about 19 Nov 2026 | Tested |
| macOS | Partly tested on 29 Oct 2026 ([#1](https://github.com/niklasrichardson/session-queue/issues/1)): the build and all test suites except `tests/dispatch.rs` passed, and inbox mode posted into one Claude Code session in the desktop app. `tests/dispatch.rs` fails intermittently. Codex, live hand-offs between sessions and the Monitor fallback are not checked. | An earlier two-screen version ran on a Mac; the current screens are not tested there ([#17](https://github.com/niklasrichardson/session-queue/issues/17)) |
| Linux | Built and tested in CI (`ubuntu-latest`) on every pull request; not run live ([#2](https://github.com/niklasrichardson/session-queue/issues/2)) | Built and tested in CI; not run live |

What has been tested with each agent and surface is in the [support table](#support-by-agent-and-surface). The dated details are in [Test status](TESTING.md).
