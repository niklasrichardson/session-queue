//! cq-tray's pure modules: no window, tray or process code, so they build
//! and test on every platform. The app itself (`main.rs`) is Windows only
//! for now.

pub mod appdir;
pub mod check;
pub mod config;
pub mod model;
pub mod policy;
