//! cq-tray's library. The pure modules have no window, tray or process
//! code, so they build and test on every platform. `supervisor` starts
//! processes on Windows only; its command, line filter and log build
//! everywhere. `list` and `detail` hold the main window's rules; the
//! window that draws them, and the app itself (`main.rs`), are Windows
//! only for now.

pub mod appdir;
pub mod check;
pub mod config;
pub mod detail;
pub mod list;
pub mod model;
pub mod owned;
pub mod policy;
pub mod supervisor;
