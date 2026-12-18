# cq-tray

The cq tray app (issue #63, design in [docs/design/tray-app.md](../../docs/design/tray-app.md), phase 1 plan in [docs/design/tray-app-phase1.md](../../docs/design/tray-app-phase1.md)). Windows only. Phase 1 is being built; this is not a release.

It shows a tray icon with **Open**, **Test toast** and **Quit (stops owned watchers)**, and a main window that lists the watchers of the accepted config and the names in the queue root with their state (see [Main window](#main-window)). It starts, stops and restarts the watchers of the accepted config (see [Owned watchers](#owned-watchers)). It reads the queue root (`CQ_ROOT`, or cq's default) and writes nothing there. It writes in the app folder when you accept or revert a config change, and its log.

One app runs per app folder. A second start shows the first one's window and exits. If the single-instance guard cannot be made, the app runs anyway and says so in the window and the log.

```bash
cargo run -p cq-tray
```

Closing the window hides it; the app keeps running in the tray until **Quit**.

## Layout

- `src/lib.rs`: the pure modules, with no window, tray or process code. They build and test on every platform, so CI runs their tests on Linux and macOS too. `supervisor.rs` is in the library too: its process code is Windows only; its command, line filter and log build everywhere.
- `src/list.rs`: the main window's rules (filter, order, cell words, colour roles, empty states), pure and tested; `ui/list.rs` only draws them.
- `src/main.rs`, `scan.rs`, `session.rs`, `ui/`: the app, Windows only. Other platforms build a stub `main`. `main.rs` only carries out what `owned.rs` decides.

## App folder

`%APPDATA%\cq-tray` holds `watchers.json`, `accepted.json` and the `watchers.rejected-*.json` files; `%LOCALAPPDATA%\cq-tray` holds the log, `cq-tray.log`. `CQ_TRAY_DIR`, an absolute path, replaces both with one folder. Use it for tests and live checks, so the real app folder stays untouched.

## Config

`watchers.json` version 2 lists the watchers that the app owns. The app reads it on a thread of its own (so a slow drive never blocks the window): at start, each time the window opens, and when the file's size or time changes (checked every 2 s). The window shows one line: how many watchers it lists, "No watchers config yet", the first error, or a banner when a change waits (see [Change check](#change-check)). Watchers start only from the accepted copy.

```json
{
  "version": 2,
  "cq": "C:/Users/me/.cargo/bin/cq.exe",
  "watchers": [
    { "name": "worker-a-codex", "mode": "codex", "id": "THREAD_ID",
      "bin": "C:/Users/me/AppData/Local/Programs/codex/codex.exe",
      "codex_resume": true, "autostart": true, "restart": "on-failure" },
    { "name": "worker-b-agy", "mode": "agy", "id": "CONVERSATION_ID",
      "bin": "C:/Users/me/AppData/Local/Programs/agy/agy.exe",
      "cwd": "D:/Code/project-b", "autostart": true, "restart": "on-failure" }
  ]
}
```

| Field | Rule |
| --- | --- |
| `version` | Required. Must be `2`. |
| `cq` | Required. Absolute path to an existing file. |
| `watchers` | Required. A list; it may be empty. |
| `name` | Required. A valid cq name; no name twice. |
| `mode` | Required. `codex` or `agy`. `dispatch` comes in phase 2. |
| `id` | Required. The Codex thread or the Antigravity conversation, on one line, with no space at either end. Must not start with `-`. |
| `bin` | Required. Absolute path to the existing `codex` or `agy` executable. |
| `prompt` | Optional. A non-empty fixed string that does not start with `-`. Never message text. |
| `codex_resume` | Optional. `true` (`codex` only) or `false` (default). |
| `autostart` | Optional. `true` (default) or `false`. |
| `restart` | Optional. `never`, `on-failure` (default) or `always`. |
| `cwd` | Required for `agy` (the conversation's project folder); optional for `codex` (default: the app folder). Absolute path to an existing folder. |

`cq`, `bin` and `cwd` must be on a local drive letter (`C:/...`); network shares and device paths are refused. An optional field set to `null` counts as left out. `codex_resume: false` is accepted on an `agy` entry. A leading byte order mark is accepted. The app folder must be outside the queue root.

Any other field is an error. Broker fields (`broker`, `allow_from`, `exchange`, `sandbox_sid`) and `helpers` come in phase 2, and are refused with a line that says so. `notify` moved to `settings.json`. The script's `enabled` is `autostart` here.

Each watcher runs as `cq watch --as NAME --to-codex ID --codex-bin BIN [--codex-prompt PROMPT] [--codex-resume]`, or `cq watch --as NAME --to-agy ID --agy-bin BIN [--agy-prompt PROMPT]`, with each argument passed separately, never through a shell. Only **Take over** adds `--takeover`, for that one start.

## Change check

The config names programs to run, so the app starts nothing from a config that you have not accepted.

- `accepted.json` is a copy of the config you last accepted. The app compares the SHA-256 of `watchers.json` with it.
- If they differ, the window shows a banner with **Review**. The first config is a change too: nothing starts until you accept it once.
- **Review** lists each added, removed and changed watcher: every field of a new watcher (the prompt in full, on one line), each changed field, and the `cq`, `bin` and `cwd` paths in full. A change to spacing or order only still needs **Accept**. If the file changes again while the panel is open, the panel says so.
- **Accept** copies `watchers.json` to `accepted.json`, but only if the file is still the one shown and it passes the config check. Until then the app keeps the last accepted copy. If `watchers.json` was deleted, **Accept** removes `accepted.json`.
- **Revert** first saves the current `watchers.json` as `watchers.rejected-YYYYMMDDTHHMMSSZ.json` (UTC; each revert keeps its own file), then writes the accepted copy back. It needs an accepted copy.
- Each write goes to a temporary file in the app folder, then a rename, so no reader sees half a file.
- If the accepted config no longer passes the config check (for example, its `bin` was removed), the window shows the error.

The hash is as writable as the config. This catches mistakes and careless agents, not a determined process.

## Restart policy

`src/policy.rs` decides when the app starts an owned watcher again. It is a pure state machine with tests on a fake clock; `src/owned.rs` keeps one per owned watcher.

| Exit | `restart: on-failure` (default) |
| --- | --- |
| 0 | Start again, not sooner than 30 s after the last start. A second 0 in a row within 60 s of its start is a failure. |
| 5 | `held elsewhere`; no retry. Only **Start** or **Take over** starts it again. |
| 7 | `asleep`; start again when `sleep/<name>` goes. |
| 9 | Backoff. |
| 11 | Backoff; stop if the `cq:` line has `(agy ran the turn in conversation ` (the `agy` turn ran in another conversation). |
| 64, 70 | Stop; the detail shows the `cq:` line. |
| Any other code, or none | Backoff. This covers 1 (ended by `--takeover` or Task Manager), 101 (a panic) and `0xC000013A` (Ctrl+Break not caught). |

- `restart: always` also retries 64 and 70 with backoff. It never retries 5 or another conversation.
- `restart: never` starts nothing after an exit. After 7 the watcher shows `asleep` until `sleep/<name>` goes, then `stopped`.
- Backoff: 5 s, 30 s, 2 min, 10 min, then every 30 min. A run of 10 min resets it.
- After 3 failures in a row the state is `failing` (one notice). Retries go on for 4 hours from then, then stop until **Restart now** (a second notice).
- A failed spawn counts as a failure. No second start is handed out while one is under way.
- **Stop** cancels a pending start (backoff, `failing`, or waiting for `sleep/<name>`). An exit after **Stop** is `stopped`, with no restart. **Stop** while a start is under way stops the watcher once it starts.
- A retry that is pending when `sleep/<name>` appears keeps its time and the failure count. After exit 7, the watcher starts again only after a scan after the exit saw `sleep/<name>`, or 5 s after the exit if none did.
- Setting `restart` to `never` cancels a pending retry.
- **Take over** adds `--takeover` to that one start. No automatic start takes over.
- At sign-out or shutdown, nothing starts again, and the exits that follow are neither failures nor notices. If the shutdown is cancelled, those watchers are due a start again.
- `may_start` lets an entry start only if it is in the accepted copy exactly, and `watchers.json` is that copy, or leaves the entry and the `cq` path unchanged, or is gone or fails the config check (a half-saved edit). A changed or removed entry waits for **Accept**.

## Row model

`src/model.rs` builds the window's rows. The app passes it the owned watchers and their policy states, and the scan reads the owned names too, also before they have a member record.

- One row per name in the accepted config (owner `app`) or in `members/`: `session` for a member mode `inbox`, `monitor` or `agy-session`; `other` for a `codex` or `agy` name that is not in the config, such as one that `start-watchers.ps1` runs. `session` and `other` rows are status only.
- Owned rows take their state from the restart policy. The others take the `cq status` state, or `stale`: the watcher is stopped, its heartbeat is over 90 s old, and it has a member record.
- Only a row that this run saw go from running to stale can toast later (S12). A row already stale at the first scan never does.
- If a scan comes more than 30 s later than expected (the PC slept), nothing turns stale for 90 s.
- Each row has its exit lines from `watch-exits.log` and `.old`, newest first, at most 20. The log and the member records are read again only when their size or modification time changes.

## Supervisor

`src/supervisor.rs` starts and stops the watchers that the app owns (Windows only).

- **Start:** the absolute `cq` path and the entry's arguments, never a shell line. `CQ_ROOT` is set to the root the app reads. The session variables and the Claude Code inbox variables are removed, so a watcher is never recorded as the terminal session that started the app. The working folder is the entry's `cwd`.
- **Job:** `cq::platform::spawn_watcher` starts the watcher suspended, puts it in its own job, then lets it run. The job ends the watcher when the app ends, also on a crash. Processes that the watcher starts (`agy` turns, `codex queue` calls) are not in the job and run on.
- **Output:** stdout and stderr are always read, so a watcher never blocks on a full pipe. Lines that start with `cq` are kept: the last 50 per watcher in memory, and all in `cq-tray.log` (`TIME NAME PID TEXT`, rotated at 1 MB to `cq-tray.log.old`). Other lines are dropped. The log also says when a watcher started and ended, and why the app ended a job.
- **Stop:** the helper `cq-tray --send-break PID` attaches to the watcher's console and sends it Ctrl+Break (never to group 0), so the watcher writes its exit line. One helper runs at a time. If the helper fails, or the watcher still runs 70 s later, the app ends the job.
- **Single instance:** a named mutex `Local\cq-tray-HASH`, where HASH comes from the app folder, so a test instance with its own `CQ_TRAY_DIR` never clashes with the live app.

## Owned watchers

`src/owned.rs` ties the config check, the restart policies and the supervisor together. It is pure and tested; the app carries out what it decides.

- Every start, also a backoff restart, uses the parsed accepted copy, never the file on disk. It needs `may_start` first, then `Start` from the policy (a due retry or a button).
- A `watchers.json` that fails the config check (a half-saved edit) or cannot be read blocks no accepted entry, and cannot be accepted. A change that passes the check blocks only the entries it changes or removes, and every entry if it changes `cq`. An `accepted.json` that cannot be read, or fails the config check, blocks every start, but stops nothing: the entries stay until it passes again. A failed check is tried again every 2 s.
- At app start, once the first change check is back, every `autostart` entry starts, without `--takeover`. An entry that a waiting change blocks starts after **Accept**, or once **Revert** makes it the same again.
- **Accept** restarts the changed entries that run, starts new `autostart` entries (and changed ones that never ran), and stops removed ones. A changed entry that stopped on an error, gave up, or waits for a retry starts at once with the new entry, with its failures forgotten. An entry that you stopped, or that another watcher holds, stays stopped. An entry that one **Accept** removes and another adds back before it exits starts again at its exit, unless you had stopped it.
- If `accepted.json` itself changes (not through **Accept**), the app follows it: removed entries stop, and nothing new starts by itself.
- Buttons on each owned row: **Start**, **Stop**, **Restart now**, **Take over**. **Take over** asks "Stop the other watcher for NAME?" first, and adds `--takeover` to that one start. A button is off while its action runs (a start, a stop, a restart), and a start button is off while `may_start` says no. **Restart now** on a running entry is off while a waiting change blocks it (the stop would work, the start would not). **Stop** works also while the change check fails.
- **Quit** stops every owned watcher at once, in parallel, and shows how many still stop. Any still running 70 s after the Quit is ended (its job); the app closes when all have exited, or 5 s after that.
- At sign-out or shutdown, a hidden window hears `WM_ENDSESSION`: nothing starts again, and the exits that follow are neither failures nor notices. If the shutdown is cancelled (`WM_ENDSESSION` with `FALSE`), those watchers start again; one that you stopped stays stopped.
- The log, `cq-tray.log`, also records Quit, **Accept**, **Take over**, failed starts and the end of the session.

## Main window

The layout follows wireframe 2 in [docs/design/tray-app-wireframes.html](../../docs/design/tray-app-wireframes.html). The detail panel (S10), the tray menu (S11), toasts (S12) and Settings (S13) are not built yet.

- **Header:** "cq watchers", the queue root, the cq-tray and `cq` versions (the `cq` library it is built with), and one line about the config.
- **Banners**, top to bottom: Quit's progress; PAUSE, while the queue root has a `PAUSE` file; a config error (its first line, with **Review** when `watchers.json` fails the config check); a config change that waits (**Review**); then the app's errors (the single-instance guard, the status reader, unreadable member records, **Open config folder**).
- **Toolbar:** a filter (all, needs attention, owned, sessions) and **Start all auto-start**, which presses **Start** on each stopped `autostart` entry whose **Start** is on (not on one that waits for a retry, is asleep, or is held elsewhere). "Needs attention" shows the rows whose state is red or amber.
- **Table:** Name, Kind, Owner, State, Heartbeat, Mode, Last exit, Actions. The app's rows come first, then the sessions', then the others', each by name; the order never follows the state, so a row does not move under the pointer. A click on a name selects the row (the detail panel is S10). Owned rows have the S8 buttons; a session row that is stopped or stale says "Run /cq-start in that session"; the others say "status only". The State cell shows its word in its colour, so the meaning never rests on colour alone; its hover shows the last `cq` line or start error.
- **Legend:** each state's word in its colour.
- **Empty and error states:** "Reading the queue root…"; "No watchers config yet." with **Open config folder** (on its own thread, it makes the app folder if needed and opens it in `%SystemRoot%\explorer.exe`); "No watchers yet." with a link to `docs/WATCHERS.md`; "Queue root PATH not found. Run `cq init` or set `CQ_ROOT`."; "No watchers match this filter."
- **Colours:** the classic theme from `cq::theme`, until S13 adds the theme setting. Classic follows the Windows light or dark setting: `cq::theme::CLASSIC_LIGHT` (cq-top's hues, darker) on a light window and `CLASSIC_DARK` (lighter) on a dark one; each state colour is at least 4.5:1 on egui's panel colour. States map to roles as in cq-top: `running` green; `asleep` cyan; `starting`, `stopping` and `backoff` amber; `stale`, `failing`, `held elsewhere` and PAUSE red; `stopped` grey. An owned watcher stopped by an error shows "stopped (error)", and one that gave up after 4 hours of failing "gave up", both red, since the owner must act. Each word has one colour, and the legend lists every word.
