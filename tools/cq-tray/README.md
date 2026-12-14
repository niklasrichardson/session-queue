# cq-tray

Phase 0 spike of the cq tray app (issue #63, design in [docs/design/tray-app.md](../../docs/design/tray-app.md)). Windows only.

It shows a tray icon with **Open**, **Test toast** and **Quit**, and a window that lists the watcher names in the queue root with their `cq status` state. It only reads the queue root (`CQ_ROOT`, or cq's default). It never starts, stops or takes over a watcher.

```bash
cargo run -p cq-tray
```

Closing the window hides it; the app keeps running in the tray until **Quit**.
