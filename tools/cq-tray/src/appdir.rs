//! The app's files in the settings folder (`cq::settings_dir`: `.cq` in
//! the home folder, or `CQ_CONFIG_DIR`, which tests and live checks set).
//!
//! The settings folder holds what the owner edits: `watchers.toml` and
//! `tray.toml`. The state folder, `state/tray` in it, holds what the app
//! writes for itself: `accepted.toml`, `watchers.rejected-*.toml`,
//! `watchers.before-import-*.toml` and the log.
//! Neither is ever inside the queue root: the config names programs to
//! run, and the queue root is not a trust boundary.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use cq::settings_dir;

/// The variable that `CQ_CONFIG_DIR` replaced.
const OLD_ENV: &str = "CQ_TRAY_DIR";

/// The app's two folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDir {
    /// The settings folder.
    config: PathBuf,
    /// The state folder.
    state: PathBuf,
}

impl AppDir {
    /// The folders in the settings folder that `cq::settings_dir` finds.
    /// An error if only the old `CQ_TRAY_DIR` is set.
    pub fn from_env() -> Result<Self, String> {
        check_old_variable(
            std::env::var_os(OLD_ENV),
            std::env::var_os(settings_dir::ENV),
        )?;
        settings_dir::find().map(Self::at)
    }

    /// The folders in the settings folder `dir`.
    pub fn at(dir: PathBuf) -> Self {
        Self {
            state: dir.join("state").join("tray"),
            config: dir,
        }
    }

    /// The settings folder: the config and the settings.
    pub fn config_dir(&self) -> &Path {
        &self.config
    }

    /// The state folder: the accepted copy, the kept copies and the log.
    /// It is also the working folder of a `codex` watcher without `cwd`:
    /// not the settings folder, which holds other programs' files too.
    pub fn state_dir(&self) -> &Path {
        &self.state
    }

    /// The watchers config that the owner edits.
    pub fn watchers(&self) -> PathBuf {
        self.config.join("watchers.toml")
    }

    /// The copy of the config that the owner last accepted.
    pub fn accepted(&self) -> PathBuf {
        self.state.join("accepted.toml")
    }

    /// Where **Revert** keeps an edited config that it replaced, so a hand
    /// edit is never lost: `watchers.rejected-STAMP.toml`, one per revert.
    pub fn rejected(&self, stamp: &str) -> PathBuf {
        self.state.join(format!("watchers.rejected-{stamp}.toml"))
    }

    /// Where **Import** keeps the `watchers.toml` that it replaced, if the
    /// owner confirmed: `watchers.before-import-STAMP.toml`.
    pub fn before_import(&self, stamp: &str) -> PathBuf {
        self.state
            .join(format!("watchers.before-import-{stamp}.toml"))
    }

    /// The app's own settings.
    pub fn settings(&self) -> PathBuf {
        self.config.join("tray.toml")
    }

    /// Refuse folders inside the queue root `root`: every session can
    /// write there, and the config names programs to run. The state folder
    /// is checked too, since a link can lead it elsewhere.
    pub fn check_outside(&self, root: &Path) -> Result<(), String> {
        settings_dir::check_outside(&self.config, root)?;
        settings_dir::check_outside(&self.state, root)
    }
}

/// Refuse to go on with `CQ_TRAY_DIR` set and `CQ_CONFIG_DIR` not, given
/// their values: a test command from before the change would otherwise use
/// the real settings folder. An empty variable counts as unset.
fn check_old_variable(old: Option<OsString>, new: Option<OsString>) -> Result<(), String> {
    let set = |v: Option<OsString>| v.is_some_and(|v| !v.is_empty());
    if set(old) && !set(new) {
        return Err(format!(
            "{OLD_ENV} is set, but the app no longer reads it; set {} instead, or unset {OLD_ENV} to use the default settings folder",
            settings_dir::ENV
        ));
    }
    Ok(())
}

/// Write `bytes` to `path`, one of the files above, through a temporary
/// file in the same folder and a rename, so a reader sees the old file or
/// the new one, never part of one. Makes the folder if it is missing.
pub(crate) fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        settings_dir::create(dir)?;
    }
    cq::fsutil::write_durable(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_files_and_folders() {
        let t = tempfile::tempdir().unwrap();
        let dir = AppDir::at(t.path().to_owned());
        let state = t.path().join("state").join("tray");
        assert_eq!(dir.config_dir(), t.path());
        assert_eq!(dir.state_dir(), state);
        assert_eq!(dir.watchers(), t.path().join("watchers.toml"));
        assert_eq!(dir.settings(), t.path().join("tray.toml"));
        assert_eq!(dir.accepted(), state.join("accepted.toml"));
        assert_eq!(
            dir.rejected("20261216T101500Z"),
            state.join("watchers.rejected-20261216T101500Z.toml")
        );
        assert_eq!(
            dir.before_import("20261216T101500Z"),
            state.join("watchers.before-import-20261216T101500Z.toml")
        );
    }

    #[test]
    fn the_old_variable_alone_is_an_error_that_names_the_new_one() {
        let v = |v: &str| Some(OsString::from(v));
        for new in [None, v("")] {
            let e = check_old_variable(v("C:/test/app"), new).unwrap_err();
            assert!(e.starts_with("CQ_TRAY_DIR is set"), "{e}");
            assert!(e.contains("set CQ_CONFIG_DIR instead"), "{e}");
        }
        for (old, new) in [
            (None, None),
            (v(""), None),
            (None, v("C:/test/config")),
            (v("C:/test/app"), v("C:/test/config")),
        ] {
            check_old_variable(old, new).unwrap();
        }
    }

    #[test]
    fn a_settings_folder_inside_the_queue_root_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let e = AppDir::at(root.join(".cq"))
            .check_outside(&root)
            .unwrap_err();
        assert!(e.contains("is inside the queue root"), "{e}");
        AppDir::at(t.path().join(".cq"))
            .check_outside(&root)
            .unwrap();
    }

    #[test]
    fn a_state_folder_that_links_into_the_queue_root_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        let config = t.path().join(".cq");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&config).unwrap();
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&root, config.join("state"));
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(&root, config.join("state"));
        if made.is_err() {
            eprintln!("skipped: this account cannot make a folder link");
            return;
        }
        let e = AppDir::at(config).check_outside(&root).unwrap_err();
        assert!(e.contains("is inside the queue root"), "{e}");
    }

    #[test]
    fn write_makes_the_missing_folder() {
        let t = tempfile::tempdir().unwrap();
        let dir = AppDir::at(t.path().join(".cq"));
        write(&dir.accepted(), b"x").unwrap();
        assert_eq!(std::fs::read(dir.accepted()).unwrap(), b"x");
    }
}
