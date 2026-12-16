# cq-tray

The cq tray app (issue #63, design in [docs/design/tray-app.md](../../docs/design/tray-app.md), phase 1 plan in [docs/design/tray-app-phase1.md](../../docs/design/tray-app-phase1.md)). Windows only. Phase 1 is being built; this is not a release.

It shows a tray icon with **Open**, **Test toast** and **Quit**, and a window that lists the watcher names in the queue root with their `cq status` state. It only reads the queue root (`CQ_ROOT`, or cq's default). It writes only in the app folder, when you accept or revert a config change. It never starts, stops or takes over a watcher yet.

```bash
cargo run -p cq-tray
```

Closing the window hides it; the app keeps running in the tray until **Quit**.

## Layout

- `src/lib.rs`: the pure modules, with no window, tray or process code. They build and test on every platform, so CI runs their tests on Linux and macOS too.
- `src/main.rs`, `rows.rs`, `scan.rs`, `ui/`: the app, Windows only. Other platforms build a stub `main`.

## App folder

`%APPDATA%\cq-tray` holds `watchers.json`, `accepted.json` and the `watchers.rejected-*.json` files; `%LOCALAPPDATA%\cq-tray` will hold the log. `CQ_TRAY_DIR`, an absolute path, replaces both with one folder. Use it for tests and live checks, so the real app folder stays untouched.

## Config

`watchers.json` version 2 lists the watchers that the app will own. The window reads it at start, each time it opens, and when the file's size or time changes (checked every 2 s), and shows one line: how many watchers it lists, "No watchers config yet", the first error, or a banner when a change waits (see [Change check](#change-check)). Nothing starts from it yet.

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

Each watcher runs as `cq watch --as NAME --to-codex ID --codex-bin BIN [--codex-prompt PROMPT] [--codex-resume]`, or `cq watch --as NAME --to-agy ID --agy-bin BIN [--agy-prompt PROMPT]`, with each argument passed separately, never through a shell. `--takeover` is never part of it.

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
