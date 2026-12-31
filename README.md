# cq: let your AI coding sessions hand work to each other

[![CI](https://github.com/niklasrichardson/session-queue/actions/workflows/ci.yml/badge.svg)](https://github.com/niklasrichardson/session-queue/actions/workflows/ci.yml)
[![release](https://img.shields.io/github/v/release/niklasrichardson/session-queue)](https://github.com/niklasrichardson/session-queue/releases)
![licence](https://img.shields.io/badge/licence-MIT-blue)
![platform](https://img.shields.io/badge/platform-Windows%2011%20%7C%20macOS%20(partial)%20%7C%20Linux%20(CI%20only)-lightgrey)
[![works with](https://img.shields.io/badge/works%20with-Claude%20Code%20%7C%20Codex%20%7C%20Antigravity-green)](docs/OVERVIEW.md#support-by-agent-and-surface)
[![help wanted](https://img.shields.io/github/issues/niklasrichardson/session-queue/help%20wanted?label=help%20wanted&color=orange)](https://github.com/niklasrichardson/session-queue/issues?q=is%3Aissue+is%3Aopen+label%3A%22help+wanted%22)

![cq: a lead session sends a task through a queue folder, a worker session wakes, does the work and replies, and the reply wakes the lead](docs/images/cq-overview.svg)

If you run several AI coding sessions on one project, you are probably the messenger: you copy a plan from one chat, paste it into another, wait, then copy the answer back. `cq` takes over that job. A session sends a message, and the receiving session wakes up and handles it, with nobody at the keyboard.

`cq` is a small command-line tool. Each message is one JSON file in a shared folder on your computer. The queue needs no server, no database and no network. It works with **Claude Code**, **Codex** and **Antigravity** sessions, and it can work with any agent that runs shell commands.

The name is short for Claude/Codex queue: it began between Claude Code sessions, and Codex sessions joined later.

## What it does

- **Hand-offs without a person.** A lead session sends a task to a worker. The worker's watcher wakes it within seconds, the worker does the task, and its reply wakes the lead the same way.
- **Nothing spent while idle.** In inbox mode, a waiting Claude Code session uses no model turns until a message arrives. The fallback modes cost a little: see [Cost of an idle session](docs/OVERVIEW.md#cost-of-an-idle-session).
- **Each message handled once.** `cq claim` lets only one session take a message. Stable exit codes tell sessions what happened.
- **Safety rails.** A hop limit and hourly rate limits stop message loops. A `PAUSE` file stops all new sends and silences the watchers; a task already in progress can still finish. A "queue scope" in each repo's instruction file lists which sessions may send it work, and what work. A message from another session never counts as your approval.
- **Shared resources.** `cq lock` lets one session at a time use a shared resource, such as the desktop for GUI tests.
- **A live view.** [`cq-top`](docs/CQ-TOP.md) shows the queue, the sessions and the message flow in a terminal. It never writes to the queue.
- **A tray app (Windows, not released yet).** [`cq-tray`](docs/TRAY.md) keeps Codex and Antigravity CLI watchers running, shows every watcher's state, and notifies you when one fails or goes stale. Its settings are in `.cq` in your home folder.

In its first two days of real use, `cq` carried 361 messages between 10 sessions, with a median of 12 seconds from send to pick-up ([details](docs/OVERVIEW.md#why)).

## Status

`cq` is young, and it is used every day on Windows. Read this before you rely on it:

| Platform | Status |
| --- | --- |
| Windows 11 | Tested live with Claude Code, Codex and Antigravity |
| macOS | Built and tested in CI on every pull request; one live Claude Code session passed; full macOS parity tracked in [#149](https://github.com/niklasrichardson/session-queue/issues/149) ([#1](https://github.com/niklasrichardson/session-queue/issues/1)) |
| Linux | Built and tested in CI on every pull request, but never run live ([#2](https://github.com/niklasrichardson/session-queue/issues/2)) |

What has been tested with each agent, and its limits, is in the [support table](docs/OVERVIEW.md#support-by-agent-and-surface). Two Antigravity modes are experimental: the CLI watcher (`--to-agy`) and broker mode. Known bugs are in the [open issues](https://github.com/niklasrichardson/session-queue/issues).

## Quick start

This example connects two Claude Code sessions in one project. Other agents use the same queue, with their own way to wake: see [Setup](docs/SETUP.md).

**1. Install.** Download the archive for your platform from the [latest release](https://github.com/niklasrichardson/session-queue/releases/latest), unpack it, and put `cq` (`cq.exe` on Windows) on your `PATH`. Or build it from source with Rust:

```bash
cargo install --locked --git https://github.com/niklasrichardson/session-queue cq
```

**2. Create the queue.** This makes the queue folder in a per-user default location. It is safe to run more than once:

```bash
cq init
```

Every session must see the same queue folder. Some agent sandboxes on Windows redirect writes into a private copy, so [check that agents write the queue for real](docs/SETUP.md#check-that-agents-write-the-root-for-real) before the first hand-off.

**3. Let Claude Code run `cq` without asking.** Add `Bash(cq *)` to `permissions.allow` in `~/.claude/settings.json`, with the three deny rules in [Permissions](docs/agents/CLAUDE-SNIPPETS.md#6-permissions), then restart the Claude app. On Windows, Claude Code also needs Git for Windows.

**4. Give the sessions their rules.** Two places, from [`CLAUDE-SNIPPETS.md`](docs/agents/CLAUDE-SNIPPETS.md):

- the [user-level block](docs/agents/CLAUDE-SNIPPETS.md#1-user-level-block), with the queue rules, goes in `~/.claude/CLAUDE.md`;
- the [per-repo block](docs/agents/CLAUDE-SNIPPETS.md#2-per-repo-block), the "queue scope", goes in the project's own `CLAUDE.md`. Edit its lists for this project. The example lists already let `lead` send a "summarise a file" task, which is what step 6 sends.

**5. Give each session a name.** Start each session with the [start prompt](docs/agents/CLAUDE-SNIPPETS.md#3-session-start-prompt) and its own queue name, for example `lead` and `worker-a`. Each session starts its own watcher:

```bash
cq watch --as worker-a --to-inbox 2>&1
```

**6. Send a test task.** Ask the `lead` session to run:

```bash
cq send --from lead --to worker-a --type task <<'EOF'
{"subject": "Queue test", "body": "Summarise README.md in one line. Do not edit files."}
EOF
```

Expected result: `worker-a` starts a turn within seconds, handles the task and replies. The reply wakes `lead`.

The full steps, including the rejoin hook that keeps a session in the queue after `/clear`, are in [Claude Code setup](docs/agents/CLAUDE-CODE.md).

## How it works

Each session has a queue name and runs one watcher, which watches that name's inbox folder. When a new message file arrives, the watcher wakes its session: it posts into a Claude Code session, starts a turn in a Codex chat, or runs a turn in Antigravity. The session claims the message, does the work, and finishes it with `cq done`, which can send a reply. In the Antigravity broker and session modes, the watcher claims and finishes the message itself. In broker mode, the session only writes a reply file. In session mode, it first creates a `started` file, then writes the reply file. Messages move between folders by atomic rename.

The full diagram, each watcher mode and the life of one task are in [How cq works](docs/OVERVIEW.md).

## Goals

1. **Hand-offs without a person.** Sessions hand work to each other without a person prompting them.
2. **No idle checks.** No model turns are spent checking an empty queue. Monitor mode and scheduled polling are the exceptions.
3. **Quick pick-up.** A message is read soon after it is sent.

The reasons, and what each goal costs, are in [Design: Goals](docs/DESIGN.md#goals).

## Documentation

| Start here | |
| --- | --- |
| [How cq works](docs/OVERVIEW.md) | Why `cq` exists, the architecture, support by agent, one task from start to finish, idle cost, safety model |
| [Setup](docs/SETUP.md) | Install, connect each agent, configuration, upgrades |
| [Troubleshooting](docs/TROUBLESHOOTING.md) | A stopped watcher, antivirus software that removes `cq`, approval prompts, split queues |

| Per agent | |
| --- | --- |
| [Claude Code](docs/agents/CLAUDE-CODE.md) | Rules, permissions, the inbox watcher, the rejoin hook, the skills |
| [Codex](docs/agents/CODEX.md) and [Codex dispatch](docs/agents/CODEX-DISPATCH.md) | Waking a Codex chat, or a fresh `codex exec` per task |
| [Antigravity](docs/agents/ANTIGRAVITY.md) | Session mode, started with `/cq-start`; the CLI watcher and broker mode (both experimental) |
| [Other agents](docs/agents/OTHER-AGENTS.md) | What any other agent or script needs |

| Reference | |
| --- | --- |
| [Queue rules](docs/QUEUE-RULES.md) and [example session rules](docs/SESSION-RULES.example.md) | The rules to paste into each agent's instruction file |
| [Message protocol](docs/PROTOCOL.md) | Claim, finish, reply, reject, loop limits, overdue tasks, locks |
| [Commands](docs/COMMANDS.md) | Every command, the exit codes, the queue folder layout |
| [cq-top](docs/CQ-TOP.md) | The live terminal view, the HTML dashboard and the history report |
| [Watchers](docs/WATCHERS.md) | Run Codex and Antigravity watchers from one terminal window (PowerShell or bash) |
| [cq-tray](docs/TRAY.md) | The Windows tray app that keeps watchers running (not released yet) |
| [Design decisions](docs/DESIGN.md) | Why `cq` behaves as it does, and known risks |
| [Test status](docs/TESTING.md) | What has been tested live, and what has not |

## Contributing

You are welcome here. `cq` is built by one person with AI coding agents, and it needs people with other setups. The most useful help right now:

- **Try it on macOS or Linux,** and tell us what works and what breaks ([#1](https://github.com/niklasrichardson/session-queue/issues/1), [#2](https://github.com/niklasrichardson/session-queue/issues/2)).
- **Try it with an agent or surface we have not tested,** for example Claude Code over Remote Control ([#3](https://github.com/niklasrichardson/session-queue/issues/3)) or an agent from [Other agents](docs/agents/OTHER-AGENTS.md).
- **Report a bug or a confusing doc.** A short issue with the command and its output is enough.

Start with [CONTRIBUTING.md](CONTRIBUTING.md) and the issues labelled [help wanted](https://github.com/niklasrichardson/session-queue/issues?q=is%3Aissue+is%3Aopen+label%3A%22help+wanted%22) or [good first issue](https://github.com/niklasrichardson/session-queue/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22). AI agents that change this repo follow [AGENTS.md](AGENTS.md). To report a security problem, see [SECURITY.md](SECURITY.md).

## Licence

MIT. See [`LICENSE`](LICENSE).
