//! The app folder: where cq-tray keeps its files.
//!
//! `%APPDATA%\cq-tray` holds `watchers.json`, `accepted.json`,
//! `watchers.rejected-*.json` and `settings.json`; `%LOCALAPPDATA%\cq-tray`
//! holds the log. `CQ_TRAY_DIR` replaces both with one folder, for tests
//! and live checks on a test root.
//! It is never inside the queue root: the config names programs to run, and
//! the queue root is not a trust boundary.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The environment variable that replaces both folders.
pub const ENV: &str = "CQ_TRAY_DIR";
/// The folder name under `%APPDATA%` and `%LOCALAPPDATA%`.
const FOLDER: &str = "cq-tray";

/// The app's two folders. They are the same folder under `CQ_TRAY_DIR`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDir {
    /// The config, the accepted copy and the settings.
    config: PathBuf,
    /// The log.
    log: PathBuf,
}

impl AppDir {
    /// The folders from `CQ_TRAY_DIR`, else from `APPDATA` and
    /// `LOCALAPPDATA`.
    pub fn from_env() -> Result<Self, String> {
        Self::resolve(
            std::env::var_os(ENV),
            std::env::var_os("APPDATA"),
            std::env::var_os("LOCALAPPDATA"),
        )
    }

    /// The folders from the given variable values. An empty value counts as
    /// unset. Each folder must be an absolute path, so the app never reads a
    /// config relative to the folder it was started in.
    pub fn resolve(
        tray_dir: Option<OsString>,
        appdata: Option<OsString>,
        localappdata: Option<OsString>,
    ) -> Result<Self, String> {
        if let Some(dir) = set(tray_dir) {
            let dir = absolute(ENV, dir)?;
            return Ok(Self::at(dir));
        }
        let config = set(appdata).ok_or("APPDATA is not set; set CQ_TRAY_DIR instead")?;
        let log = set(localappdata).ok_or("LOCALAPPDATA is not set; set CQ_TRAY_DIR instead")?;
        Ok(Self {
            config: absolute("APPDATA", config)?.join(FOLDER),
            log: absolute("LOCALAPPDATA", log)?.join(FOLDER),
        })
    }

    /// One folder for everything, as under `CQ_TRAY_DIR`.
    pub fn at(dir: PathBuf) -> Self {
        Self {
            config: dir.clone(),
            log: dir,
        }
    }

    /// The folder of the config, the accepted copy and the settings. It is
    /// also the working folder of a `codex` watcher without `cwd`.
    pub fn config_dir(&self) -> &Path {
        &self.config
    }

    /// The folder of the log.
    pub fn log_dir(&self) -> &Path {
        &self.log
    }

    /// The watchers config that the owner edits.
    pub fn watchers(&self) -> PathBuf {
        self.config.join("watchers.json")
    }

    /// The copy of the config that the owner last accepted.
    pub fn accepted(&self) -> PathBuf {
        self.config.join("accepted.json")
    }

    /// Where **Revert** keeps an edited config that it replaced, so a hand
    /// edit is never lost: `watchers.rejected-STAMP.json`, one per revert.
    pub fn rejected(&self, stamp: &str) -> PathBuf {
        self.config.join(format!("watchers.rejected-{stamp}.json"))
    }

    /// The app's own settings.
    pub fn settings(&self) -> PathBuf {
        self.config.join("settings.json")
    }

    /// Refuse folders inside the queue root `root`, or the root itself:
    /// every session can write there, and the config names programs to
    /// run. Both sides are compared as resolved paths, so a link or a
    /// different spelling does not hide it.
    pub fn check_outside(&self, root: &Path) -> Result<(), String> {
        let root = resolved(root);
        for dir in [&self.config, &self.log] {
            if resolved(dir).starts_with(&root) {
                return Err(format!(
                    "the app folder {} is inside the queue root {}; set {ENV} to a folder outside it",
                    dir.display(),
                    root.display()
                ));
            }
        }
        Ok(())
    }
}

/// `path` with its longest existing part resolved by the file system, and
/// the rest, which does not exist yet, added back as written.
fn resolved(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut head = path;
    loop {
        if let Ok(real) = head.canonicalize() {
            return rest.iter().rev().fold(real, |p, part| p.join(part));
        }
        match (head.parent(), head.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                head = parent;
            }
            _ => return path.to_owned(),
        }
    }
}

