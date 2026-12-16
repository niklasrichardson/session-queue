# Tray app phase 1: implementation plan

Status: plan for [issue #63](https://github.com/niklasrichardson/session-queue/issues/63), 16 Dec 2026. Built on `feat/tray-app` (draft PR #145) before that PR is merged. Design: [`tray-app.md`](tray-app.md). Window layout: [`tray-app-wireframes.html`](tray-app-wireframes.html). This plan does not change an owner decision in the design.

## 1. Goal and scope

Goal: the owner starts cq-tray once (or at logon), and it keeps the Codex and Antigravity CLI watchers running, shows every watcher's state in a window that looks finished, and notifies when one fails or goes stale.

**In phase 1** (the "1 MVP" row of the phase table, plus the window from the wireframes):

- Read `%APPDATA%\cq-tray\watchers.json` (version 2). Own `--to-codex` and `--to-agy` watchers: start, stop, restart, take over (button only).
- Restart policy by exit code, with backoff, as in the design's process model.
- Supervise inbox, monitor and session watchers: status only, and say which session must run `/cq-start`.
- Window: header, banners, watcher list, detail panel, legend, and empty and error states (wireframes 2 and 3).
- Tray icon colour and menu (wireframe 1).
- Toasts for `failing`, `needs review`, `held elsewhere` and a stale inbox watcher, with cq-tray's own AppUserModelID.
- Settings (part of wireframe 5): start at logon, toast switches, theme, and the config change check.
- Colours from cq-top's themes, through one shared source in the `cq` library.
- The three phase 0 follow-ups from issue #63.

**Not in phase 1:**

| Item | Where it goes | Reason |
| --- | --- | --- |
| Add and edit form (wireframe 4), the **+ Add watcher** and **Edit** buttons | Phase 2 | Phase table |
| Broker (`--agy-broker`) and `cq dispatch` entries | Phase 2 | Phase table, decision 6. Phase 1 rejects such entries with a clear line. |
| Codex app-server helper, and the "Resume needs app-server" line in the detail | Phase 2 | Decision 4 |
| "Check not taken" and "message waiting" toasts | Phase 2 | Phase table |
| "PAUSE on for over an hour" toast | Phase 2 | Not in the phase 1 row |
| **Restart outdated** button | Phase 2 | Not in the phase 1 row; the detail shows `outdated` |
| Toast action buttons (**Restart now**, **Copy folder**) | Phase 2 | They need a COM activator; in phase 1 a click on the toast opens the window |
| "Leave owned watchers running when the app quits" (wireframe 5) | Dropped | Conflicts with decision 3 |
| PAUSE, sleep and wake buttons; any queue write | Phase 3 | Decision 5 |
| macOS and Linux | Phase 3 | Phase table |

## 2. Slices in build order

Each slice is one commit and one review. "Unit tests" means tests on a temporary queue root or temporary folder, never the live root. All four repo checks pass after each slice, plus `cargo clippy -p cq-tray --all-targets -- -D warnings` and `cargo test -p cq-tray`.

### S1. Phase 0 follow-ups

- Partial members listing (issue #63 item 1): add `cq::members::members_checked`, which returns the records and the count of entries it could not read. `rows::read` shows "N member records could not be read" instead of a shorter list that looks complete.
- Crashed scan thread (item 2): the app sees the closed channel, shows "The status reader stopped: …" and starts a new scan thread once per minute at most.
- Refresh every 2 s, as the design says (the spike uses 5 s).
- Files: `src/members.rs`, `tools/cq-tray/src/rows.rs`, `tools/cq-tray/src/main.rs`.
- Tests: an unreadable record (a folder with a record's name) gives a count of 1. The panic path is checked with a scan function that panics in a test build.
- Done when: both follow-ups show an error in the window, and `cq` output is unchanged.

### S2. Shared colour roles (`cq::theme`)

- Move the colour roles of cq-top's `THEMES` (`tools/cq-top/src/draw.rs`) into a new `cq::theme` module with no new dependencies: per theme, `text`, `dim`, `accent`, `ok`, `warn`, `bad`, `info`, `alt`, `codex`, `hot`, `head` and `bg`. A colour is a terminal colour (`Named`, `Indexed`) or `Rgb`, plus bold, underline, italic and inverse flags.
- Add one table of data kinds to roles, used by both tools: `running` and `live` to `ok`; `asleep` to `info`; `stale`, `failing`, `needs review`, `held elsewhere` and `PAUSE` to `bad`; `backoff`, `overdue` and `starting` to `warn`; `stopped` by the owner to `dim`. These follow cq-top today; see question Q2.
- cq-top converts roles to `ratatui::Style`; borders, bar glyphs and gauges stay in cq-top.
- Files: `src/theme.rs` (new), `src/lib.rs`, `tools/cq-top/src/draw.rs`.
- Tests: for each theme, every converted `Style` equals the literal it replaces (the old table is kept in the test). cq-top looks the same.
- Done when: cq-top takes every colour from `cq::theme`, and a live look at the three themes shows no change.

### S3. Crate layout and the config

- Split cq-tray so that its pure modules (`config`, `check`, `policy`, `model`) build and test on every platform; only the GUI, the tray and process code stay Windows only. CI then runs their tests on Linux and macOS too.
- `config.rs`: read and check `watchers.json` version 2 (fields as in the design). Rules: `version` is 2; unknown fields are an error (as `start-watchers.ps1`); `cq` and `bin` are absolute paths that exist, no `PATH` lookup; names valid by `cq::names`; no name twice; `mode` is `codex` or `agy`; `broker` or dispatch entries are rejected for phase 1; `restart` is `never`, `on-failure` or `always`; `prompt` is a non-empty fixed string.
- `args()` builds the `cq watch` argument list (`--as`, `--to-codex` or `--to-agy`, `--codex-bin`/`--agy-bin`, the prompt flag, `--codex-resume`), as separate arguments, never a shell line.
- Files: `tools/cq-tray/Cargo.toml`, `src/config.rs` (new), `main.rs`, `.github/workflows/ci.yml` if needed.
- Tests: each rule; a missing file is "no config", not an error; `args()` for each mode.
- Done when: a bad config gives one line that names the field, and the Linux CI job runs the config tests.

### S4. Config change check

- `check.rs`: the app keeps an accepted copy, `%APPDATA%\cq-tray\accepted.json`, and its SHA-256. If `watchers.json` differs, the app starts nothing from the change. It lists what differs: added, removed and changed entries, with executable paths (`cq`, `bin`) shown in full. **Accept** copies the file to `accepted.json`. **Revert** writes `accepted.json` back.
- The first run with a config is a change too: nothing starts until the owner accepts it once.
- Unchanged entries keep running while a change waits.
- Files: `src/check.rs` (new).
- Tests: no copy, same file, a changed `bin`, an added entry, a removed entry, a file changed between the check and Accept (Accept compares the hash it showed).
- Done when: a changed executable path never starts without Accept.

### S5. Restart policy

- `policy.rs`: a pure state machine per owned watcher. Input: an exit (code or none, the last `cq:` line, run time), the restart setting, the sleep flag, and the time. Output: the new state and the next action.
- It follows the design's exit table: 0 restart at once; 5 `held elsewhere`, no retry; 7 `asleep`, start again when `sleep/<name>` goes; 9 backoff; 11 backoff, but stop on "another conversation"; 64 and 70 stop and show the `cq:` line; killed: backoff. Backoff 5 s, 30 s, 2 min, 10 min, then 30 min; reset after 10 min running; `failing` after 3 failures in a row. An exit after the owner pressed **Stop** is `stopped`, with no restart.
- Files: `src/policy.rs` (new).
- Tests: one per row of the exit table, the backoff steps and reset, `restart: never` and `always`, with a fake clock.
- Done when: every exit code has a test.

### S6. Row model

- `model.rs`: one row per name in the config or in `members/`. Owner: `app` (in the config), `session` (member mode `inbox`, `monitor` or `agy-session`), or `other` (a `codex` or `agy` name not in the config, for example one that `start-watchers.ps1` runs). `other` rows are status only.
- State: owned rows take it from `policy`; other rows from `cq::status::read`, plus `stale` when the state is `stopped`, the heartbeat is over 90 s old and a member record exists.
- PC sleep: if the wall clock jumps more than 30 s past the expected scan time, the model calls nothing stale for 90 s.
- Each row carries kind, heartbeat age, mode, PID, version and `outdated`, the last exit, and its working folder (line 3 of the member record).
- Exits: lines for the name from `watch-exits.log` and `.old` through `cq::exitlog::read_all`, newest first, at most 20.
- Files: `src/model.rs` (new), replaces most of `rows.rs`.
- Tests: on temporary roots, each owner and state, the stale rule, the resume grace, exits for one name only.
- Done when: the model gives the wireframe's sample rows from a matching temporary root.

### S7. Process supervisor (Windows)

- `supervisor.rs` starts an owned watcher: the absolute `cq` path and the `args()` list; `CQ_ROOT` set to the root the app reads, so status and child agree; the session variables removed with `cq::members::remove_session_vars`, plus `CLAUDE_CODE_MESSAGING_SOCKET` and `CLAUDE_CODE_MESSAGING_TOKEN`; flags `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP`.
- Each child goes into one app Job Object with `KILL_ON_JOB_CLOSE`, so the watchers stop when the app ends, also on a crash. The job also has `SILENT_BREAKAWAY_OK`, so `agy` turns and `codex queue` calls are not in it and run on as they do today (see Risks).
- Stdout and stderr are always read, on threads, so a watcher never exits 0 on a full pipe. The app keeps lines that start with `cq` (the `cq:` and `cq watch` lines) and drops all others, in memory (last 50 per watcher) and in `%LOCALAPPDATA%\cq-tray\cq-tray.log` (rotated at 1 MB).
- **Stop**: attach to the child's console and send Ctrl+Break, so the watcher writes its exit line. After 70 s (a Codex call can take 60 s), end the process.
- **Single instance**: a named mutex `Local\cq-tray`. A second start shows the first window and exits.
- Files: `src/supervisor.rs` (new), `Cargo.toml` (`windows-sys` features).
- Tests: with `C:/Windows/System32/cmd.exe /c exit 9` and a long-running child as stand-ins for `cq`: exit codes come back, output is filtered, Stop ends the child, dropping the job ends the child. No test runs `cq watch`.
- Live check needed: a real Ctrl+Break stop writes a `watch-exits.log` line.

### S8. Wire the supervisor into the app

- At app start, after the change check passes: start every `autostart` entry without `--takeover` (decision 2).
- Buttons for owned rows: **Start**, **Stop**, **Restart now**, **Take over** (asks "Stop the other watcher for NAME?" first; runs with `--takeover`). A button is off while its action runs, so a double click starts nothing twice.
- After exit 7, the app watches `sleep/<name>` and starts the watcher again when it goes.
- **Quit** stops all owned watchers (decision 3) in parallel, shows "Stopping N watchers…", and ends after the last one stops or at 70 s.
- Files: `main.rs`, `supervisor.rs`.
- Tests: the glue is thin; `policy` and `supervisor` hold the tested parts.
- Live check needed: start, stop, take over and Quit with one test watcher on a test root.

### S9. Main window

- Layout from wireframe 2: a header with "cq watchers", the root path, cq-tray's version and the `cq` version; then banners; a toolbar; the table; the legend.
- Banners, top to bottom: PAUSE (only when the `PAUSE` file exists); config error (the first error line); config change waiting (**Review**); errors from S1.
- Toolbar: a filter (all, needs attention, owned, sessions) and **Start all auto-start**.
- Table columns: Name, Kind, Owner, State, Heartbeat, Mode, Last exit, Actions. A click on a row opens the detail (S10). The state column shows the colour of its role and the state word, so the meaning never rests on colour alone.
- Empty and error states: "Reading the queue root…" at first; no config: "No watchers config yet" with **Open config folder** (and **Import**, if Q3 is yes); no rows at all: "No watchers yet" and a link to `docs/WATCHERS.md`; root missing: "Queue root PATH not found. Run `cq init` or set `CQ_ROOT`."
- Colours from `cq::theme` for the theme set in Settings (S13).
- Files: `src/ui/list.rs` (new), `main.rs`.
- Tests: the filter and the sort are pure and get unit tests; the look needs a live owner check.

### S10. Detail panel

- Wireframe 3, as a right-hand panel in the main window (one window, no second viewport).
- Left: Kind, Owner, State (with "next try in …" for `backoff`), PID, Heartbeat, cq version (`outdated`), thread or conversation ID, Resume on or off. The command line, read-only, with **Copy**. Buttons as in S8, plus **Open log folder**.
- Right: "Last output", the kept `cq` lines.
- Below: "Recent exits" from S6: time (UTC), PID, exit, reason, and "App action" for exits that this run of the app saw.
- Supervised rows: "Run /cq-start in the session in FOLDER. The app cannot start inbox watchers." with **Copy folder**.
- Files: `src/ui/detail.rs` (new).
- Live check needed.

### S11. Tray icon and menu

- Icon colour: the worst state of any row, by the role table: `bad` over `warn` over `ok`; PAUSE as Q2 decides. Tooltip: "cq: 6 running, 1 failing".
- Menu (wireframe 1): a heading with the versions; counts ("6 running", "1 failing: NAME", "1 stale: NAME (inbox)") as disabled items; **Open watcher list**, **Restart failing watchers**, **Start all auto-start**, **Stop all owned watchers**; **Settings**; **Quit (stops owned watchers)**. The spike's **Test toast** moves to Settings.
- The menu text changes after each scan.
- Files: `src/ui/tray.rs` (new), `main.rs`.
- Tests: the count lines and the worst state are pure and get unit tests.

### S12. Toasts with cq-tray's own ID

- Register the AppUserModelID `cq.Tray` with the display name "cq" under `HKCU\Software\Classes\AppUserModelId`. If Windows ignores it for an unpackaged app, use a Start menu shortcut that carries the ID instead (issue #63 item 3).
- Toasts, each at most once per state change, and only after the 90 s resume grace: owned `failing`, `needs review`, `held elsewhere`; a supervised inbox watcher stale for `stale_after_s` ("lead: inbox watcher stopped … Run /cq-start in the Claude Code session in FOLDER"). A click opens the window on that row.
- Files: `src/notify.rs` (new).
- Tests: "once per state change" is pure and gets unit tests. The sender name needs a live owner check.

### S13. Settings

- A Settings panel (from the window and the tray menu): **Start at Windows logon** (an `HKCU\...\Run` value with the quoted, absolute app path); toast switches and the stale seconds; theme (`classic`, `amber`, `neon`); **Send test notification**; the config section from S4 (path, **Open folder**, the change list, **Accept**, **Revert**).
- App settings live in `%APPDATA%\cq-tray\settings.json`. That file names no programs, so it needs no change check.
- Start at logon can only be turned on while the config is accepted, as the design requires.
- Files: `src/settings.rs`, `src/ui/settings.rs` (new).
- Tests: reading and writing `settings.json`. The Run value needs a live owner check.

### S14. Docs and version (optional slice S14a before it: import)

- S14a, only if Q3 is yes: **Import** reads the script's `watchers.json` from the queue root once, maps `enabled` to `autostart`, skips `broker` entries with a note, and leaves a `cq` or `bin` that is not absolute for the owner to fill in. The result goes through the change check like any other change. Tests on temporary folders.
- S14: `tools/cq-tray/README.md`; a new `docs/TRAY.md` (config, states, what the app does on each exit); links from `docs/WATCHERS.md` and `docs/SETUP.md`; `docs/TESTING.md`; the status line and phase 0 notes in `tray-app.md`. cq-tray version 0.1.0. A tag and release wait for the owner's OK.

## 3. Risks

- **Double starts.** Two cq-tray processes, or a double click, would start a watcher twice. Guards: the single-instance mutex (S7) and buttons that are off while an action runs (S8). cq's own lock is the last guard: the second watcher exits 5 and shows `held elsewhere`.
- **Takeover.** The app takes over nothing by itself (decision 2). Only the **Take over** button adds `--takeover`, after a question. A watcher held elsewhere is never retried, so two programs cannot fight over a name.
- **Orphans on crash or Quit.** `KILL_ON_JOB_CLOSE` ends the owned watchers when the app ends, also on a crash. Such a kill writes no exit line; the next watcher for the name logs "previous watcher ended without logging". Without `SILENT_BREAKAWAY_OK` the job would also kill a running `agy` turn, which today runs on after its watcher stops (docs/COMMANDS.md, "Stopping"); a killed turn can leave a task claimed. S7 must check that the breakaway works.
- **Graceful stop on Windows.** Attaching to a child's console to send Ctrl+Break is the least proven part. If it fails, Stop falls back to ending the process, with the cost above. S7 has a live check for it.
- **Root mismatch.** If the configured `cq.exe` was built with another `CQ_DEFAULT_ROOT`, the app would show one root and the watchers would use another. Setting `CQ_ROOT` on each child (S7) prevents it.
- **Inherited session.** If the owner starts cq-tray from a Claude Code or Codex terminal, the children would inherit that session's variables and could be recorded as that session. S7 removes them.
- **A config that names executables.** The change check (S4) stops a changed path from running until Accept. It catches mistakes and careless agents, not a determined process: `%APPDATA%\cq-tray` is writable by any process of the owner. Paths are absolute and run without a shell; prompts and IDs never come from queue files.
- **Windows-only APIs.** The AppUserModelID registry route may not be enough for toasts from an unpackaged app; the shortcut route is the fallback (S12). The Run value must quote the path. Both write only under `HKCU`, so no admin rights are needed.
- **Non-Windows builds.** Pure modules build everywhere (S3); GUI, tray, toast, registry and process code stay under `cfg(windows)`, and the stub `main` stays. CI on Linux and macOS runs the pure tests. A `--workspace` build on Linux without GTK is still not checked.
- **Theme contrast.** cq-top's classic theme uses the terminal's named colours; the tray must pick fixed RGB values, and yellow on a light window reads badly (see Q1).

## 4. Live checks for the owner

Each on Windows 11, with a test queue root unless it says otherwise.

1. Window, list, detail panel, tray menu and icon colour look finished, in each theme.
2. Start, Stop, Restart now and Take over on one test Codex watcher; Stop writes a `watch-exits.log` line.
3. Quit stops the owned watchers; a killed cq-tray (Task Manager) leaves no watcher running.
4. A changed `bin` path starts nothing until Accept.
5. Toasts show "cq" as the sender; a click opens the right row.
6. Start at logon: after a sign-out and sign-in, the app starts and starts the auto-start watchers.
7. Finally, on the live root: the status list matches `cq status`.

## 5. Questions for the owner

**Q1. Window colours and light or dark.** cq-top's themes are terminal themes: amber and neon have dark backgrounds, classic uses the terminal's own colours.

- (a) Classic follows the Windows light or dark setting, with the same hues as cq-top but darker variants on light (for example dark yellow, not yellow). Amber and neon always use their own dark background. Default classic. **Recommended.**
- (b) Always dark, in each theme, exactly as in the terminal. Simpler, but the window ignores the Windows setting.
- (c) Use the light and dark palette of cq-top's HTML report (`theme_css` in `tools/cq-top/src/html.rs`) for the window, and the terminal themes only in cq-top. Best contrast, but a third palette, not cq-top's themes.

**Q2. Colour meaning where the wireframes and cq-top differ.** The wireframes show `stale` amber, `asleep` grey and PAUSE grey. cq-top shows `STALE` red, `asleep` cyan (`info`) and `PAUSED` red.

- (a) Use cq-top's meanings in both tools, from the one table in `cq::theme`. **Recommended:** the same state looks the same everywhere.
- (b) Use the wireframes' meanings in both tools. This changes cq-top's look.
- (c) Each tool keeps its own meanings. Two tables to keep in step.

**Q3. Import from the script's `watchers.json` in phase 1?** The add form is phase 2, so without import the owner writes the new config by hand.

- (a) Yes, slice S14a: a one-time import that goes through the change check. **Recommended.**
- (b) No. The docs give an example file to copy.

**Q4. How long Quit may wait.** A clean stop lets each watcher write its exit line, but a Codex watcher can take up to 60 s.

- (a) Clean stop in parallel, end any watcher still running at 70 s, and show progress. **Recommended.**
- (b) End all owned watchers at once. Quit is instant, but no exit lines are written.

## 6. Estimated size

- 15 slices (S1 to S14, plus S14a if Q3 is yes). About 3,000 to 4,000 lines of Rust with tests; S7 to S10 are the largest.
- About 2 weeks, the top of the design's "1 to 2 weeks", because the finished window and the shared themes add to the phase 1 row.
- Largest unknowns: the Ctrl+Break stop (S7) and the toast ID registration (S12).
