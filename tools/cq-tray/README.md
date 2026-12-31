# cq-tray

cq-tray is a Windows tray app for cq. It starts the Codex and Antigravity CLI watchers in its config, restarts them when they exit, and shows the state of every watcher in the queue root. It notifies you when a watcher fails or a Claude Code inbox watcher goes stale. It reads the queue root and writes nothing there.

Version 0.1.0, phase 1 of [issue #63](https://github.com/niklasrichardson/session-queue/issues/63). Not released yet. Windows only: on other platforms it builds a stub that says so.

How to use it, the config, the states, the toasts, Settings and how to remove it: [docs/TRAY.md](../../docs/TRAY.md). Design: [docs/design/tray-app.md](../../docs/design/tray-app.md) and the [phase 1 plan](../../docs/design/tray-app-phase1.md).

## Build

cq-tray is a workspace member, but not a default one, so a plain `cargo build` skips it. Build it from the repo root:

```bash
cargo build -p cq-tray
```

A debug build is a console program, so started outside a terminal it opens a console window. A release build (`cargo build -p cq-tray --release`) has no console window.

Checks for this crate, besides the repo's four:

```bash
cargo clippy -p cq-tray --all-targets -- -D warnings
cargo test -p cq-tray
```

## Run

```bash
cargo run -p cq-tray
```

The app shows a tray icon. A left click opens the window; a right click opens the menu. Closing the window hides it; the app runs until **Quit** in the tray menu. Quit stops the watchers that the app started.

It reads the queue root from `CQ_ROOT`, or cq's default.

## `CQ_CONFIG_DIR`

By default the app keeps its files in `.cq` in your home folder: `watchers.toml`, `tray.toml`, and `state/tray/` for the accepted copy and the log. Set `CQ_CONFIG_DIR` to an absolute path to use another folder. Use it for tests and live checks, with a test queue root in `CQ_ROOT`, so the real settings folder and queue stay untouched:

```powershell
$env:CQ_CONFIG_DIR = "E:/tray-test/config"
$env:CQ_ROOT = "E:/tray-test/root"
cargo run -p cq-tray
```

One app runs per settings folder, so a test app with its own `CQ_CONFIG_DIR` runs beside the real one. **Start at Windows logon** stays off while `CQ_CONFIG_DIR` is set.

## Layout

- `src/lib.rs`: the pure modules, with no window, tray or process code: the config, the change check, the restart policy, the row model, and the rules of the list, the detail panel, the tray, the toasts, Settings and Import. They build and test on every platform, so CI runs their tests on Linux and macOS too. `supervisor.rs` is in the library too: its process code is Windows only; its command, line filter and log build everywhere.
- `src/main.rs`, `scan.rs`, `session.rs`, `registry.rs`, `toast.rs`, `ui/`: the app, Windows only. `ui/` only draws what the pure modules say. `main.rs` only carries out what `owned.rs` decides.
