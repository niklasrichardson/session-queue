# cq-tray: keep watchers running from the tray

cq-tray is a Windows tray app. It starts the Codex (`--to-codex`) and Antigravity CLI (`--to-agy`) watchers in its config, restarts them when they exit, and shows the state of every watcher in the queue root. It notifies you when a watcher fails or a Claude Code inbox watcher goes stale.

Status: phase 1 of [issue #63](https://github.com/niklasrichardson/session-queue/issues/63), version 0.1.0, not released yet. Windows only. Most of the window, the tray menu, the toasts and Settings have not been checked live yet; see [Test status](TESTING.md). Build and run: [`tools/cq-tray/README.md`](../tools/cq-tray/README.md). Design: [`design/tray-app.md`](design/tray-app.md) and the [phase 1 plan](design/tray-app-phase1.md).

What it does and does not do:

- It reads the queue root (`CQ_ROOT`, or cq's default) through the `cq` library. It writes nothing there.
- It runs `cq.exe` for each watcher it owns, so exit codes and locks behave as in [Commands](COMMANDS.md).
- It cannot start a Claude Code inbox or monitor watcher, or an Antigravity session watcher: those need their own session. For these it shows the state and says which session must run `/cq-start`.
- It has no `PAUSE`, sleep or wake buttons. It writes no queue file.
- [`start-watchers.ps1`](WATCHERS.md) keeps working. cq-tray has its own config; **Import** can copy the script's config once.

## Settings folder

The app keeps everything in one folder: `.cq` in your home folder (`C:/Users/<you>/.cq`). It is cq's folder for settings, so other cq programs may use it later too.

| File | Holds |
| --- | --- |
| `.cq/watchers.toml` | The config that you edit. See [Config](#config). |
| `.cq/tray.toml` | The app's own settings. You can edit it. See [Settings](#settings). |
| `.cq/state/tray/` | What the app writes for itself. Do not edit it. |

In the state folder, `.cq/state/tray/`:

- `accepted.toml`: the copy of the config that you last accepted. Watchers start only from it. See [Change check](#change-check).
- `watchers.rejected-YYYYMMDDTHHMMSSZ.toml`: a config that **Revert** replaced, one per revert.
- `watchers.before-import-YYYYMMDDTHHMMSSZ.toml`: a config that **Import** replaced.
- `cq-tray.log`: lines from the watchers that start with `cq`, as `TIME NAME PID TEXT`, and what the app did: starts, exits, Quit, **Accept**, **Take over**, failed starts, toasts, changed settings and the end of the Windows session. At 1 MB it moves to `cq-tray.log.old`. It never holds message text.

Each TOML file is written to a temporary file in the same folder, then renamed, so no reader sees half a file. `cq-tray.log` is appended to.

**`CQ_CONFIG_DIR`.** Set it to an absolute path to use another folder in place of `.cq`. Use it for tests and live checks, so your real settings stay untouched. An empty value counts as unset. If the old variable `CQ_TRAY_DIR` is set and `CQ_CONFIG_DIR` is not, the window shows an error and nothing starts. The settings folder must be outside the queue root: the app refuses to start watchers from a folder inside it. The queue's own [`config.toml`](SETUP.md#configtoml) stays in the queue root, and `cq` itself does not read `CQ_CONFIG_DIR`.

One app runs per settings folder. A second start shows the first app's window and exits. A test app with its own `CQ_CONFIG_DIR` does not clash with the real one. If this guard cannot be set up, the app runs anyway and says so in the window and the log.

## Config

`watchers.toml` lists the watchers that the app owns. It is a [TOML](https://toml.io) file: `#` starts a comment, and each watcher is one `[[watchers]]` table.

```toml
version = 1
cq = "C:/Users/me/.cargo/bin/cq.exe"

[[watchers]]
name = "worker-a-codex"
mode = "codex"
id = "THREAD_ID"
bin = "C:/Users/me/AppData/Local/Programs/codex/codex.exe"
codex_resume = true
autostart = true
restart = "on-failure"

[[watchers]]
name = "worker-b-agy"
mode = "agy"
id = "CONVERSATION_ID"
bin = "C:/Users/me/AppData/Local/Programs/agy/agy.exe"
cwd = "D:/Code/project-b"
```

| Field | Rule |
| --- | --- |
| `version` | Required. Must be `1`. |
| `cq` | Required. Absolute path to an existing file. |
| `watchers` | Required. One `[[watchers]]` table for each watcher, or `watchers = []` for none. |
| `name` | Required. A valid cq name; no name twice. |
| `mode` | Required. `codex` or `agy`. |
| `id` | Required. The Codex thread or the Antigravity conversation, on one line, with no space at either end. Must not start with `-`. |
| `bin` | Required. Absolute path to the existing `codex` or `agy` executable. |
| `prompt` | Optional. A non-empty fixed string that does not start with `-`. Never message text. |
| `codex_resume` | Optional. `true` (`codex` only) or `false` (default). |
| `autostart` | Optional. `true` (default) or `false`. Start the watcher when the app starts. |
| `restart` | Optional. `never`, `on-failure` (default) or `always`. See [Restart policy](#restart-policy). |
| `cwd` | Required for `agy` (the conversation's project folder); optional for `codex` (default: the state folder, `.cq/state/tray`, which the app creates if it is missing). Absolute path to an existing folder. The watcher runs in it, and so do its `agy` turns. |

- `cq`, `bin` and `cwd` must be on a local drive letter (`C:/...`). Network shares and device paths are refused.
- Write `version` and `cq` above the first `[[watchers]]`. Below it, TOML reads them as fields of that watcher.
- Write paths with `/`, or in single quotes (`'C:\Users\me\cq.exe'`). In double quotes, TOML reads `\` as an escape.
- TOML has no `null`. To leave out an optional field, delete it or put `#` before it.
- A field written twice is an error. `codex_resume = false` is accepted on an `agy` entry. A leading byte order mark is accepted.
- An error names the watcher and the field. If the file is not valid TOML, the error names the line.
- Any other field is an error. Broker fields (`broker`, `allow_from`, `exchange`, `sandbox_sid`), `dispatch` and `helpers` come in phase 2, and are refused with a line that says so. The script's `enabled` is `autostart` here.

Each watcher runs as one of these, with each argument passed separately, never through a shell:

```text
cq watch --as NAME --to-codex ID --codex-bin BIN [--codex-prompt PROMPT] [--codex-resume]
cq watch --as NAME --to-agy ID --agy-bin BIN [--agy-prompt PROMPT]
```

`bin` is always passed, so `cq` never looks up `codex` or `agy` on `PATH`. Only **Take over** adds `--takeover`, for that one start.

The app reads the config on a thread of its own, so a slow drive never blocks the window: at start, each time the window opens, and when the file's size or time changes (checked every 2 s). The header shows one line about it: how many watchers it lists, or that there is none yet.

## Change check

The config names programs to run, so the app starts nothing from a config that you have not accepted.

- `accepted.toml`, in the [state folder](#settings-folder), is a copy of the config that you last accepted, byte for byte. The app compares the SHA-256 of `watchers.toml` with it.
- If they differ, the window shows a banner with **Review**. The first config is a change too: nothing starts until you accept it once.
- **Review** lists each added, removed and changed watcher: every field of a new watcher (the prompt in full, on one line), each changed field, and the `cq`, `bin` and `cwd` paths in full. A change to comments, spacing or order only still needs **Accept**. If the file changes again while the panel is open, the panel says so.
- **Accept** copies `watchers.toml` to `accepted.toml`, but only if the file is still the one shown and it passes the config check. If `watchers.toml` was deleted, **Accept** removes `accepted.toml`.
- **Revert** first saves the current `watchers.toml` as `watchers.rejected-YYYYMMDDTHHMMSSZ.toml` (UTC) in the state folder, then writes the accepted copy back. It needs an accepted copy.
- If `watchers.toml` fails the config check, the window shows a banner with its first line and **Review**.
- If the accepted copy no longer passes the config check (for example, its `bin` was removed), the window shows the error.

While a change waits:

- Every start uses the accepted copy, never the file on disk. This includes a backoff restart.
- A change that passes the config check blocks only the entries that it changes or removes, and every entry if it changes `cq`. The other entries go on.
- A `watchers.toml` that fails the config check, or cannot be read, blocks no accepted entry. A half-saved edit stops nothing.
- An `accepted.toml` that cannot be read, or fails the config check, blocks every start, but stops nothing.

What **Accept** does to running watchers:

- It restarts the changed entries that run, with the new entry.
- It starts new `autostart` entries, and changed `autostart` entries that never ran.
- It stops removed entries.
- A changed entry that stopped on an error, gave up, or waits for a retry starts at once, with its failures forgotten.
- An entry that you stopped, or that another watcher holds, stays stopped.

If `accepted.toml` itself changes (not through **Accept**), the app follows it: removed entries stop, and nothing new starts by itself.

The hash is as writable as the config. This catches mistakes and careless agents, not a determined process. See [Security](../SECURITY.md#cq-tray).

## Import

**Import** copies `start-watchers.ps1`'s `watchers.json` from the queue root into a new `watchers.toml` in the settings folder, once. It is in Settings and in the "No watchers config yet" state.

- It reads only `watchers.json` in the app's queue root, not the script's `-Config` or `CQ_WATCHERS`.
- `enabled` becomes `autostart`. `name`, `mode`, `id` and `prompt` are copied as they are. `restart` and `codex_resume` are left out, so they take their defaults.
- A `cq` or `bin` that is missing, relative, or a bare name on `PATH` is written as `""` for you to fill in. The queue root is not a trust boundary, so the import trusts none of its paths. An absolute path is kept as it is; the config check then reports it if it does not exist.
- An `agy` entry gets `cwd = ""` to fill in, because `watchers.toml` requires `cwd` for `agy`.
- A copied field that is not a string is written as `""` for you to fill in, with a note.
- Broker entries are skipped with a note. Unknown fields are dropped with a note.
- If `watchers.toml` already exists, the app asks first (**Replace** or **Cancel**), and keeps the old file as `watchers.before-import-YYYYMMDDTHHMMSSZ.toml` in the state folder.
- The window lists the fields to fill in and the notes. Until the empty paths are filled in, the config check fails, so nothing can be accepted.
- The result starts nothing. It goes through the change check like any edit.
- The script's file may be UTF-8, with or without a byte order mark, or UTF-16 with a byte order mark (what Windows PowerShell 5.1's `Out-File` writes). It may be 1 MB at most. Field names are matched without case, as PowerShell does.

## Window

The close button hides the window. The app keeps running in the tray until **Quit**. A left click on the tray icon opens the window.

- **Header:** "cq watchers", the queue root, the cq-tray version and the `cq` version (the `cq` library it is built with), **Settings**, and one line about the config.
- **Banners,** top to bottom: Quit's progress; PAUSE, while the queue root has a `PAUSE` file; a config error; a config change that waits (**Review**); the import report; then the app's errors (the single-instance guard, the status reader, unreadable member records, the toast sender, a folder that does not open, the tray icon, a bad `tray.toml`).
- **Toolbar:** a filter (all, needs attention, owned, sessions) and **Start all auto-start**. "Needs attention" shows the rows whose state is red or yellow.
- **Table:** Name, Kind, Owner, State, Heartbeat, Mode, Last exit, Actions. The app's rows come first, then the sessions', then the others', each by name. The order never follows the state, so a row does not move under the pointer. A click on a name opens the [detail panel](#detail-panel). The State cell shows its word in its colour, so the meaning never rests on colour alone; its hover shows the last `cq` line or start error.
- **Legend:** each state's word in its colour.
- **Empty and error states:** "Reading the queue root…"; "No watchers config yet." with **Open config folder** and **Import**; "No watchers yet." with a link to [Watchers](WATCHERS.md); "Queue root PATH not found. Run `cq init` or set `CQ_ROOT`."; "No watchers match this filter."

### Rows and owners

One row per name in the accepted config or in `members/`.

| Owner | Which names | What the app does |
| --- | --- | --- |
| `app` | In the accepted config | Starts, stops and restarts them. The state comes from the [restart policy](#restart-policy). |
| `session` | A member record in mode `inbox`, `monitor` or `agy-session` | Status only. The Actions cell says "Run /cq-start in that session" when the watcher is stopped or stale. |
| `other` | A member record in mode `codex` or `agy`, not in the config, for example one that `start-watchers.ps1` runs | Status only. |

Rows that the app does not own take the `cq status` state, or `stale`: the watcher is stopped, its heartbeat is older than the stale time (Settings, 90 s by default), and it has a member record.

After the PC sleeps, heartbeats are old for a while. If a scan comes more than 30 s later than expected, nothing turns stale for 90 s. The app reads the queue root every 2 s.

### States and colours

Each state has one word and one colour. The colours follow cq-top's meanings (owner decision Q2 (a)), from one table in the `cq` library. The names below are classic's colours; amber and neon use their own colours for the same meanings.

| State | Colour | Meaning |
| --- | --- | --- |
| `running` | green | The watcher runs. |
| `starting` | yellow | The app is starting it. |
| `stopping` | yellow | The app is stopping it. |
| `backoff` | yellow | It exited; the app starts it again later. |
| `asleep` | cyan | The name is asleep (`cq sleep`). |
| `stopped` | grey | Not running, and nothing is wrong: you stopped it, it has not started, `restart` is `never`, or the Windows session ended. For a status-only row: not running, and not yet stale. |
| `stale` | red | A status-only watcher stopped, with an old heartbeat. |
| `failing` | red | An owned watcher failed 3 times or more in a row. The app keeps retrying. |
| `stopped (error)` | red | An owned watcher stopped on an error that you must look at (exit 64 or 70, or 11 in another conversation). The app does not restart it. |
| `gave up` | red | An owned watcher was `failing` for 4 hours. The app stopped retrying. |
| `held elsewhere` | red | An owned watcher exited 5: another process holds the name. |
| PAUSE | red | The queue root has a `PAUSE` file. A banner, not a row state. |

**Theme.** Classic follows the Windows light or dark mode, with cq-top's hues: darker ones on a light window, lighter ones on a dark one. Each state colour is at least 4.5:1 on the window's panel colour, except `stopped` (`dim`): at least 3:1 in amber and neon (4.2:1 in amber). Amber and neon always use their own dark background. In amber, red (`bad`) shows as a filled tag.

### Buttons

Owned rows have four buttons, in the table and in the detail panel:

- **Start:** start the watcher, without `--takeover`. Off while the change check blocks the entry.
- **Stop:** stop the watcher, or cancel a pending start (a backoff, `failing`, or a wait for `sleep/<name>`). It works also while the config check fails.
- **Restart now:** stop the watcher and start it again, or start a waiting one at once with its failures forgotten. It also starts a `held elsewhere` entry, as **Start** does. Off for a running entry while a waiting change blocks it.
- **Take over:** asks "Stop the other watcher for NAME?" first, then starts with `--takeover` for that one start. No automatic start ever takes over.

A button is off while its action runs.

**Start all auto-start** (toolbar and tray menu) presses **Start** on each stopped `autostart` entry whose **Start** is on, also one that you stopped, one in `stopped (error)` and one that `gave up`. It does not start an entry that waits for a retry (`backoff`, `failing`), is asleep, or is held elsewhere.

## Detail panel

A click on a row opens its detail on the right of the window. **Close** closes it.

- **Fields:** Kind (with `--to-codex` or `--to-agy` for an owned row, else the member record's mode), Owner, State (for `backoff` and `failing`: "next try in 9 min 40 s"), PID, Heartbeat, cq version ("(outdated)" when the watcher's `cq` version differs from the `cq` library that cq-tray was built with; so after you upgrade `cq.exe` without rebuilding cq-tray, every watcher shows "(outdated)"), and the working folder. An owned row also shows its Thread and Resume (Codex) or its Conversation (Antigravity CLI). A status-only row's working folder comes from its member record.
- **Command (read-only):** for an owned row, the command line that the app runs, with **Copy**. It is quoted for PowerShell 7.3 or later. The app itself never runs a shell line.
- **Buttons:** the owned row's [buttons](#buttons), and **Open log folder**.
- **A session row** says "Run /cq-start in the session in FOLDER. The app cannot start inbox watchers." when it is stopped or stale, with **Copy folder**. An `other` row says that the app does not start or stop it.
- **Last output:** the `cq` lines that the app kept for an owned watcher, up to 50, or the lines of its run before until the new run prints one.
- **Recent exits (watch-exits.log):** Time (UTC), PID, Exit, Reason and App action, newest first, at most 20. The lines come from `watch-exits.log` and `.old`. App action is what the app did next, for an exit that this run saw. An exit with no log line (a panic, a job end) gets its own row, "no log line", 10 s after the exit. A failed exit (not 0 or 7) shows in red.

If the status reader has stopped, the panel says when the rows were last read, and dims.

## Restart policy

This is what the app does when an owned watcher exits.

| Exit | `restart: on-failure` (default) |
| --- | --- |
| 0 | Start again, not sooner than 30 s after the last start. A second 0 in a row within 60 s of its start is a failure. |
| 5 | `held elsewhere`; no retry. Only **Start** or **Take over** starts it again. |
| 7 | `asleep`; start again when `sleep/<name>` goes. |
| 9 | Backoff. |
| 11 | Backoff. Stop if the `cq:` line has `(agy ran the turn in conversation `: the `agy` turn ran in another conversation. |
| 64, 70 | Stop (`stopped (error)`); the detail shows the `cq:` line. |
| Any other code, or none | Backoff. This covers 1 (ended by `--takeover` or Task Manager), 101 (a panic) and `0xC000013A` (Ctrl+Break not caught). |

- `restart: always` also retries 64 and 70 with backoff. It never retries 5 or another conversation.
- `restart: never` starts nothing after an exit. After 7 the watcher shows `asleep` until `sleep/<name>` goes, then `stopped`. Setting `restart` to `never` cancels a pending retry.
- **Backoff:** 5 s, 30 s, 2 min, 10 min, then every 30 min. A run of 10 min resets it.
- **Failing:** after 3 failures in a row the state is `failing` (one toast). Retries go on for 4 hours from then, then stop until **Restart now** (`gave up`, a second toast). Time asleep and time the PC is suspended do not count toward the 4 hours. A run across a suspend of 10 min or more counts as a long run, and forgets the failures.
- A failed spawn counts as a failure. No second start is handed out while one is under way.
- **Stop** while a start is under way stops the watcher once it starts. An exit after **Stop** is `stopped`, with no restart.
- A retry that is pending when `sleep/<name>` appears keeps its time and the failure count. After exit 7, the watcher starts again only after a scan after the exit saw `sleep/<name>`, or 5 s after the exit if none did.

## Start, stop and Quit

- **At app start,** once the first change check is back, every `autostart` entry starts, without `--takeover` (owner decision 2). An entry that a waiting change blocks starts after **Accept**, or once **Revert** makes it the same again.
- **Each start** runs the absolute `cq` path with `CQ_ROOT` set to the root the app reads. The session variables and the Claude Code inbox variables are removed, so a watcher is never recorded as the terminal session that started the app. The working folder is the entry's `cwd`.
- **Job:** each watcher starts in its own Windows job, so it ends when the app ends, also on a crash. Such a kill writes no exit line; the next watcher for the name writes "previous watcher ended without logging". Processes that the watcher starts (`agy` turns, `codex queue` calls) are not in the job and run on.
- **Output:** the app always reads stdout and stderr, so a watcher never blocks on a full pipe. It keeps lines that start with `cq`, and drops all others.
- **Stop:** a helper, `cq-tray --send-break PID`, sends the watcher Ctrl+Break, so the watcher writes its exit line. If the helper fails, or the watcher still runs 70 s later, the app ends its job.
- **Quit** (tray menu) stops every owned watcher at once, in parallel, and the window shows how many still stop. Any still running 70 s after the Quit is ended. The app closes when all have exited, or 5 s after that. Watchers that the app does not own are never touched.
- **Sign-out or shutdown:** nothing starts again, and the exits that follow are neither failures nor toasts (owner decision Q7 (a)). If the shutdown is cancelled, those watchers start again; one that you stopped stays stopped.

## Tray icon and menu

**Icon.** The icon shows the worst state of any row. Ok, Warn and Bad each have their own shape, so they never rest on colour alone. Quiet is Ok's disc in grey.

| Level | Shape | When |
| --- | --- | --- |
| Quiet | grey disc | No rows, every row stopped, or no scan yet |
| Ok | filled disc, green | Every row that is not stopped runs or sleeps |
| Warn | ring, yellow | A row starts, stops or waits in backoff |
| Bad | disc with a bar, red | A row is red in the [table](#states-and-colours), PAUSE is on, the queue root cannot be read, or the status reader stopped |

The icon colour follows the taskbar's light or dark mode (the Windows mode), not the window's. On a dark taskbar each theme keeps its own colours. On a light taskbar every theme uses classic's light colours. Each icon colour has at least 3:1 contrast on both taskbars.

**Tooltip:** the counts, for example "cq: 6 running, 1 failing", cut to 127 characters.

**Menu** (right click):

- A heading: "cq watchers · cq-tray VERSION · cq VERSION".
- Count lines, greyed out: "PAUSE is on", then one line per state, for example "6 running" or "1 failing: worker-a-codex". Red and yellow lines name up to 3 rows, then "N more". A row that the app does not own shows its mode, as in "lead (inbox)". The order: running, asleep, red states, yellow states, then the rest.
- **Open watcher list.**
- **Restart failing watchers:** **Restart now** on each owned watcher that is `failing`, `stopped (error)` or `gave up`. Not `held elsewhere`: use **Take over** for that.
- **Start all auto-start:** as the [toolbar button](#buttons).
- **Stop all owned watchers:** **Stop** on each owned watcher whose **Stop** is on: one that runs or waits to start, and also one that is asleep or held elsewhere.
- **Settings:** opens the window on Settings.
- **Quit (stops owned watchers).**

An item is off when it has nothing to do. The menu changes after each scan.

## Toasts

The app shows a Windows notification (a toast) when a row enters one of these states.

| State | Title | Text | Setting |
| --- | --- | --- | --- |
| `failing` | NAME failing | It failed 3 times in a row. The app keeps retrying, up to 30 min apart. | Owned watchers |
| `stopped (error)` | NAME stopped (error) | It stopped on an error. The app will not restart it; see its detail. | Owned watchers |
| `gave up` | NAME gave up | Failing for 4 hours: the app stopped retrying. Use Restart now. | Owned watchers |
| `held elsewhere` | NAME held elsewhere | Another process holds the name. Use Take over to run it here. | Owned watchers |
| `stale` | NAME stale | Its watcher stopped. Run /cq-start in the session in FOLDER. | Inbox watcher stale |

- Each toast shows at most once per state change. A `failing` spell toasts once, however often the app retries in it, and once more if it then stops (`gave up` or `stopped (error)`).
- Stale toasts are for `session` rows in inbox mode only, and only for a row that this run saw go from running to stale. A row already stale when the app starts never toasts. `monitor`, `agy-session` and `other` rows never toast.
- Nothing toasts in the 90 s after the PC wakes. A row still in a new state after that toasts then.
- Nothing toasts while the Windows session ends.
- A toast that a Settings switch turns off counts as shown, so turning the switch on later brings no old toast. The log records it.
- A click on a toast opens the window on that row, while the app runs. After the app has ended, a click does nothing.
- The toasts show "cq" as the sender. For this, the app writes the key `HKCU\Software\Classes\AppUserModelId\cq.Tray` with `DisplayName` "cq" at each start. If it cannot, the window says so, and no toast shows.

## Settings

Open Settings from the window's header or the tray menu. Each change is saved to `tray.toml` at once.

- **Start at Windows logon:** writes the value `cq-tray` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, with this program's absolute path in double quotes. Unticking deletes the value.
  - It can be turned on only while the config is accepted and no change waits, and only while `CQ_CONFIG_DIR` is not set (at logon the app might use another settings folder).
  - It can always be turned off, also when the Run value cannot be read.
  - The switch shows the Run value as read back, not as asked for. If the value starts another program, or another copy of cq-tray, the panel says so: untick, then tick, to use this copy.
  - If `CQ_ROOT` is set, the panel notes that a start at logon uses it only if it is set for your Windows user.
- **Theme:** `classic` (default), `amber` or `neon`, as in cq-top. See [Theme](#states-and-colours).
- **Notifications:** a switch for the toasts of owned watchers, a switch for stale inbox watchers, and the stale time in seconds (90 to 86400, default 90). The stale time applies to every row that the app does not own.
- **Send test notification.**
- **Config file:** the path of `watchers.toml` and its state, with **Review**, **Open folder** and **Import**.

`tray.toml`:

```toml
theme = "classic"
toast_owned = true
toast_stale = true
stale_after_s = 90
```

| Field | Rule |
| --- | --- |
| `theme` | `classic`, `amber` or `neon`. Default `classic`. |
| `toast_owned` | `true` (default) or `false`. Toasts for `failing`, `stopped (error)`, `gave up` and `held elsewhere`. |
| `toast_stale` | `true` (default) or `false`. Toasts for a stale inbox watcher. |
| `stale_after_s` | A whole number from 90 to 86400. Default 90. |

- `tray.toml` names no program, so it needs no change check.
- A missing file gives the defaults, and so does a field that is left out. A leading byte order mark is accepted.
- When the app writes the file, it keeps your comments, the order of the fields, and fields that this version does not know.
- A file that cannot be read, or fails a check, is never written over. The window shows a banner, and the last good settings stay in use (the defaults, if the file was never good). Fix or delete the file, then open Settings again.
- The app does not write over a file that changed since it read it. It reads the file again and asks you to make the change again.

## Remove what cq-tray writes

cq-tray writes only in its settings folder and in two places under `HKEY_CURRENT_USER`. It needs no admin rights.

1. **Quit** cq-tray from the tray menu. It writes the toast key again at each start.
2. In Settings, untick **Start at Windows logon**, or delete the Run value:

   ```powershell
   reg delete "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v cq-tray /f
   ```

3. Delete the toast sender key:

   ```powershell
   reg delete "HKCU\Software\Classes\AppUserModelId\cq.Tray" /f
   ```

4. In `.cq` in your home folder, delete `watchers.toml`, `tray.toml` and the folder `state/tray`. This deletes your config and its accepted copy. Keep the rest of `.cq` if another cq program uses it. If you used `CQ_CONFIG_DIR`, do the same in that folder.

`reg delete` exits with an error if the value or key is not there. Nothing in the queue root needs to be removed.
