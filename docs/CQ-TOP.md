# cq-top

`cq-top` is a live terminal view of a queue. It shows which watchers are alive, which messages are waiting or being worked on, and what finished recently. Back to the [README](../README.md).

`cq-top` only reads the queue root. It never claims, sends, moves or deletes a message, and it never writes to the queue root. It does not show message bodies until you press `b`. The [Sessions screen](#sessions-screen) also reads Claude Code transcripts, the session databases of Codex and of the Antigravity CLI and desktop app, Codex rollout files, the process list and git, all read-only and with no network calls.

It is a separate program in `tools/cq-top`. It uses the `cq` library to find the queue root and its folders, so it follows the same `CQ_ROOT` and default root as `cq`.

## Install

You need stable Rust. From the repo root:

```bash
cargo install --locked --path tools/cq-top
```

This puts `cq-top` in `~/.cargo/bin`. If your shell does not find it, see [Install](SETUP.md#install) in Setup. `--locked` builds with the dependency versions in `Cargo.lock`.

To build without replacing a `cq-top` that is already installed, use a separate target folder: `CARGO_TARGET_DIR=../cq-build cargo build --release --manifest-path tools/cq-top/Cargo.toml`.

## Run

```bash
cq-top
```

The queue root is `CQ_ROOT`, or the per-user default listed in [Setup](SETUP.md#configuration). If the queue root is missing or not set up, `cq-top` prints the reason and exits with code 70. A bad `CQ_OVERDUE_UNCLAIMED_MINUTES` or `CQ_OVERDUE_CLAIMED_MINUTES` value exits with code 64 (see [Overdue tasks](#overdue-tasks)). A problem in `config.toml` in the queue root prints one warning, as for `cq`, and `cq-top` starts as usual.

| Key | What it does |
| --- | --- |
| `1`, `2`, `3`, `4` | Show the Overview, Sessions, Flow or Rejected screen. |
| `Tab`, `→` | Show the next screen in that order. |
| `Shift-Tab`, `←` | Show the previous screen. |
| `t` | Use the next theme: classic, amber, neon. |
| `b` | Show or hide message bodies. They are hidden at start. |
| `q`, `Esc`, `Ctrl-C` | Quit. |

The header line starts with the program and its version, for example `cq-top 0.7.0`. It comes first, so a narrow terminal cuts the end of the line, not the version. `cq-top --version` (or `-V`) prints the same text and exits with code 0. `cq-top --help` lists the options.

`cq-top` remembers the last screen and theme in a one-line file, such as `overview classic`. The file names the screen, not its number, so a file saved before the screens were reordered still opens the same screen. The file is `cq-top/state` in `%APPDATA%` on Windows, and in `$XDG_CONFIG_HOME` or `~/.config` on other systems. Without a saved choice, `cq-top` starts on Overview with the classic theme. If no config folder is known, nothing is saved.

## Export

`cq-top` can take one snapshot, write it as HTML and exit, without starting the live view:

```bash
cq-top --html dashboard.html        # a dashboard page
cq-top --html-screens shots         # shots/overview.html, sessions.html, flow.html and rejected.html
cq-top --report reports             # reports/cq-report-20261109-1742.html, an analysis of the history
```

- `--html PATH` writes one self-contained page: watchers, sessions, counts, messages per 5-minute slice over the last hour, who talks to whom, the worker table (load and median reply time), in flight messages, the 20 newest rejected and dead-lettered messages with their reasons, and recent messages. It has no scripts and loads nothing from the network. It follows the system light or dark setting. Times are in the same time zone as `cq`'s local times: `CQ_TZ`, else `tz` in the root's `config.toml`, else the build's default, else the system zone. They carry the label from `CQ_TZ_LABEL` or `tz_label`, else the zone's abbreviation (GMT, BST, CET). When PATH ends in `.html` or `.htm` (any case), it is the file. Any other PATH is a folder, and the page is `dashboard.html` in it: an existing folder, a PATH that ends in `\` or `/`, or a PATH with another extension or none. Folders that do not exist yet are created. `cq-top` prints the full path of the file it wrote. It refuses a PATH that is an existing file without an `.html` or `.htm` extension, so it never overwrites that file. An error names PATH and says whether it was taken as a file or a folder.
- `--html-screens DIR` draws the four screens at 140 x 42 cells, in the saved theme, with one 9 x 18 pixel box per cell. A browser can turn each page into a picture, for example `msedge --headless=new --screenshot=overview.png --window-size=1260,756 file:///.../overview.html`.
- `--report PATH` writes one self-contained analysis of the queue's history: headline figures, who talks to whom (chord diagram and sender by recipient matrix), claim wait per recipient, task turnaround and reply rate per worker, states by type, reject reasons, messages in flight, messages by day and hour, a table of sessions with a sparkline of messages sent per day, where the bytes are (treemap), byte anatomy and the 15 biggest messages, watcher exits per day and per session, session-ID restarts per name, the 6 largest threads and orphan links. PATH works as for `--html`; in a folder the file is `cq-report-YYYYMMDD-HHMM.html`, in local time. Times and days are in the same time zone as for `--html`. The report reads `inbox/`, `.processing/`, `done/`, `rejected/`, `dlq/`, `watch-exits.log` (and `.old`), heartbeats and member records; it ignores `archive/`. `done/` and `rejected/` keep 14 days, so the report covers at most 14 days of finished messages. The heatmap and sparklines show at most the newest 31 days.
- The report shows metadata and sizes only: no message bodies and no subjects. Body and subject are measured in bytes. A reject reason shows only its first few words, and a watcher exit reason loses its PIDs and times. Session IDs are counted, never shown. The report has about 20 lines of inline script, for tooltips and the chord's hover; it reads fully without them and loads nothing from the network. The `--html` dashboard stays script-free.
- The options can be given together. `--html` and `--html-screens` share one snapshot; `--report` reads the queue on its own, so `--report` alone does not scan sessions.
- The footer of the `--html` and `--report` pages names the `cq-top` version that wrote them. The `--html-screens` pages show it in the header line, as on screen.
- An export never includes message bodies. Every string from the queue is HTML-escaped.
- `cq-top` refuses a path that is the queue root or inside it, and then writes nothing (exit 70). A bad argument exits with 64.
- The output names sessions. The dashboard and screens also show message subjects, session titles and spend estimates. Keep it out of public places.
- `--html` and `--html-screens` scan sessions once, in the foreground, so they take a few seconds.

## Overview screen

- **Watchers.** One row per name: heartbeat age, [mode](#watcher-mode), watcher process ID, Claude Code session, that session's context (as on the [Sessions screen](#context-colour), `-` without a matching session or figure), and the number of queued, claimed, done, rejected and dead-lettered messages. A heartbeat older than 90 seconds shows as `STALE`. A name that is asleep (`sleep/<name>` exists) shows `asleep` instead, and gets a row even with no heartbeat. The last column is the watcher's `cq` version, from `heartbeat/<name>.watcher` (`unknown` for a watcher from a `cq` older than 1.11.0, `-` without a pid file). It is red, and in the HTML dashboard marked `outdated`, when it is not the version of the `cq` library that `cq-top` was built with. A narrow terminal drops the context column first, then the version column. It never shows the context while it hides the version.
- **In flight.** Queued and claimed messages, oldest first. A message that stays here for a long time is probably stuck. An [overdue](#overdue-tasks) task is drawn in the warning colour, with `▲` before its age.
- **Recent.** The 40 newest finished, rejected and dead-lettered messages.

The state glyphs are `◌` queued, `◐` claimed, `●` done, `✕` rejected and `!` dead-lettered.

## Sessions screen

One row per Claude Code session, Codex thread and Antigravity (Gemini) conversation on this computer, from the Antigravity CLI or the desktop app, with whether it is working. Claude Code rows also show what they cost today. Codex rows show tokens but no cost, and Antigravity rows show activity only. See [Codex and Antigravity rows](#codex-and-antigravity-rows) for what each shows and its limits.

- **CPU and Memory.** Two boxes at the top. Each has figures on the left and a graph on the right. The graph shows the whole computer, Claude's share of it and Codex's share of it, each in its own theme colour, all 0 to 100 %. Claude's share is drawn from the bottom and Codex's share on top of it. A `■` beside a figure shows its colour.
  - CPU figures: **Total** (0 to 100 % across all cores), **Claude** and **Codex** (all their processes together, as a share of the whole computer, so they fit the same graph), **Busy cores** (cores at 50 % or more of that core) and **Cores**. The table's cpu% column stays in % of one core.
  - Memory figures: **Used** of total, **Available**, **Swap** used of total, **Claude** and **Codex**. GB here are GiB, as Task Manager and `top` count them.
  - Which processes count for Claude and for Codex is in [Claude and Codex processes](#claude-and-codex-processes).
  - The graph keeps one sample per scan, the newest 120 (6 minutes), and fills from the right. The history exists only in the live view. An export takes one snapshot, so it draws the current level as one bar, Claude's share first, then Codex's, with the note "the graph builds in the live view". The `--html` dashboard gives the same figures as text.
  - A box too narrow for its graph shows the figures only.
- **Sessions.** One row per session, sorted working, then recent, then idle. Within each group, the newest activity is first.

| Column | What it shows |
| --- | --- |
| session | The name of the cq watcher running in the session's folder. Else the session's custom title, without a leading `RC: ` (for Codex, the thread's name; for the Antigravity CLI, the conversation's title). Else the folder's last part, or `<repo>/<worktree>` for a worktree under `.claude/worktrees`. |
| agent | `claude`, `codex`, `gemini` (the Antigravity CLI) or `gemini-app` (the Antigravity desktop app). |
| state | `● working`, `◐ recent` or `○ idle`. `▲ idle` (warning colour) is an idle session with cq messages queued or claimed. |
| model | The model of the newest reply, without `claude-` and the date, for example `opus-5-5`. For Codex, the thread's model. `-` for the Antigravity CLI. |
| context | Tokens in the newest reply's prompt: input plus cache writes plus cache reads. For Codex, `input_tokens` of the newest reply, which already includes cached input. `-` for the Antigravity CLI. Over 150,000 the cell is orange, and over 250,000 it is in the error colour (red). The rest of the row keeps its colours. |
| tokens | Tokens since local midnight: input, cache writes, cache reads and output, for the main transcript and its subagents. For Codex, how much the thread's running total grew since midnight. `-` for the Antigravity CLI. |
| est.cost | An estimate of those tokens at API list prices. It is not your plan's bill. `?` means a model has no price in the table. `-` for Codex and the Antigravity CLI, which have no price table. |
| cpu% | CPU of the session's process and its child processes. 100 is one core. |
| mem | Memory of the same processes. |
| sub | Subagent transcripts written in the last 10 minutes. `-` for Codex and the Antigravity CLI. |
| cq, wait, claim | The cq watcher's heartbeat age (`off` without a heartbeat, `STALE` after 90 seconds, `asleep` when its name is asleep, `-` when no watcher runs in the folder), and its queued and claimed messages. |
| mode | The cq watcher's [mode](#watcher-mode): `inbox`, `codex`, `agy`, `agy-s` for Antigravity session mode, or `mon` for monitor. `-` when it is not known. |
| last change | The newest of the last commit on the folder's own `HEAD` and the newest file that `git status` lists in that worktree. Sessions in different worktrees of one repo show their own work. It is checked only when there is a sign of change (see [Background work](#background-work)), so an agent's edit can show up to 5 minutes late after a long run of turns without edits, and an edit by hand in an idle session's folder up to 15 minutes late. |
| age | Time since the transcript, or a subagent transcript, was last written. |

A narrow terminal drops the least important columns first: mem, sub, claim, mode, last change, est.cost and tokens.

<a id="codex-and-antigravity-cli-rows"></a>

### Codex and Antigravity rows

**Codex.**

- Threads come from the `threads` table in Codex's state database, `state_N.sqlite` (the highest N) in Codex's SQLite home. That home is found as `cq watch --to-codex` finds it: `sqlite_home` in `config.toml` in `CODEX_HOME` (default `~/.codex`), then `CODEX_SQLITE_HOME`, then `CODEX_HOME`.
- Archived threads and threads that another thread started (a `source` with a `subagent` key, such as a Guardian review) are skipped.
- A thread is shown when it was updated in the last 24 hours, when a `cq watch --to-codex` watcher names it, or when it is the newest thread in a folder where a Codex chat runs in a terminal.
- Context and tokens come from the `token_count` lines of the thread's rollout file, read like a Claude transcript: the tail first, then only the lines added since the last scan. A running total that goes down gives 0 tokens rather than a guess.
- The cq columns come from a `cq watch --to-codex THREAD` watcher whose THREAD is the thread's ID or its exact name. A `codex` watcher is not matched to other rows by folder.
- cpu% and mem are those of a `codex` process in the thread's folder that is a chat in a terminal: one without a subcommand such as `app-server`, `exec` or `queue`. They go to the newest thread in that folder only. Codex app threads have no process of their own, so they show `-`.

**Antigravity CLI (Gemini).**

- Conversations come from the `conversation_summaries` table in `~/.gemini/antigravity-cli/conversation_summaries.db`. Conversations with a parent conversation or a nesting depth above 0 are skipped.
- The state uses `last_modified_time`, and a `step_count` that grew since the last scan counts as activity now. `status`, `not_fully_idle` and `killed` are not used, because their meaning is not documented.
- The folder is the first entry in `workspace_uris`. It is used for last change, for cpu% and mem (an `agy` process in that folder; an `agy -p` turn, such as a `--to-agy` watcher starts, does not count) and for the cq columns (a watcher started under that `agy` process).
- A conversation is shown when it changed in the last 24 hours, when a `cq watch --to-agy` watcher names its ID, or when it is the newest in a folder where `agy` or its cq watcher runs.
- The cq columns come first from a `cq watch --to-agy CONVERSATION_ID` watcher that names the conversation's ID. A `--to-agy` watcher is not matched to other rows by folder. A `--to-agy-session` watcher has no conversation ID on its command line, so it is never matched by ID.
- Model, context, tokens and cost show `-`. The Antigravity CLI keeps them in undocumented protobuf data, which `cq-top` does not parse.

**Antigravity desktop app (Gemini).**

- Conversations come from the same `conversation_summaries` table, with the same columns, in `~/.gemini/antigravity/conversation_summaries.db`. They are read as the CLI's are, and their agent is `gemini-app`.
- The app also lists the CLI's conversations in its database, with the same IDs and a `source` of `CORTEX_TRAJECTORY_SOURCE_CLI`. Those are shown once, as `gemini` rows, from the CLI's database when it holds them.
- cpu% and mem show `-`: no desktop app process is matched. An `agy` process or a watcher in the same folder is not matched to these rows. A `cq watch --to-agy` watcher that names the conversation's ID is. A `--to-agy-session` watcher, the mode in daily use in the App, has no conversation ID on its command line, so its App row shows no cq columns. Its name still shows in the Workers table.
- The app's `conversations/` folder (one SQLite file of protobuf steps per conversation) is not read.
- A missing database, a missing table or another set of columns gives no desktop app rows, and the CLI's rows are not affected.

**Both.**

- The databases are opened read-only with `mode=ro`, as any SQLite reader opens them, so a write by the app is seen whole or not at all. A read takes brief shared read locks, never a write lock, and never checkpoints. When the app has closed the database, SQLite may create its own `-shm` file and an empty `-wal` file beside it and leave them there; the app reuses or removes them. The databases are never copied.
- A missing app, file, table or column, a lock held past 100 ms, or a database that SQLite cannot open read-only gives no rows for that scan and no error. The next scan tries again.
- A cq watcher started under a Claude session goes to that session's row only, and one started under `agy` to that conversation's row only, even when both run in one folder.

### State rule

- **Working:** a transcript (main or subagent) was written in the last 2 minutes, or the processes use at least 5 % of one core.
- **Recent:** written in the last 45 minutes.
- **Idle:** older.

The rule is `sessions::state`, and the warning is `sessions::warn`.

### Context colour

- **Normal:** 150,000 tokens or fewer.
- **Orange:** more than 150,000 (`CONTEXT_WARN`). Each theme has its own orange for this, apart from its warning colour.
- **Error colour (red):** more than 250,000 (`CONTEXT_BAD`).

The rule is `sessions::context`. Only the context cell changes colour. The `--html` dashboard uses the same rule and colours.

### How sessions are found and matched

- Transcripts are in `~/.claude/projects`, or `$CLAUDE_CONFIG_DIR/projects` when that is set. On Windows, `~` is `%USERPROFILE%`.
- Claude Code names each project folder after the session's working folder, with every character that is not an ASCII letter or digit replaced by `-`. A session is the newest transcript in a project folder. Its subagents are in `<session id>/subagents/`.
- The real working folder comes from the first `cwd` in the transcript whose encoding matches the folder name. Nothing else is read from that line.
- A folder is shown when a Claude process runs in it, or when its transcript was written in the last 24 hours.
- A Claude process is a process named `claude`. Helper processes with a `--type=` argument and the macOS `Claude.app` Electron host (`Claude.app/Contents/MacOS/Claude`) count in the Claude totals but are not sessions; Claude Desktop's bundled `claude-code/.../claude.app/Contents/MacOS/claude` processes are sessions. Each session process is matched to a folder by encoding its working folder. On macOS, folder matching is case-insensitive and treats `/private/var` and `/private/tmp` as `/var` and `/tmp`.
- On macOS, Homebrew's `agy` wrapper runs a binary named `antigravity` outside `Antigravity.app`, which is matched as an Antigravity CLI process (`gemini`), while `Antigravity.app` itself is not.
- A cq watcher is a `cq` process. Its name comes from `cq watch --as NAME` in its arguments, or else from its `heartbeat/NAME.pid` file in the queue root. It belongs to the nearest session process among its parents, up to 10 steps up, because a session often runs `cq watch` from another folder. A watcher with no session above it belongs to its own working folder.
- An inbox watcher that the Bash tool starts in the background matches the same way. On Windows it runs under three `bash` processes below the session's `claude` process (checked on 28 October 2026).
- A sleeping name has no `cq` process. Its row is the one that last showed that name while `cq-top` ran. Else, for a Claude Code row only, it is the row for the folder in line 3 of its `members/` record (the watcher's working folder), when the record's key is a Claude Code Desktop session's (`local_...`). A sleeping Codex watcher goes only with the thread it was seen with, and a sleeping name whose owner is unknown or another agent's goes with no row. A name that matches none of these shows only on the Overview screen.

### Claude and Codex processes

The CPU and Memory boxes count Claude and Codex like this:

- A **Claude process** is a process named `claude`, or a process whose executable is inside `Claude.app/Contents` (the macOS desktop app and its helpers).
- A **Codex process** is a process named `codex` or `codex-…` (for example `codex-code-mode-host`), or a process whose executable is in a folder named `OpenAI.Codex_…`, `OpenAI/Codex`, `.codex` or `Codex.app`. On Windows the Codex app is `ChatGPT.exe` in an `OpenAI.Codex_…` package folder, so the ChatGPT app is not counted. Names and folders are compared without case.
- Every other process counts for the nearest Claude or Codex process among its parents, the same way a session's cpu% includes its child processes. So a build that a Claude session runs counts for Claude, and a `node` that Codex runs counts for Codex.
- No process counts for both. A Codex that a Claude session starts counts for Codex, with everything below it, and a Claude that Codex starts counts for Claude.
- A process with neither above it counts for neither.

The rule is `own_owner` and `owners` in `tools/cq-top/src/sessions.rs`. The Codex names were checked on Windows on 29 October 2026. `Codex.app` is for macOS and is not tested.

### Tokens and cost

- Each reply is counted once, by its message ID, or by its request ID when there is no message ID. Claude Code writes one reply on several lines.
- `<synthetic>` replies are skipped.
- Today starts at local midnight, in the same time zone as `cq`'s local times: `CQ_TZ`, else `tz` in the root's `config.toml`, else the build's default, else the system zone. Times in transcripts are UTC.
- Transcripts are read incrementally: each scan reads only the lines added since the last one.
- Prices are in `PRICES` in `tools/cq-top/src/sessions.rs`. They come from <https://platform.claude.com/docs/en/about-claude/pricing>, read on 28 October 2026. Cache writes use the 5-minute or 1-hour price as the transcript records them. Haiku 5.5 costs more for a prompt over 100k tokens, so the cost is worked out reply by reply. Fast mode, batch and regional prices are not applied.

### Background work

- A background thread scans every 3 seconds. A key press never waits for a scan. The first scan reads today's transcripts and takes a few seconds. After that, a scan took 90 to 410 ms on the test computer (12 sessions, 32 cores). Reading the process list takes about 80 ms of that.
- Another background thread fills the last change column. It runs `git` for a folder only when there is a sign of change, and never more than once every 60 seconds per folder. `git status` reads every file in the worktree, so an idle session should not cost a run every minute (before cq-top 0.7.0 it did: tens of thousands of file reads a minute with a few large worktrees listed).
  - A sign of change is one of these: the folder was never checked; one of the folder's cheap markers changed; or the session was active since the last check and its back-off has passed. The markers are the modification time and size of the folder itself and of the worktree's own `HEAD`, `index` and `logs/HEAD` in its git folder. Reading them walks nothing. They are read at most every 5 seconds. A commit, a checkout, a reset, `git add`, and a new or deleted file directly in the folder change them.
  - Active means a write to the session's transcript or one of its subagent transcripts (the source of the age column). For a Codex or Antigravity row it means a change to its thread or conversation, the same source as that row's age.
  - The back-off: while the session is active but checks find no change, the time between checks grows 1, 2, 4, then 5 minutes, and stays at 5. A check that finds a change (a new last change, or a changed marker) sets it back to 1 minute.
  - Every folder is also checked at least every 15 minutes, active or not.
  - An edit deep in the tree changes no marker. An agent's edit shows within 1 minute while edits keep coming, and within 5 minutes after a long run of turns without edits. An edit by hand or by another program that writes no transcript, in a folder whose session is idle, shows within 15 minutes.
  - A folder that no row has listed for 2 minutes is no longer checked.
  - What this costs, and a Windows setting that makes each walk also write to the disk: [Disk and CPU use](#disk-and-cpu-use).
  - `git` runs with `GIT_OPTIONAL_LOCKS=0`, so `git status` does not write the index. It does not use `core.fsmonitor` or `core.untrackedCache`: both need `git status` to write the index to help the next run, and `fsmonitor` would leave a background process running in each worktree.
- If a background thread stops because of a fault (a panic), `cq-top` does not go on with old session data. It leaves the full-screen view, prints the panic message and which thread stopped, and exits with code 70.

### Privacy

The screen and the exports never show message text. They show only counts, times, model names and session titles. `cq-top` uses only the `type`, `cwd`, `customTitle`, `timestamp`, message and request IDs, model and token counts from each transcript line. From Codex it reads thread IDs, names, folders, models, times and the token counts of `token_count` lines, never `title` (often the start of the first message), `first_user_message`, `preview` or message lines. From the Antigravity CLI it reads conversation IDs, titles, step counts, times and folders, never `preview` or `raw_summary`.

### Without process data

If the process list cannot be read, one box says so in place of the CPU and Memory boxes. CPU and memory show `-`, no cq watcher is matched (so the cq columns show `-`), and the state uses file activity only. A process whose working folder cannot be read, for example one owned by another user, is not matched to a session.

### Platforms

Process data and the CPU and Memory figures come from the `sysinfo` crate, with the same code on every system. The screen is tested on Windows. It is expected to work on macOS and Linux, but it is not tested there yet: see issue #17.

## Flow screen

The Flow screen is laid out like the [Sessions screen](#sessions-screen): a box with figures on the left and a graph on the right, then tables with a header row. It shows only names, counts and times.

- **Messages sent, last hour.** Figures on the left: **Total**, **Last 5 min**, **Peak** (the busiest minute) and **Average**, per minute. The graph on the right has one bar per minute: the oldest is on the left and now is on the right. Its scale runs from 0 to the peak.
- **Who talks to whom.** One row per sender and receiver: `from`, `to`, `messages` (in the last hour) and `last` (the age of the newest one), and a bar scaled to the busiest pair. The busiest pair is first; pairs with the same count are newest first. The title shows how many pairs there are, and how many are listed when they do not all fit.
- **Workers.** One row per watcher, then any other name that sent a reply in the last hour. A dim line under the title explains the columns.

| Column | What it shows |
| --- | --- |
| worker | The queue name. |
| state | From the heartbeat: `live`, `STALE` after 90 seconds, `asleep` when its name is asleep, `off` without a heartbeat. `-` for a name with no watcher. |
| mode | The watcher's [mode](#watcher-mode): `inbox`, `codex`, `agy`, `agy-session` or `mon`. |
| queued, claimed | Messages waiting in its inbox, and being worked on. |
| overdue | Its [overdue](#overdue-tasks) tasks, as `▲ N` in the warning colour; the worker's name is then also in the warning colour. `-` for a name with no watcher and no overdue tasks. |
| load | queued + claimed as a bar, full at 4. The colour shows queued messages (warning colour), only claimed ones (info colour), or `STALE` (error colour). |
| median task→reply | The median time from a task being sent to its reply being sent, over the replies in the last hour. `-` with no replies. |
| replies | Replies sent in the last hour. |

The overdue rule, with its limits, is under the Workers box. A narrow terminal drops the least important columns first: replies, mode, overdue, the median, load, claimed and queued. In the Who talks to whom table it drops the bar, then last, then messages.

## Overdue tasks

A task is overdue when it has been unclaimed for 30 minutes, or claimed for 120 minutes without `cq done`. The rule and its settings are in [Commands](COMMANDS.md#overdue-tasks): `cq-top` reads the same `CQ_OVERDUE_UNCLAIMED_MINUTES` and `CQ_OVERDUE_CLAIMED_MINUTES` variables at start.

- **Header.** Every screen's header shows the count: a dim `0 overdue`, or `▲ N overdue` in the warning colour.
- **Overview.** Each overdue task's In flight row is in the warning colour, with `▲` before its age.
- **Flow.** The Workers table has an overdue column.
- **Export.** The dashboard has a note with the count and the limits, and marks each overdue task in In flight with an `overdue` chip.
- `cq-top` only reads. It never moves or resends a task, and it shows overdue tasks under `PAUSE` too. Every theme uses its own warning colour.

## Rejected screen

- **Rejected and dead-lettered.** The newest messages in `rejected/` and `dlq/`, newest first, with the reason from each `<id>.reason.json` file. The title shows how many are listed and how many there are in all. Up to 40 are read; the screen lists as many as fit.
- A message that cannot be read, which is often why it was dead-lettered, still gets a row. Its time and sender come from its file name and its receiver from its folder.
- Message bodies are never shown on this screen, even with `b`.

## Watcher mode

A watcher runs in one of five modes (see [Commands](COMMANDS.md#watch-into-the-inbox)):

- **inbox** (the default): `cq watch --to-inbox`, a background process that posts into the session's inbox. It has no time limit and keeps one process ID until it stops. It survives `/clear`.
- **codex**: `cq watch --to-codex`, a background process that wakes a Codex chat with `codex queue` (see [Commands](COMMANDS.md#wake-a-codex-chat)). It has no time limit. It usually runs outside the chat it wakes, and its `members/` key is `codex-<name>` unless `CQ_SESSION_ID` was set.
- **agy**: `cq watch --to-agy`, a background process that wakes an Antigravity CLI conversation with `agy` print-mode turns (see [Commands](COMMANDS.md#wake-an-antigravity-cli-conversation)). It has no time limit. It runs outside the conversation it wakes, and its `members/` key is `agy-<name>` unless `CQ_SESSION_ID` was set. Its row's agent is `gemini`.
- **agy-session**: `cq watch --to-agy-session`, a background command that an open Antigravity session (CLI or App) starts itself, normally with `/cq-start`. It wakes that session with `agentapi send-message` (see [Commands](COMMANDS.md#session-mode)). Windows only. It has no time limit, and keeps running while its name is asleep. The Sessions screen shows it as `agy-s`.
- **monitor** (the fallback): `cq watch` under a Claude Code Monitor. It stops after 1790 seconds and the session re-arms it, so it gets a new process ID about every 30 minutes.

An inbox watcher that is killed without warning does not tell its session. Its heartbeat then shows `STALE` after 90 seconds, so the Watchers box is where you see that an inbox watcher has stopped.

`cq-top` takes the mode from `--to-inbox`, `--to-codex`, `--to-agy` or `--to-agy-session` in the watcher process's arguments while it can see the process. Otherwise it reads line 4 of the name's `members/` record. A record without line 4 (from an older `cq`) means monitor. A name with neither shows `-`.

Nothing else in `cq-top` depends on the mode. Liveness is the heartbeat age in both modes, and `cq-top` shows only the current process ID, so it counts no restarts.

## Themes

| Theme | Look |
| --- | --- |
| `classic` | Your terminal background, one colour for each meaning, single-line borders. |
| `amber` | One amber colour on near-black, double borders, coarse bars. Bold, underline and inverse text carry the meaning. |
| `neon` | Truecolor on dark navy, rounded borders, fine bars. |

A theme has two parts. Its colours are one palette in `PALETTES` in `src/theme.rs`, in the `cq` library, which cq-tray uses too. Its borders and bar glyphs are one entry in `THEMES` in `tools/cq-top/src/draw.rs`. The two lists have the same order.

One table in `src/theme.rs` (`Kind::role`) gives the colour of each state, for both tools. In `cq-top`, `running` and `live` use the OK colour, `asleep` the info colour, `STALE` and `PAUSED` the bad colour, and an overdue task the warning colour.

## Disk and CPU use

`cq-top` reads; it never writes to the folders it looks at. Most of its disk and CPU use comes from the last change column on the Sessions screen.

- **What a git check reads.** A check runs `git log`, `git rev-parse` and `git status` in the folder. `git status` looks at every file in the worktree. In a large worktree that is tens of thousands of file reads, for example 23,000 to 29,000 file events per run in one measured repo.
- **How often.** From cq-top 0.7.0, a folder is checked only when there is a sign of change: its session wrote, or one of its cheap markers changed (see [Background work](#background-work)). That is at most once a minute while its session works and checks keep finding changes, backing off to once every 5 minutes while they find none, and every 15 minutes when the session is idle. Between checks, `cq-top` reads only a few file times per folder, at most every 5 seconds. Before 0.7.0 every listed folder was checked every minute, idle or not.

### NTFS last-access updates (Windows)

With NTFS last-access updates on, Windows records when each file was last read. Then every tree walk, by `git status` or any other program, also writes file records to the disk. On one PC with hard disks (a RAID array), cq-top 0.6.0 caused about 1.3 MB/s of such writes, roughly 100 GB a day, with a few large worktrees listed. cq-top 0.7.0 walks much less often, but the setting still affects every program that reads many files.

To check the setting, run in any shell:

```powershell
fsutil behavior query disablelastaccess
```

| Value | Meaning |
| --- | --- |
| 0 | User managed, updates on |
| 1 | User managed, updates off |
| 2 | System managed, updates on |
| 3 | System managed, updates off |

"System managed" means Windows turns the updates on or off by its own policy. When group policy controls the setting, the system managed values cannot be set and are not shown.

To turn the updates off, run in an administrator shell:

```powershell
fsutil behavior set disablelastaccess 1
```

It takes effect at once, with no restart. To turn them back on, use `0` (or `2` to let Windows decide). Programs that rely on last-access times, such as some backup, archiving or storage-tiering tools, then see old times. `cq-top` never changes this setting; it is the user's choice. The values above are from the `fsutil` help text on Windows 11 Pro (build 26300).

### Optional: faster `git status` in your own repos

You can make every `git status` in a repo cheaper, cq-top's checks and your own, by turning on git's file-system monitor and untracked cache in that repo's config:

```powershell
git config core.fsmonitor true
git config core.untrackedCache true
```

`core.fsmonitor=true` uses git's built-in monitor (Windows and macOS, Git 2.37 or later). It starts one background `git fsmonitor--daemon` process per worktree, which keeps running.

`cq-top` never sets these, in your config or with `-c` on its own calls. With `-c` they would not help: `cq-top` runs `git status` with `GIT_OPTIONAL_LOCKS=0`, so git never writes the index, and the index is where git keeps the monitor's token and the untracked cache for the next run. They help only when some other `git` command (yours, or your editor's) writes the index. This is reasoning from how git works; it was not measured.

## Limits

- A watcher counts as alive when its heartbeat is less than 90 seconds old. The process ID is shown, but `cq-top` does not check that the process exists.
- `cq-top` never opens a watcher's lock file. Opening it creates the file, and a probe at the wrong moment could stop a starting watcher from starting.
- `cq watch` rewrites the heartbeat file in place, so `cq-top` can read it half written. It then keeps the last good value instead of showing the watcher as stale.
- A message that moves between folders while `cq-top` reads them can be counted twice, or missed, for one refresh. The next refresh is correct.
- `cq-top` does not wait for the claim lock. A task that is being claimed can show as overdue for one refresh, because `cq claim` sets the claim time just after it moves the file.
- The Flow screen counts a queued or claimed message in "last hour" only if it was sent in that hour. An older message that is stuck still shows on the Overview screen.
- The Recent list reads only the 40 newest files on each refresh, and the Rejected screen reads only the 40 newest rejected and dead-lettered files.
- The median reply time includes the time the worker takes to write its reply.
- An `info` message that nobody claims counts as load.
- `cq` keeps only the latest heartbeat, so `cq-top` shows no heartbeat history.
- The Sessions screen shows only the newest transcript in each project folder. Two sessions in one folder show as one row, and its CPU and memory are those of all Claude processes in that folder.
- The folder encoding loses information: `a-b` and `a.b` encode the same. Claude Code may shorten a very long folder name, and `cq-top` then cannot match its process.
- Session cost is an estimate from list prices. It does not know about plan limits, discounts or fast mode.
- Codex and Antigravity rows read app databases whose layout is not documented. A new version of an app can change it, and its rows then disappear until `cq-top` is updated. The table and column names were checked on Windows on 3 November 2026, and the desktop app's on 7 November 2026.
- At 140 columns, the header line is too long for all four tabs and the key help, so its end is cut.

## Dependencies

`cq-top` uses `ratatui` for the terminal, `serde` and `serde_json` for heartbeats and transcripts, `jiff` for local midnight, `sysinfo` (system feature only) for process CPU, memory and working folders, and `rusqlite` (bundled SQLite, the same version and features as `cq`) for the Codex and Antigravity CLI databases.

## Build and test

`tools/cq-top` is a member of the repo's Cargo workspace, and a default member. The four required checks at the repo root build and test it with `cq`:

```bash
cargo build
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

To check only `cq-top`, add `-p cq-top` to each command. The tests use a temporary queue root and never touch a real one.
