# Tray app for cq watchers (design draft)

Status: draft for [issue #63](https://github.com/niklasrichardson/session-queue/issues/63), 11 Dec 2026, against cq 1.18.2. Phase 0 is built (see "Phase 0 spike result"). Phase 1 is built on `feat/tray-app` as cq-tray 0.1.0 (22 Dec 2026), not released; most of it is not yet checked live. How it works as built: [`TRAY.md`](../TRAY.md); the plan: [`tray-app-phase1.md`](tray-app-phase1.md). Phases 2 and 3 are not built. Wireframes: [`tray-app-wireframes.html`](tray-app-wireframes.html).

> **Changed 31 Dec 2026** ([#159](https://github.com/niklasrichardson/session-queue/issues/159)): the app's files are now in `.cq` in the home folder, as TOML: `watchers.toml` (`version = 1`), `tray.toml` (was `settings.json`), and `state/tray/` for `accepted.toml`, the kept copies and the log. `CQ_CONFIG_DIR` replaces `CQ_TRAY_DIR`. Where this page names `%APPDATA%\cq-tray`, `watchers.json` version 2, `accepted.json`, `settings.json` or `CQ_TRAY_DIR`, read the new names. Current behaviour: [cq-tray](../TRAY.md).

## Problem

Codex, Antigravity CLI and dispatch watchers run outside any chat, as loose terminal processes or from [`start-watchers.ps1`](../WATCHERS.md). They stop when the window closes, at sign-out and at every restart. Nothing restarts a watcher that exits.

Seen 9 to 11 Dec 2026: a Codex chat unloads or hits its usage limit. The watcher keeps queueing checks, but no turn starts, and tasks wait. `--codex-resume` (1.18.0) can load an unloaded chat, but only while a Codex app-server runs ([Codex setup](../agents/CODEX.md#if-a-wake-does-not-start-a-turn)).

Claude Code inbox watchers have a different gap. A watcher killed without warning tells nobody. cq-top shows it as `STALE`, but only while someone looks.

## Users and scenarios

The user is the owner of one Windows PC that runs several agent sessions.

1. **Logon.** At logon the app starts every auto-start watcher. Nobody opens a terminal.
2. **Crash.** A Codex watcher exits 9. The app restarts it with backoff, and notifies if it keeps failing.
3. **Dead inbox watcher.** The app notifies: which name, which session folder, "run /cq-start in that session".
4. **Unloaded chat.** A Codex check is not taken. The app shows it, and can keep a Codex app-server running for `--codex-resume`.
5. **Glance.** The tray icon colour says fine, attention or PAUSE.

## Scope: own or supervise

| Watcher kind | Command | App role |
| --- | --- | --- |
| Codex | `cq watch --to-codex THREAD` | **Own**: start, stop, restart |
| Antigravity CLI | `cq watch --to-agy ID` | **Own** |
| Antigravity broker | `--to-agy --agy-broker` | **Own**, but never auto-restart after exit 11 or 5 (a job needs review) |
| Codex dispatch | `cq dispatch` | **Own** (phase 2), never auto-restart after 70 or 5 |
| Codex app-server | `codex app-server --listen unix://` | **Own** as a helper (phase 2, opt-in) |
| Claude Code inbox / monitor | `cq watch --to-inbox` | **Supervise**: status only, say which session must re-arm |
| Antigravity session | `cq watch --to-agy-session` | **Supervise**: the open session starts it; it needs that session's process and address |

Inbox watchers need `CLAUDE_CODE_MESSAGING_SOCKET` and `CLAUDE_CODE_MESSAGING_TOKEN` from the session itself, so an outside process cannot start them. Session-mode watchers check the process that launched them, so the same applies.

## Watchers config (draft)

Extend the existing `watchers.json` format from [WATCHERS.md](../WATCHERS.md), in a new file in `%APPDATA%\cq-tray` (owner decision 1). The script keeps its own `watchers.json`.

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
      "autostart": true, "restart": "on-failure" }
  ],
  "helpers": [
    { "kind": "codex-app-server", "bin": "C:/.../codex.exe", "autostart": false }
  ]
}
```

- `restart`: `never`, `on-failure` (default) or `always`.
- `autostart`: start at app start. Default `true`, as `enabled` today.
- Executable paths (`cq`, `bin`) are required on every entry and must be absolute. The app always passes `--codex-bin` or `--agy-bin`, so `cq` never looks one up on `PATH`, and a planted `codex.exe` earlier on `PATH` is not run.
- The app never puts message text in a prompt; `prompt` stays a fixed string.
- The notification times (`stale_after_s`, `waiting_after_m`) moved to the app's `settings.json` (phase 1 plan, S13), because they name no program. `watchers.json` has no `notify` field.

**Where it lives.** Recommended: `%APPDATA%\cq-tray\watchers.json`, outside the queue root. The queue root is writable by every session (see Security). The app can import an existing `watchers.json` from the root once.

## Process model

- **Start at logon.** A per-user `HKCU\...\Run` entry, toggled in Settings. Not a Windows service: watchers need the user's Codex and `agy` sign-ins and environment.
- **Children.** The app starts each owned watcher with no console window, captures stdout and stderr, and puts it in a Job Object. The app owns only the watchers that it started in this run. When the app quits, they stop (owner decision 3).
- **Start.** Run `cq watch` without `--takeover`, also at app start: the app takes over no watcher by itself (owner decision 2). If it exits 5 at once, another process holds the name: show "held elsewhere" and do not retry. The owner resolves the conflict, for example by stopping the other watcher. **Take over** is a button that the owner presses, which runs with `--takeover`.
- **Restart by exit code** (codes from [Commands](../COMMANDS.md#exit-codes)):

| Exit | Meaning | App does |
| --- | --- | --- |
| 0 | `--max-seconds` or stdout closed | restart at once |
| 5 | held elsewhere, or broker records need review | stop; show "held elsewhere" or "needs review" |
| 7 | name asleep | no restart; restart when `sleep/<name>` goes |
| 9 | `codex queue` failed 4 times | restart with backoff |
| 11 | `agy` failed, other conversation, or job needs review | broker: stop, "needs review". Plain `--to-agy`: backoff, but stop on "another conversation" (from the `cq:` stderr line) |
| 64 | bad config | stop; show the `cq:` line |
| 70 | I/O error, or dispatch timeout with a task claimed | stop; link to dispatch recovery |
| none | killed | restart with backoff |

- **Backoff.** 5 s, 30 s, 2 min, 10 min, then every 30 min. Reset after 10 min of running. After 3 failures in a row, state `failing` and one notification.
- **cq sleep.** Exit 7 is not a failure. The app watches `sleep/<name>` and starts the watcher again after `cq wake`.
- **PAUSE.** Watchers keep running and announce nothing. The app changes nothing, and shows a red PAUSE banner and the red `bad` tray icon, as cq-top shows `PAUSED` in red (phase 1 decision Q2 (a), 16 Dec 2026; this replaces the grey icon of the first draft).
- **PC sleep.** After a resume, heartbeats are old for up to 30 s. The app waits 90 s after the resume event before it calls anything stale.
- **Upgrade.** When `cq status` reports `outdated`, the app offers "Restart outdated". It never replaces `cq.exe`.

## Status model

Every 2 s, and on file events, the app reads the same files as `cq status` and cq-top: `heartbeat/<name>`, `.pid`, `.watcher`, `members/`, `sleep/`, `PAUSE`, `watch-exits.log` and `.old`. For owned watchers it also has the exit code and the output lines.

States: `running`, `starting`, `backoff`, `failing`, `stopped`, `asleep`, `stale` (heartbeat over 90 s, process gone), `held elsewhere`, `needs review`, and the global `PAUSE`.

Each row shows name, kind, owner (app or session), state, heartbeat age, mode, PID, cq version (`outdated`), and the last exit.

**Notifications** (Windows toasts, each at most once per state change, can be turned off by type):

- An owned watcher is `failing`, `needs review` or `held elsewhere`.
- A supervised inbox watcher is stale for `stale_after_s`. Text: the name, the session's working folder from `members/`, and "Run /cq-start in that session".
- A Codex check was not taken (the watcher's stdout line after `--codex-check-seconds`).
- A message waits longer than `waiting_after_m`, or a task is overdue.
- PAUSE was on for over an hour.

## Relation to cq-top

Same data, different job: cq-top is for looking, the app is for keeping watchers alive. Share code through the `cq` library:

- Done in phase 0: `cq::status::read` holds the `cq status` rule (state, line and exit code), so cq and the app use one liveness rule. cq-top does not use it yet; it can move to it later.
- Done in phase 0: `cq::exitlog::read_all` and `parse_line` read `watch-exits.log`, and `reason_kind` folds a reason. cq-top uses them.
- The app links the `cq` crate for reading only. It runs `cq.exe` for every action, so exit codes and locks behave as documented.

## Platform and toolkit

Windows first, in Rust, as `tools/cq-tray` in the workspace.

| Option | For | Against |
| --- | --- | --- |
| **A. `tray-icon` + `eframe`/egui** | Pure Rust; no web code or IPC surface; small; fits `cargo` checks | Plain look; tray and window loop need a spike |
| B. `tray-icon` + `wry` (WebView2) | HTML UI; could reuse cq-top's HTML export | A web IPC bridge that starts processes; WebView2 runtime |
| C. Tauri 2 | Tray, autostart and toast plugins ready | Large dependency tree, its own build and config; heavy for one window |

**Recommendation: A.** Toasts through `tauri-winrt-notification` or `notify-rust`. Fall back to B if the egui window is too limited.

`tray-icon` needs GTK libraries on Linux, which CI builds. Make `cq-tray` a workspace member that is not a default member, or build it on Windows only, until Linux support is wanted.

## Security

- **The config runs programs.** `cq`, `bin` and the app-server entry name executables that the app starts at every logon. Anyone who can write the file can run code as the owner. So the file does not live in the queue root, which [SECURITY.md](../../SECURITY.md) says is not a trust boundary.
- `%APPDATA%\cq-tray` is still writable by any unsandboxed process of the same user. This is a guard rail, not a boundary: keep agent workspaces and sandbox write grants away from it.
- **Change check** (phase 1, before autostart is turned on). The app stores a hash of the config it last accepted. If the file changes on disk, it starts nothing from the change until the owner accepts it in the window, with a diff of the executable paths. The hash is just as writable, so this catches mistakes and careless agents, not a determined process.
- Absolute executable paths only. Start with separate arguments, never through a shell. Never take prompts, paths or IDs from queue messages or control files. Logs keep `cq:` lines and exit codes, never message text.
- No queue writes in the MVP: no `PAUSE`, `sleep` or `wake` buttons.

## Phased plan

| Phase | Content | Size |
| --- | --- | --- |
| 0 | Move status rule and exit-log parser into the `cq` library; toolkit spike (tray, window, toast on Windows 11) | S, 1 to 2 days |
| 1 MVP | Read config; own `--to-codex` and `--to-agy`; restart policy; tray menu; watcher list; detail with exits; supervise inbox and session watchers; stale and failing toasts; config change check, before autostart is turned on; start at logon | M, about 1 to 2 weeks |
| 2 | Add/edit form; broker and dispatch; Codex app-server helper; not-taken and waiting toasts | M |
| 3 | macOS and Linux; retire or slim `start-watchers.ps1`; optional owner actions (PAUSE, wake) | L |

### Phase 0 spike result

- Library moves: done; `cq status` and cq-top output are unchanged. One exception: cq-top now reads `watch-exits.log` times with the shared RFC 3339 parser, so only a hand-edited, non-standard time parses differently.
- Toolkit spike: built on Windows 11 on 14 Dec 2026 (`tools/cq-tray`: `tray-icon` 0.25, `eframe` 0.36 with the glow renderer, `tauri-winrt-notification` 0.8). The code compiled as first written. `cargo clippy -p cq-tray --all-targets -- -D warnings` passes, and a release build works. Run live by the owner on 15 Dec 2026 (see the live check below).
- The status list (`tools/cq-tray/src/rows.rs`) lists only names with a member record in `members/`, and the window says so. A watcher without a member record is not listed. An error listing `members/` shows as an error, not as an empty list. A member record that cannot be read gives no row, and the window shows "N member records could not be read" (`cq::members::members_checked`, phase 1 S1). It has unit tests on a temporary queue root, made with `Root::at`, so they never read `CQ_ROOT`. The tray, the window and the toast have no automated tests.
- Scan thread: the window reads the root on its own thread, because `cq status` waits about 0.5 s on each lock file that does not parse, so many names can block the tray for seconds. At most one scan runs at a time; asks that come in during a scan give at most one more. The result comes back by channel and wakes egui. Quit does not wait for a running scan. The window asks for a scan every 2 s. If the scan thread ends (a panic in a read), the window shows "The status reader stopped: …" and starts a new thread, at most once per minute (`tools/cq-tray/src/scan.rs`, phase 1 S1). The root is chosen once at start; each scan reads that root.
- CI: `cq-tray` is not a default member, so CI's `cargo build`, `clippy` and `test` skip it; `cargo fmt --all` covers it. Its dependencies are Windows only, and on other platforms it builds a stub `main`, so a `--workspace` build there should not need GTK. That is not yet checked on Linux or macOS.
- Loop design in the spike: the tray's menu and click handlers send to a channel and call `request_repaint`. eframe 0.36 then calls `App::logic` even while the window is hidden, and `logic` shows the window, sends the toast or quits. The close button hides the window; only **Quit** ends the app.
- Live check (owner, 15 Dec 2026, Windows 11, the 14 Dec build): the window opened and listed all 21 member names with the right state; two `stopped` rows matched `cq status`. **Test toast** showed a Windows notification. **Quit** ended the app. The toast's sender shows as "Windows PowerShell", because the spike uses PowerShell's app ID; phase 1 needs cq-tray's own app ID ([#63](https://github.com/niklasrichardson/session-queue/issues/63)).

## Owner decisions (11 Dec 2026, decision 2 changed 14 Dec 2026)

1. **Config place** (changed 31 Dec 2026, #159: `watchers.toml` in `.cq` in the home folder). A new file in `%APPDATA%\cq-tray`. The queue root is not a trust boundary, and the config names programs to run. `start-watchers.ps1` keeps its own `watchers.json`.
2. **No takeover at start** (changed 14 Dec 2026, replacing "at start, the app takes over only watchers that it started in its last run"). At start, the app takes over no watcher. It starts each configured watcher normally, without `--takeover`. If the name is already in use (cq exits 5), it shows the conflict, and the owner resolves it. Reason: a takeover by a remembered PID and by name could stop an independent watcher that took the name after the old one exited.
3. **Quit.** When the app quits, it stops the watchers that it owns: the ones that it started in this run.
4. **App-server.** Not in phase 1. Reconsider in phase 2 once the unloaded-Desktop-chat resume is verified.
5. **Queue writes.** None in the MVP: no `PAUSE`, `sleep` or `wake` actions.
6. **Dispatch.** Not in the MVP; it stays in phase 2.
