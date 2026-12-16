# cq-tray

The cq tray app (issue #63, design in [docs/design/tray-app.md](../../docs/design/tray-app.md), phase 1 plan in [docs/design/tray-app-phase1.md](../../docs/design/tray-app-phase1.md)). Windows only. Phase 1 is being built; this is not a release.

It shows a tray icon with **Open**, **Test toast** and **Quit**, and a window that lists the watcher names in the queue root with their `cq status` state. It only reads the queue root (`CQ_ROOT`, or cq's default). It never starts, stops or takes over a watcher yet.

```bash
cargo run -p cq-tray
```

Closing the window hides it; the app keeps running in the tray until **Quit**.

## Layout

- `src/lib.rs`: the pure modules, with no window, tray or process code. They build and test on every platform, so CI runs their tests on Linux and macOS too.
- `src/main.rs`, `rows.rs`, `scan.rs`: the app, Windows only. Other platforms build a stub `main`.

## App folder

`%APPDATA%\cq-tray` holds `watchers.json`; `%LOCALAPPDATA%\cq-tray` will hold the log. `CQ_TRAY_DIR`, an absolute path, replaces both with one folder. Use it for tests and live checks, so the real app folder stays untouched.

## Config

`watchers.json` version 2 lists the watchers that the app will own. The window reads it once at start and shows one line: how many watchers it lists, "No watchers config yet", or the first error. Nothing starts from it yet.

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