/// `value`, unless it is unset or empty.
fn set(value: Option<OsString>) -> Option<OsString> {
    value.filter(|v| !v.is_empty())
}

fn absolute(var: &str, value: OsString) -> Result<PathBuf, String> {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!(
            "{var} must be an absolute path: {}",
            path.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(s: &Path) -> Option<OsString> {
        Some(s.as_os_str().to_owned())
    }

    #[test]
    fn tray_dir_replaces_both_folders() {
        let t = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let dir = AppDir::resolve(os(t.path()), os(other.path()), os(other.path())).unwrap();
        assert_eq!(dir.config_dir(), t.path());
        assert_eq!(dir.log_dir(), t.path());
        assert_eq!(dir.watchers(), t.path().join("watchers.json"));
        assert_eq!(dir.accepted(), t.path().join("accepted.json"));
        assert_eq!(dir.settings(), t.path().join("settings.json"));
        assert_eq!(
            dir.rejected("20261216T101500Z"),
            t.path().join("watchers.rejected-20261216T101500Z.json")
        );
    }

    #[test]
    fn appdata_and_localappdata_get_a_cq_tray_folder() {
        let roaming = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let dir = AppDir::resolve(None, os(roaming.path()), os(local.path())).unwrap();
        assert_eq!(dir.config_dir(), roaming.path().join("cq-tray"));
        assert_eq!(dir.log_dir(), local.path().join("cq-tray"));
        assert_eq!(dir.watchers(), roaming.path().join("cq-tray/watchers.json"));
    }

    #[test]
    fn an_empty_tray_dir_counts_as_unset() {
        let roaming = tempfile::tempdir().unwrap();
        let dir = AppDir::resolve(
            Some(OsString::new()),
            os(roaming.path()),
            os(roaming.path()),
        )
        .unwrap();
        assert_eq!(dir.config_dir(), roaming.path().join("cq-tray"));
    }

    #[test]
    fn a_relative_folder_is_an_error() {
        let e = AppDir::resolve(Some("rel/dir".into()), None, None).unwrap_err();
        assert!(e.starts_with("CQ_TRAY_DIR must be an absolute path"), "{e}");
        let local = tempfile::tempdir().unwrap();
        let e = AppDir::resolve(None, Some("rel".into()), os(local.path())).unwrap_err();
        assert!(e.starts_with("APPDATA must be an absolute path"), "{e}");
    }

    #[test]
    fn an_app_folder_inside_the_queue_root_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        std::fs::create_dir(&root).unwrap();
        // The root itself, a folder in it that does not exist yet, and the
        // same folder spelt with `..`.
        for dir in [
            root.clone(),
            root.join("cq-tray"),
            root.join("x").join("..").join("cq-tray"),
        ] {
            let e = AppDir::at(dir).check_outside(&root).unwrap_err();
            assert!(e.contains("is inside the queue root"), "{e}");
        }
        // Only the log folder inside the root.
        let roaming = t.path().join("roaming");
        let dir = AppDir::resolve(None, os(&roaming), os(&root)).unwrap();
        assert!(dir.check_outside(&root).is_err());
    }

    #[test]
    fn an_app_folder_beside_the_queue_root_is_allowed() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        std::fs::create_dir(&root).unwrap();
        AppDir::at(t.path().join("app"))
            .check_outside(&root)
            .unwrap();
        // A name that only starts with the root's name is not inside it.
        AppDir::at(t.path().join("root-tray"))
            .check_outside(&root)
            .unwrap();
        // A queue root that does not exist yet.
        AppDir::at(t.path().join("app"))
            .check_outside(&t.path().join("gone"))
            .unwrap();
    }

    #[test]
    fn a_missing_variable_is_an_error() {
        let roaming = tempfile::tempdir().unwrap();
        let e = AppDir::resolve(None, None, os(roaming.path())).unwrap_err();
        assert!(e.contains("APPDATA is not set"), "{e}");
        let e = AppDir::resolve(None, os(roaming.path()), None).unwrap_err();
        assert!(e.contains("LOCALAPPDATA is not set"), "{e}");
    }
}
