# Tray app phase 1: implementation plan

Status: plan for [issue #63](https://github.com/niklasrichardson/session-queue/issues/63), 16 Dec 2026, revised after the plan review. Built on `feat/tray-app` (draft PR #145) before that PR is merged. Design: [`tray-app.md`](tray-app.md). Window layout: [`tray-app-wireframes.html`](tray-app-wireframes.html). This plan does not change an owner decision in the design.

> **Changed 31 Dec 2026** ([#159](https://github.com/niklasrichardson/session-queue/issues/159)): the app's files are now in `.cq` in the home folder, as TOML: `watchers.toml` (`version = 1`), `tray.toml` (was `settings.json`), and `state/tray/` for `accepted.toml`, the kept copies and the log. `CQ_CONFIG_DIR` replaces `CQ_TRAY_DIR`. Where this page names `%APPDATA%\cq-tray`, `watchers.json` version 2, `accepted.json`, `settings.json` or `CQ_TRAY_DIR`, read the new names. Current behaviour: [cq-tray](../TRAY.md).

## 1. Goal and scope

Goal: the owner starts cq-tray once (or at logon), and it keeps the Codex and Antigravity CLI watchers running, shows every watcher's state in a window that looks finished, and notifies when one fails or goes stale.

**In phase 1** (the "1 MVP" row of the phase table, plus the window from the wireframes):

- Read `watchers.json` (version 2) from the app folder. Own `--to-codex` and `--to-agy` watchers: start, stop, restart, take over (button only).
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
| Codex app-server helper, and "Resume needs app-server" in the detail | Phase 2 | Decision 4 |
| "Check not taken", "message waiting" and "PAUSE over an hour" toasts | Phase 2 | Not in the phase 1 row |
| **Restart outdated** button | Phase 2 | Not in the phase 1 row; the detail shows `outdated` |
| Toast action buttons (**Restart now**, **Copy folder**) | Phase 2 | They need a COM activator; in phase 1 a click opens the window |
| "Leave owned watchers running when the app quits" (wireframe 5) | Dropped | Conflicts with decision 3 |
| PAUSE, sleep and wake buttons; any queue write | Phase 3 | Decision 5 |
| macOS and Linux | Phase 3 | Phase table |

**App folder.** `%APPDATA%\cq-tray` holds `watchers.json`, `accepted.json` and `settings.json`; `%LOCALAPPDATA%\cq-tray` holds the log. `CQ_TRAY_DIR` replaces both with one folder, for tests and live checks on a test root. The single-instance mutex name includes a hash of that folder, so a test instance never clashes with the live tray.

## 2. Slices in build order

Each slice is one commit and one review. "Unit tests" means tests on a temporary queue root or temporary folder, never the live root. After each slice, the four repo checks pass, plus `cargo clippy -p cq-tray --all-targets -- -D warnings` and `cargo test -p cq-tray`.

### S1. Phase 0 follow-ups and a safe root for tests

- Partial members listing (issue #63 item 1): add `cq::members::members_checked`, which returns the records and the count of entries it could not read. The window shows "N member records could not be read", not a shorter list that looks complete.
- Crashed scan thread (item 2): the app sees the closed channel, shows "The status reader stopped: …" and starts a new scan thread, at most once per minute.
- Refresh every 2 s, as the design says (the spike uses 5 s).
- Make a public `Root` constructor for a given path (today `Root::at` is `pub(crate)` and test only, `src/root.rs:93`). The scan and later the model take `&Root`, so tests never fall back to the live root through `Root::open`.
- Files: `src/members.rs`, `src/root.rs`, `tools/cq-tray/src/rows.rs`, `main.rs`.
- Tests: an unreadable record (a folder with a record's name) gives a count of 1; a scan function that panics in a test build gives the error. The rows tests move to the new constructor and stop setting `CQ_ROOT`.
- Done when: both follow-ups show an error in the window, and `cq` output is unchanged.

### S2. Shared colour roles (`cq::theme`)

- Move the colour roles of cq-top's `THEMES` (`tools/cq-top/src/draw.rs`) into a new `cq::theme` module with no new dependencies: per theme, `text`, `dim`, `accent`, `ok`, `warn`, `bad`, `info`, `alt`, `codex`, `hot`, `head` and `bg`. A colour is a terminal colour (`Named`, `Indexed`), `Rgb`, or "terminal default", plus bold, underline, italic and inverse flags.
- Add one table of data kinds to roles, used by both tools. It follows cq-top today: `running` to `ok`; `asleep` to `info`; `stale`, `failing`, `needs review`, `held elsewhere` and `PAUSE` to `bad`; `backoff`, `overdue` and `starting` to `warn`; `stopped` by the owner to `dim`. See Q2.
- cq-top converts roles to `ratatui::Style`; borders, bar glyphs and gauges stay in cq-top.
- Files: `src/theme.rs` (new), `src/lib.rs`, `tools/cq-top/src/draw.rs`.
- Tests: for each theme, every converted `Style` equals the literal it replaces (the old table stays in the test).
- Done when: cq-top takes every colour from `cq::theme`, and a live look at the three themes shows no change.

### S3. Crate layout, app folder and config

- Split cq-tray so that its pure modules (`config`, `check`, `policy`, `model`) build and test on every platform; the GUI, tray, registry and process code stay Windows only. CI then runs the pure tests on Linux and macOS too.
- The app folder and `CQ_TRAY_DIR` (section 1).
- `config.rs`: read and check `watchers.json` version 2. Rules: `version` is 2; unknown fields are an error (as in `start-watchers.ps1`); `cq` and every entry's `bin` are **required**, absolute, and exist; names valid by `cq::names`; no name twice; `mode` is `codex` or `agy`; broker and dispatch entries are rejected for phase 1; `restart` is `never`, `on-failure` or `always`; `prompt` is a non-empty fixed string; `cwd` per Q6 (a): required for `agy`, optional for `codex` (default: the app folder), an existing folder. `cq`, `bin` and `cwd` must be on a local drive letter: network and device paths are refused. An optional field set to `null` counts as left out, as in `start-watchers.ps1`. A leading byte order mark is accepted. The app folder must be outside the queue root.
- `args()` builds the `cq watch` argument list as separate arguments, never a shell line. It always passes `--codex-bin` or `--agy-bin`, so `cq` never looks up `codex` or `agy` on `PATH` (docs/COMMANDS.md, "The executable"). `--takeover` is never part of it; S8 adds it for one start only.
- Files: `tools/cq-tray/Cargo.toml`, `src/config.rs` (new), `main.rs`, `.github/workflows/ci.yml` if needed.
- Tests: each rule, including a missing `bin`; a missing file is "no config", not an error; `args()` for each mode.
- Done when: a bad config gives one line that names the field, and the Linux CI job runs the config tests.

### S4. Config change check and the Review panel

- `check.rs`: the app keeps an accepted copy, `accepted.json`, and its SHA-256. If `watchers.json` differs, the app starts nothing from the change. It lists added, removed and changed entries, with executable paths and `cwd` in full.
- **Accept** copies the file to `accepted.json`, if its hash still matches the one shown. **Revert** first saves the current file as `watchers.rejected-YYYYMMDDTHHMMSSZ.json` (one per revert), then writes `accepted.json` back, so a hand edit is never lost.
- The first run with a config is a change too: nothing starts until the owner accepts it once.
- A minimal **Review** panel in the window, opened from a banner, shows the list with **Accept** and **Revert**. The rest of Settings stays in S13. So from S8 on, live checks can accept a config.
- Files: `src/check.rs`, `src/ui/review.rs` (new).
- Tests: no copy, same file, a changed `bin`, an added and a removed entry, a file changed between the check and Accept, Revert keeps the rejected file.
- Done when: a changed executable path never starts without Accept.

### S5. Restart policy

`policy.rs`: a pure state machine per owned watcher, with a fake clock in tests.

- **Inputs:** an exit (code, the last `cq:` line, run time); the restart setting; the sleep flag; "stop requested"; "session ending" (Q7); the time.
- **Outputs:** the new state and the next action: start now, start at T, wait for `sleep/<name>` to go, or none.
- **Exit table** (from the design, plus what Windows really returns):

| Exit | Action |
| --- | --- |
| 0 | Restart at once, but not sooner than 30 s after the last start; two 0 exits within 60 s of start count as a failure |
| 5 | `held elsewhere`, no retry |
| 7 | `asleep`; start again when `sleep/<name>` goes |
| 9 | Backoff |
| 11 | Backoff; stop on "another conversation" in the `cq:` line |
| 64, 70 | Stop; show the `cq:` line |
| Any other code | Backoff. This covers 1 (ended by `--takeover`, which `start-watchers.ps1` always uses, or by Task Manager), `0xC000013A` (Ctrl+Break not caught) and 101 (panic). After a takeover by another program, the next start exits 5: `held elsewhere`. |

- **Backoff:** 5 s, 30 s, 2 min, 10 min, then every 30 min; reset after 10 min running; `failing` after 3 failures in a row. What `failing` does next is Q5.
- **Stop requested** cancels a pending start (in backoff, or waiting for `sleep/<name>`), also when no process runs. An exit after it is `stopped`, with no restart.
- **`may_start(entry, check, policy)`**: a pure function that says if an entry may start now. An entry may start only if it is in the parsed accepted copy, exactly; the copy's hash matches the file on disk, or the file on disk passes the config check and leaves the entry and the `cq` path unchanged, or the file on disk is gone or fails the config check (a half-saved edit: nothing unreviewed can run); no process of it runs; and the session is not ending. Only a parsed, changed or removed entry blocks its own start. It does not check backoff times: an automatic start also needs `Start` from the policy (S5 review, 16 Dec 2026).
- From the S5 review: a `starting` state between `Start` and `started` or `start_failed`, so no second `Start` is handed out; **Stop** while starting stops the process once it starts; a failed spawn (`start_failed`) counts as a failure; a retry pending when `sleep/<name>` appears keeps its time; after exit 7 the watcher starts again only after a scan after the exit saw `sleep/<name>`, or 5 s after the exit; `restart` set to `never` cancels a pending retry; `session_resumed` undoes `session_ending` after a cancelled shutdown.
- Time asleep and time the PC is suspended do not count toward the 4 h of failing (S12 review, 18 Dec 2026).
- Known limit: a run across a suspend of 10 min or more counts as a long run and forgets the failures.
- Files: `src/policy.rs` (new).
- Tests: one per exit row, including 1, 101 and an unknown code; the 0 floor; backoff steps and reset; `restart: never` and `always`; stop during backoff and during asleep; `may_start` for a changed, removed and unchanged entry.
- Done when: every row and input has a test.

### S6. Row model

- `model.rs`, given `&Root`: one row per name in the accepted config or in `members/`. Owner: `app` (in the config), `session` (member mode `inbox`, `monitor` or `agy-session`), or `other` (a `codex` or `agy` name not in the config, for example one run by `start-watchers.ps1`). `other` rows are status only.
- State: owned rows from `policy`; other rows from `cq::status::read`, plus `stale` when the state is `stopped`, the heartbeat is over 90 s old and a member record exists.
- The model records when a row goes from `running` to `stale` in this run. Only such rows can toast (S12). A row already stale at the first scan shows as stale, but never toasts, so 21 old names do not toast at logon.
- PC sleep: if the wall clock jumps more than 30 s past the expected scan time, nothing turns stale for 90 s.
- Each row carries kind, heartbeat age, mode, PID, version and `outdated`, the last exit, and its folder (line 3 of the member record).
- Exits: lines for the name from `watch-exits.log` and `.old` through `cq::exitlog::read_all`, newest first, at most 20.
- Cache: the exit log and the member records are read again only when their size or modification time changes, so a 2 s scan does not read up to 2 MiB each time.
- Files: `src/model.rs` (new), replaces most of `rows.rs`.
- Tests: each owner and state, the stale rule, "stale at first scan" against "went stale", the resume grace, exits for one name, the cache.

### S7. Process supervisor (Windows)

- **Spawn through the library.** Add a public `cq::platform` function for a supervised watcher. It reuses `agent_windows::spawn` (`src/platform.rs:862`): created suspended, assigned to its own Job Object with `KILL_ON_JOB_CLOSE`, then resumed. A new option adds `JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK`, so `agy` turns and `codex queue` calls are not in the job, and run on as they do today. Because the process starts suspended, a crash between spawn and assign cannot orphan it.
- **Command:** the absolute `cq` path and `args()`; `CQ_ROOT` set to the root the app reads; the session variables removed with `cq::members::remove_session_vars`, plus `CLAUDE_CODE_MESSAGING_SOCKET` and `CLAUDE_CODE_MESSAGING_TOKEN`; the working folder as Q6 decides. `agy` turns inherit it (`src/agy.rs:195`), and the member record stores it (`src/members.rs:149`).
- **Output:** stdout and stderr are always read on threads, so a watcher never exits 0 on a full pipe. The app keeps lines that start with `cq` and drops all others: the last 50 per watcher in memory, and in `cq-tray.log` (rotated at 1 MB).
- **Stop:** a helper process, `cq-tray --send-break PID`, attaches to the watcher's console, sends Ctrl+Break to that process group (never group 0, which would also signal cq-tray), and exits. The app runs one helper at a time. If it fails, or the watcher still runs after 70 s (a Codex call can take 60 s), the app ends the job.
- **Single instance:** a named mutex `Local\cq-tray-<folder hash>`. A second start shows the first window and exits.
- Files: `src/platform.rs`, `tools/cq-tray/src/supervisor.rs` (new), `main.rs`.
- Tests: with `C:/Windows/System32/cmd.exe /c exit 9` and a long-running child as stand-ins for `cq`: exit codes come back; output is filtered; dropping the job ends the child. Under `cargo test` the console attach fails, so the Stop test asserts that the kill fallback ended the child, and says so. No test runs `cq watch`.
- Live check needed: a Ctrl+Break stop writes a `watch-exits.log` line, and an `agy` turn outlives a killed watcher.

### S8. Wire the supervisor into the app

- Every start, including backoff restarts, uses the parsed accepted copy and `may_start` (S5). The file on disk is never used to start a watcher. A half-saved `watchers.json` that fails the config check blocks no accepted entry; a parsed change blocks only the entries it changes or removes. The app checks `may_start` before it asks the policy (`tick` or a button), then reports `started` or `start_failed`. If `started` returns true (Stop was pressed while starting), the app stops the watcher at once. Call `session_ending` on `WM_ENDSESSION` with `wParam` TRUE, and `session_resumed` if the shutdown is cancelled. The copy comes from `check::check`: `Check::Accepted(config)`, or `Change::accepted` while a change waits (`None` if there is no copy or it fails the config check). `check::accept` returns the config it accepted.
- At app start, after the change check: start every `autostart` entry without `--takeover` (decision 2).
- **Accept** restarts entries that changed, starts new `autostart` entries and stops removed ones.
- Buttons for owned rows: **Start**, **Stop**, **Restart now**, **Take over**. Take over asks "Stop the other watcher for NAME?" first. It adds `--takeover` to that one start only; an automatic restart never uses it. A button is off while its action runs.
- **Quit** stops all owned watchers (decision 3) as Q4 decides. At sign-out or shutdown, the app acts as Q7 decides.
- Load the config off the UI thread, as the scan does, so a slow or missing drive never blocks the app's start. (Up to S3 the window reads it once at start, on the UI thread.)
- Files: `main.rs`, `supervisor.rs`. The decisions live in `policy` (tested); this slice is glue.
- From the S6 review (16 Dec 2026): pass the accepted config's names as `extra` to `model::Files::read`, and the policy states as `owned` to `Model::update`; `main.rs` passes neither yet. Later, if scans are slow: `cq::status::read_live` calls `members::mode_of_name` for each name (about N×N small reads per scan); add a variant that takes the known mode, so the member cache covers it.
- From the S7 review (16 Dec 2026): if the single-instance mutex or event fails, show or log the error (the app then runs unguarded; a second app's watchers exit 5). Quit's 70 s limit counts from the Quit, not per helper: a hung helper holds the one-helper lock for up to 10 s. `Running::has_exited()` can be true up to 1 s before the exit `Event` arrives.
- From the S8 review (16 Dec 2026), for the live sign-out check: does Windows end the console watchers before or after cq-tray gets `WM_ENDSESSION` with `wParam` TRUE? If before, their exits may count as failures, and a backoff restart could fire during sign-out. Settle this at a live sign-out check (live check 6).
- Live check needed: start, stop, take over and Quit with one test watcher, `CQ_TRAY_DIR` and a test root.

### S9. Main window

- From the S2 review (16 Dec 2026): add `Color` to RGB in `cq::theme` by moving cq-top's ANSI and 256-colour table (`tools/cq-top/src/screens.rs:163-181`) there, so the tools cannot drift. Resolve `Default` from the window's light or dark colours, and handle `inverse` on `Default`/`Default` (classic `head`). Keep a light classic palette out of `PALETTES` (cq-top pairs it by index with `THEMES`): use a separate `CLASSIC_LIGHT` or `Palette::resolve(dark)`. A watcher with no heartbeat uses `Role::Dim` directly (`Kind` has no `off`).

- Layout from wireframe 2: a header with "cq watchers", the root path, and the cq-tray and `cq` versions; banners; a toolbar; the table; the legend.
- Banners, top to bottom: PAUSE (only when the `PAUSE` file exists); config error (its first line); config change waiting (**Review**, from S4); errors from S1.
- Toolbar: a filter (all, needs attention, owned, sessions) and **Start all auto-start**.
- Table: Name, Kind, Owner, State, Heartbeat, Mode, Last exit, Actions. A click on a row opens the detail. The state shows its role's colour and its word, so meaning never rests on colour alone.
- Empty and error states: "Reading the queue root…"; no config: "No watchers config yet" with **Open config folder** (and **Import**, if Q3 is yes); no rows: "No watchers yet" and a link to `docs/WATCHERS.md`; root missing: "Queue root PATH not found. Run `cq init` or set `CQ_ROOT`."
- Colours: the classic theme until S13 adds the theme setting.
- Files: `src/ui/list.rs` (new), `main.rs`.
- Tests: the filter and the sort are pure and get unit tests; the look needs a live check.

### S10. Detail panel

- Wireframe 3, as a right-hand panel in the main window (one window, no second viewport).
- Left: Kind, Owner, State (with "next try in …" for `backoff`), PID, Heartbeat, cq version (`outdated`), thread or conversation ID, Resume on or off, working folder. The command line, read-only, with **Copy**. Buttons as in S8, plus **Open log folder**.
- Right: "Last output", the kept `cq` lines. Below: "Recent exits" from S6 (time UTC, PID, exit, reason, and "App action" for exits this run saw).
- Supervised rows: "Run /cq-start in the session in FOLDER. The app cannot start inbox watchers." with **Copy folder**.
- Files: `src/ui/detail.rs` (new). Live check needed.

### S11. Tray icon and menu

- Icon colour: the worst state of any row, by the role table: `bad` over `warn` over `ok`; PAUSE as Q2 decides. Tooltip: "cq: 6 running, 1 failing". From the S2 review: a role's `fg` is not a solid colour in amber (`bad.fg` is the near-black background; `ok` and `warn` share `fg` and differ only by bold). Add a solid-colour accessor (`bg` when set, else `fg`) and give the icon a way to tell `ok` from `warn` in amber.
- Menu (wireframe 1): a heading with the versions; counts ("6 running", "1 failing: NAME", "1 stale: NAME (inbox)") as disabled items; **Open watcher list**, **Restart failing watchers**, **Start all auto-start**, **Stop all owned watchers**; **Settings** (disabled until S13); **Quit (stops owned watchers)**. The spike's **Test toast** moves to Settings. The text changes after each scan.
- Files: `src/ui/tray.rs` (new), `main.rs`.
- From the S6 review (16 Dec 2026): the model updates only when the UI's `logic` runs. Check live that the 2 s repaint timer fires while the window is hidden. If not, drive the scan and the model update from the scan thread (or a repaint request from it); else every **Open** starts a 90 s resume grace, and no toast fires while the window is hidden. Applies to S12 too.
- Tests: the count lines and the worst state are pure and get unit tests.
- Live checks from the S11 review (18 Dec 2026), not worked around yet: whether a menu item that is turned off at run time looks grey (muda's `set_enabled(false)` uses `MF_DISABLED` without `MF_GRAYED`); whether `logic` runs while the tray menu is open; whether logic runs during a modal loop (tray menu held open, window drag) longer than 32 s; if not, each one logs a false suspend.

### S12. Toasts with cq-tray's own ID

- Register the AppUserModelID `cq.Tray` with the display name "cq" under `HKCU\Software\Classes\AppUserModelId`. If Windows ignores it for an unpackaged app, use a Start menu shortcut that carries the ID (issue #63 item 3).
- Toasts, each at most once per state change, and not in the 90 s resume grace: owned `failing`, `needs review`, `held elsewhere`; a supervised inbox watcher that this run saw go from running to stale for `stale_after_s` (S6). A click opens the window on that row.
- Files: `src/notify.rs` (new).
- From the S6 review (16 Dec 2026): `went_stale` is also set on `other` rows (`codex`, `agy`); toast only for supervised session inbox rows, as above. Open questions for the owner at the S12 live check: (a) a name that was asleep, is woken and never restarts turns stale with no toast; (b) a name missing from one scan (an unreadable record) loses what the model saw, so it can miss a toast, never give a false one; (c) from the S14 review (22 Dec 2026): stale toasts for session rows in inbox mode only, as built, or for all session rows. Decided (owner, 25 Dec 2026): (c) inbox mode only, as built; (a) and (b) stay open.
- Tests: "once per state change" and "only after running" are pure. The sender name needs a live check.

### S13. Settings

- The Settings panel (window and tray menu): **Start at Windows logon** (an `HKCU\...\Run` value with the quoted, absolute app path); toast switches and the stale seconds; theme (`classic`, `amber`, `neon`); **Send test notification**; the Review panel from S4 with the config path and **Open folder**.
- `settings.json` names no programs, so it needs no change check.
- Start at logon can only be turned on while the config is accepted.
- Files: `src/settings.rs`, `src/ui/settings.rs` (new).
- Tests: reading and writing `settings.json`. The Run value needs a live check.
- From the S11 review: choose the icon colours by the taskbar (system) theme, not the window's light or dark mode.
- As built (18 Dec 2026): Start at logon also stays off while `CQ_TRAY_DIR` is set, because at logon the app would use another app folder. `stale_after_s` defaults to 90 (the S6 value; the wireframe shows 180) and takes 90 to 86400. Unknown fields in `settings.json` are kept, not refused: the file names no program. Amber's and neon's `dim` are cq-top's colours, at 3:1 or more on their own background (amber 4.2:1), not 4.5:1. Review fixes (18 Dec 2026): on a light taskbar the icon uses classic's light colours in every theme, because amber's and neon's bright colours reach only about 1.2:1 to 1.7:1 there; every icon colour has 3:1 or more on both taskbars. A bad hand edit keeps the last good settings while the app runs, with the banner; the defaults apply only if the file was never good. Start at logon can always be turned off, also when the Run value cannot be read, and a `REG_EXPAND_SZ` Run value counts as another program's. If `CQ_ROOT` is set, the panel notes that a start at logon uses it only if it is set for the Windows user; it does not block.

### S14a (only if Q3 is yes). Import

- **Import** reads the script's `watchers.json` from the queue root once. It maps `enabled` to `autostart`, skips broker entries with a note, and leaves a missing, relative or `PATH` `cq` or `bin` empty for the owner to fill in. The result goes through the change check. Tests on temporary folders.
- As built (22 Dec 2026): `src/import.rs` (pure) and the **Import** button in Settings (beside **Review** and **Open folder**) and in the "no config" state; the wireframes do not place it. Choices the plan leaves open:
  - It reads only `watchers.json` in the app's queue root, not `-Config` or `CQ_WATCHERS`.
  - An empty path is written as `""`, so the owner sees where to fill it in. The window lists the fields to fill in and says the config check fails, so nothing can be accepted, until they are. An absolute path is kept as it is, even if it does not exist; the config check then reports it.
  - An `agy` entry gets `"cwd": ""` to fill in, because version 2 requires `cwd` for `agy` (Q6) and the script has none. `enabled` is written as `autostart` in every entry, also when it was left out (true). `restart` and `codex_resume` are left out (their defaults).
  - Unknown fields, and broker fields without `"broker": true`, are dropped with a note. A disabled broker entry is skipped too. `name`, `mode`, `id` and `prompt` are copied as they are; the config check then checks them, including a name used twice (the script allows that for a disabled entry).
  - Errors that stop the import, each one line: a missing file, a file over 1 MB, bad JSON (with a hint to remove comments if it seems to have `//` or `/* */`, which PowerShell 7 accepts; the JSON error stays first, because a broken string can make a `//` look like a comment), not an object, `watchers` missing or not a list, an entry that is not an object, `enabled` or `broker` that is not true or false, two field names that differ only in case (as PowerShell 7 refuses), and a file with `version` (already version 2).
  - Field names are matched without case, as PowerShell does (`"Enabled": false` is read). The file may be UTF-8, with or without a byte order mark, or UTF-16 with a byte order mark (Windows PowerShell 5.1's `Out-File`); UTF-16 without one (a NUL in the first 16 bytes) and other bytes give "save the file as UTF-8".
  - The window keeps the import report (fields to fill in, the kept file, notes) apart from the Accept and Revert result, in the banner area and in the Review panel, until **Accept**, **Revert**, the next import, or a check that finds no change waiting (accepted, or no config). **Review** clears a failed import's report. "Until then the config check fails ..." shows only while the file still fails the config check. It lists 8 fields and 8 notes at most, then "and N more"; a value quoted in a note is cut to 60 characters. A written import closes an open Review panel, and **Review** drops a pending **Replace** confirm.
  - An existing `watchers.json` is replaced only after **Replace** in a confirm; the old file is kept as `watchers.before-import-YYYYMMDDTHHMMSSZ.json` (UTC; `-2` and so on for a second import in one second). Import reads and writes on the window's thread, like **Accept** and **Revert**.

### S14. Docs and version

- `tools/cq-tray/README.md`; a new `docs/TRAY.md` (config, states, the exit table, `CQ_TRAY_DIR`, and how to remove the Run value and the `AppUserModelId` key); links from `docs/WATCHERS.md` and `docs/SETUP.md`; `SECURITY.md` (the config runs programs); `docs/DESIGN.md`; `docs/TESTING.md`; the status line in `tray-app.md`. If Q2 is (a): the grey PAUSE icon in `tray-app.md` ("PAUSE" bullet) and the wireframe legend.
- cq-tray version 0.1.0. A tag and release wait for the owner's OK.
- As built (22 Dec 2026): `docs/TRAY.md` describes the app as built, and `tools/cq-tray/README.md` is now short (build, run, `CQ_TRAY_DIR`). The version shows in the window's header and the tray menu's heading. TESTING.md has entries for S10 to S13; none of them is checked live yet.

## 3. Risks

- **Double starts.** Guards: the single-instance mutex (S7), buttons that are off while an action runs (S8), and cq's own lock (the second watcher exits 5: `held elsewhere`).
- **Takeover.** The app takes over nothing by itself (decision 2). Only the **Take over** button adds `--takeover`, for one start. A watcher held elsewhere is never retried.
- **Orphans on crash or Quit.** Each watcher's job has `KILL_ON_JOB_CLOSE`, and it starts suspended until assigned, so the watchers end with the app, also on a crash. Such a kill writes no exit line; the next watcher logs "previous watcher ended without logging". The breakaway flag keeps `agy` turns out of the job: without it a running turn would die with the app and could leave a task claimed. S7 checks it live.
- **Graceful stop.** Ctrl+Break through a helper process is the least proven part. If it fails, Stop falls back to the kill, with the cost above.
- **Root mismatch and inherited session.** `CQ_ROOT` on each child keeps one root; removing the session variables stops a child from being recorded as the terminal session that started cq-tray.
- **A config that names executables.** Starts come only from the accepted copy (S8). A changed path waits for Accept (S4). This catches mistakes and careless agents, not a determined process: the app folder is writable by any process of the owner. Paths are absolute, `bin` is always passed, and nothing runs through a shell.
- **Retry cost.** Each `agy` restart can run up to 4 turns before exit 11. An out-of-quota conversation would spend turns every 30 min (Q5).
- **Windows-only APIs.** The AppUserModelID registry route may not work for an unpackaged app (S12 fallback). The Run value must quote the path. Both write only under `HKCU`; no admin rights.
- **Non-Windows builds.** Pure modules build everywhere (S3); the GUI, tray, toast, registry and process code stay under `cfg(windows)`, with the stub `main`. A `--workspace` build on Linux without GTK is still not checked.
- **Theme contrast.** cq-top's classic theme has no text or background colour of its own (`draw.rs:49-50`), so the window must pick them; yellow on a light window reads badly (Q1).

## 4. Live checks for the owner

On Windows 11, with `CQ_CONFIG_DIR` and a test queue root unless it says otherwise.

1. Window, list, detail, tray menu and icon colour look finished, in each theme.
2. Accept a config; Start, Stop, Restart now and Take over on one test Codex watcher; Stop writes a `watch-exits.log` line.
3. Quit stops the owned watchers; ending cq-tray in Task Manager leaves no watcher running, and an `agy` turn in progress runs on.
4. A changed `bin` path starts nothing until Accept; Revert keeps a `state/tray/watchers.rejected-*.toml` file.
5. Toasts show "cq" as the sender; a click opens the right row; no stale toasts right after start.
6. Start at logon (the real settings folder, `~/.cq`): after sign-out and sign-in, the app starts the auto-start watchers.
7. Finally, on the live root: the status list matches `cq status`.

## 5. Questions for the owner

**Decided by the owner, 16 Dec 2026: option (a) for all seven questions (Q1 to Q7).** Where a slice says "as Qn decides", it means option (a) below. S14a (import) is in phase 1.

**Q1. Window colours, light or dark.** Amber and neon have dark backgrounds; classic has no text or background colour, so the window must pick them anyway.

- (a) Classic follows the Windows light or dark setting, with cq-top's hues, darker on light (for example dark yellow, not yellow). Amber and neon always use their own dark background. Default classic. **Recommended.**
- (b) Always dark, in each theme. Simpler, but ignores the Windows setting.
- (c) The light and dark palette of cq-top's HTML report (`theme_css` in `tools/cq-top/src/html.rs`) for the window. Best contrast, but not cq-top's themes.

**Q2. Colour meaning where the wireframes and cq-top differ.** The wireframes show `stale` amber, `asleep` grey and PAUSE grey. cq-top shows `STALE` red, `asleep` cyan (`info`) and `PAUSED` red. In the amber theme, `bad` is inverse video, not a hue, so the window shows it as a filled tag.

- (a) cq-top's meanings in both tools, from one table in `cq::theme`. **Recommended:** a state looks the same everywhere. This changes the grey PAUSE icon in `tray-app.md` and the wireframe legend (S14).
- (b) The wireframes' meanings in both tools. This changes cq-top's look.
- (c) Each tool keeps its own. Two tables to keep in step.

**Q3. Import from the script's `watchers.json` in phase 1?** The add form is phase 2.

- (a) Yes (S14a), with `bin` required (S3): a missing or relative path stays empty for the owner to fill in, then the change check. **Recommended.**
- (b) No. The docs give an example file to copy.

**Q4. How long Quit may wait.**

- (a) Clean stop in parallel; end any watcher still running at 70 s; show progress. **Recommended:** each watcher writes its exit line.
- (b) End all owned watchers at once. Quit is instant, but no exit lines.

**Q5. What `failing` does.** The design retries every 30 min for ever. An out-of-quota `agy` conversation would then get up to 4 turns every 30 min.

- (a) Retry every 30 min for 4 hours, then stop until **Restart now**; one toast at `failing`, one when it stops. **Recommended:** survives a night-long outage, but stops spending turns.
- (b) `failing` stops restarts at once, until **Restart now**.
- (c) Retry every 30 min for ever, as the design says.

**Q6. Working folder of each watcher.** `agy` turns run in it, and the member record stores it.

- (a) A `cwd` field: required for `agy` entries (the conversation's project folder), optional for `codex` (default: the app folder). **Recommended.**
- (b) One fixed folder for every watcher: the app folder.
- (c) The app's own folder. At logon that is not under the owner's control.

**Q7. Sign-out and shutdown.** Windows then ends the watchers.

- (a) On the end-session message, the app stops restarts, lets the watchers exit, and counts none of these exits as failures or toasts. **Recommended.**
- (b) Treat them as normal exits. Backoff and toasts may fire while Windows shuts down.

## 6. Estimated size

- 15 slices (S1 to S14, plus S14a if Q3 is yes). About 3,500 to 4,500 lines of Rust with tests; S5, S7 and S8 to S10 are the largest.
- About 2 weeks, the top of the design's "1 to 2 weeks", because of the finished window and the shared themes.
- Largest unknowns: the Ctrl+Break stop and the job breakaway (S7), and the toast ID registration (S12).
