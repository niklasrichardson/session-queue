//! cq-tray's library. The pure modules have no window, tray or process
//! code, so they build and test on every platform. `supervisor` starts
//! processes on Windows only; its command, line filter and log build
//! everywhere. `import` turns `start-watchers.ps1`'s config into the
//! app's. `list` and `detail` hold the main window's rules, and
//! `tray` the tray icon's and menu's, `notify` the toasts', and `settings`
//! the app's settings and Start at logon's; the window, tray and toasts
//! that show them, the registry, and the app itself (`main.rs`), are
//! Windows only for now.

pub mod appdir;
pub mod check;
pub mod config;
pub mod detail;
pub mod import;
pub mod list;
pub mod model;
pub mod notify;
pub mod owned;
pub mod policy;
pub mod settings;
pub mod supervisor;
pub mod tray;
