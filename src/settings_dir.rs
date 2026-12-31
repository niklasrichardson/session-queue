//! The settings folder: one folder in the user's home for the settings of
//! cq's programs, the same place on every system.
//!
//! It is `.cq` in the home folder, or the folder in `CQ_CONFIG_DIR`. `cq`
//! itself reads nothing there: its `config.toml` is in the queue root.
//! Each program names its own files in it.
//!
//! The folder must be outside the queue root: a program's settings can
//! name programs to run, and every session can write to the queue root.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// The environment variable that replaces the default folder.
pub const ENV: &str = "CQ_CONFIG_DIR";
/// The folder's name in the home folder.
const FOLDER: &str = ".cq";

/// The settings folder: `CQ_CONFIG_DIR`, else `.cq` in the home folder.
/// It may not exist yet; `create` makes it.
pub fn find() -> Result<PathBuf, String> {
    resolve(std::env::var_os(ENV), crate::codex::home_dir())
}

/// The settings folder for the given values of `CQ_CONFIG_DIR` and the
/// home folder. An empty variable counts as unset. The folder must be an
/// absolute path, so a program never reads settings relative to the folder
/// it was started in.
pub fn resolve(config_dir: Option<OsString>, home: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(dir) = config_dir.filter(|v| !v.is_empty()) {
        let dir = PathBuf::from(dir);
        return if dir.is_absolute() {
            Ok(dir)
        } else {
            Err(format!("{ENV} must be an absolute path: {}", dir.display()))
        };
    }
    match home {
        Some(home) if home.is_absolute() => Ok(home.join(FOLDER)),
        _ => Err(format!("no home folder found; set {ENV} instead")),
    }
}

