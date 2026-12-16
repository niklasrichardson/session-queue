//! cq-tray's library. The pure modules have no window, tray or process
//! code, so they build and test on every platform. `supervisor` starts
//! processes on Windows only; its command, line filter and log build
//! everywhere. The app itself (`main.rs`) is Windows only for now.

pub mod appdir;
pub mod check;
pub mod config;
pub mod model;
pub mod owned;
pub mod policy;
pub mod supervisor;