/// Create `dir`, the settings folder or a folder in it, with any missing
/// parents. On Unix only the owner can enter the folders it makes (mode
/// 0700); a folder that exists keeps its mode. Check `check_outside`
/// first.
pub fn create(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Refuse `dir`, the settings folder or a folder in it, if it is inside
/// the queue root `root` or is the root itself. Both are compared as
/// resolved paths, so a link or a different spelling does not hide it. On
/// Windows and macOS, whose file systems ignore case by default, the
/// comparison ignores case too: a root that does not exist yet is not
/// resolved, so its case may differ from the folder's.
pub fn check_outside(dir: &Path, root: &Path) -> Result<(), String> {
    let root = resolved(root);
    if inside(&resolved(dir), &root) {
        return Err(format!(
            "the settings folder {} is inside the queue root {}; set {ENV} to a folder outside it",
            dir.display(),
            root.display()
        ));
    }
    Ok(())
}

/// `path`, absolute, resolved one part at a time: each part that exists
/// by the file system (links followed), each that does not by name, with
/// `..` going up one. So `root/new/../app` under a linked `root` (macOS
/// `/var` is a link to `/private/var`) resolves like `root/app`, and a
/// link after a missing part, as in `t/new/../link/app`, is followed too.
fn resolved(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let mut real = PathBuf::new();
    for part in path.components() {
        let next = real.join(part);
        match part {
            // A drive prefix alone (`C:`) names a current folder: wait for
            // the root after it.
            Component::Prefix(_) => real = next,
            Component::CurDir => {}
            _ => match next.canonicalize() {
                Ok(path) => real = path,
                Err(_) if part == Component::ParentDir => {
                    real.pop();
                }
                Err(_) => real = next,
            },
        }
    }
    real
}

/// Whether `dir` is `root` or inside it, both resolved. Without case on
/// Windows and macOS. A case-sensitive macOS volume could then refuse a
/// folder that differs from the root only in case; that refusal is safe,
/// and the error names `CQ_CONFIG_DIR` to move it.
fn inside(dir: &Path, root: &Path) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
        lower(dir).starts_with(lower(root))
    } else {
        dir.starts_with(root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variable_replaces_the_home_folder() {
        let t = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let dir = resolve(
            Some(t.path().as_os_str().to_owned()),
            Some(home.path().to_owned()),
        );
        assert_eq!(dir.unwrap(), t.path());
    }

    #[test]
    fn unset_or_empty_gives_dot_cq_in_the_home_folder() {
        let home = tempfile::tempdir().unwrap();
        for var in [None, Some(OsString::new())] {
            let dir = resolve(var, Some(home.path().to_owned())).unwrap();
            assert_eq!(dir, home.path().join(".cq"));
        }
        // Finding it does not make it.
        assert!(!home.path().join(".cq").exists());
    }

    #[test]
    fn a_relative_folder_is_an_error() {
        let home = tempfile::tempdir().unwrap();
        let e = resolve(Some("rel/dir".into()), Some(home.path().to_owned())).unwrap_err();
        assert_eq!(e, "CQ_CONFIG_DIR must be an absolute path: rel/dir");
    }

    #[test]
    fn no_home_folder_is_an_error_that_names_the_variable() {
        for home in [None, Some(PathBuf::new()), Some("rel".into())] {
            let e = resolve(None, home).unwrap_err();
            assert_eq!(e, "no home folder found; set CQ_CONFIG_DIR instead");
        }
    }

    #[test]
    fn create_makes_the_folder_and_its_parents_and_accepts_one_that_exists() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join(".cq").join("state").join("app");
        create(&dir).unwrap();
        create(&dir).unwrap();
        assert!(dir.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&t.path().join(".cq")), 0o700);
            assert_eq!(mode(&dir), 0o700);
            // One that exists keeps its mode.
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750)).unwrap();
            create(&dir).unwrap();
            assert_eq!(mode(&dir), 0o750);
        }
    }

    #[test]
    fn a_folder_inside_the_queue_root_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        std::fs::create_dir(&root).unwrap();
        // The root itself, a folder in it that does not exist yet, and the
        // same folder spelt with `..`.
        for dir in [
            root.clone(),
            root.join(".cq"),
            root.join("x").join("..").join(".cq"),
        ] {
            let e = check_outside(&dir, &root).unwrap_err();
            assert!(e.contains("is inside the queue root"), "{e}");
            assert!(e.contains("set CQ_CONFIG_DIR"), "{e}");
        }
    }

    /// Make `link` a link to the folder `target`. False where that needs
    /// rights the test does not have (Windows without Developer Mode or
    /// admin).
    fn link_dir(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(target, link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(target, link);
        made.is_ok()
    }

    #[test]
    fn a_folder_under_a_linked_queue_root_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let real = t.path().join("real");
        let link = t.path().join("link");
        std::fs::create_dir(&real).unwrap();
        if !link_dir(&real, &link) {
            eprintln!("skipped: this account cannot make a folder link");
            return;
        }
        // The root by one name and the settings folder, which does not
        // exist yet, by the other; also spelt with `..` through a missing
        // folder.
        for (root, dir) in [
            (&link, real.join(".cq")),
            (&real, link.join(".cq")),
            (&link, link.join("x").join("..").join(".cq")),
            (&real, link.join("x").join("..").join(".cq")),
            // A link after a missing part.
            (
                &real,
                t.path().join("x").join("..").join("link").join(".cq"),
            ),
        ] {
            let e = check_outside(&dir, root).unwrap_err();
            assert!(e.contains("is inside the queue root"), "{dir:?}: {e}");
        }
        // Beside the linked root: allowed.
        check_outside(&t.path().join("app"), &link).unwrap();
        check_outside(&link.join("..").join("app"), &real).unwrap();
    }

    #[test]
    fn a_root_that_does_not_exist_yet_is_compared_by_case_where_case_is_ignored() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("Root");
        let result = check_outside(&t.path().join("root").join(".cq"), &root);
        if cfg!(any(windows, target_os = "macos")) {
            let e = result.unwrap_err();
            assert!(e.contains("is inside the queue root"), "{e}");
        } else {
            // Linux: two different folders.
            result.unwrap();
        }
    }

    #[test]
    fn a_folder_beside_the_queue_root_is_allowed() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        std::fs::create_dir(&root).unwrap();
        check_outside(&t.path().join(".cq"), &root).unwrap();
        // A name that only starts with the root's name is not inside it.
        check_outside(&t.path().join("root-tray"), &root).unwrap();
        // A queue root that does not exist yet.
        check_outside(&t.path().join(".cq"), &t.path().join("gone")).unwrap();
    }
}
