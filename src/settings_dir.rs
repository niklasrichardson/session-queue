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
use std::io::ErrorKind;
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
/// 0700); a folder that exists keeps its mode. It is refused when it is in
/// the queue root `root`, as `check_outside` says. That is looked at again
/// afterwards: a part that did not exist at first may be a link by then.
/// After an error nothing may be written to `dir`, which may exist.
pub fn create(dir: &Path, root: &Path) -> std::io::Result<()> {
    let outside = || check_outside(dir, root).map_err(std::io::Error::other);
    outside()?;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    outside()
}

/// Refuse `dir`, the settings folder or a folder or file in it, if it is
/// inside the queue root `root` or is the root itself. Both are compared as
/// resolved paths, so a link or a different spelling does not hide it. A
/// path that cannot be resolved is refused too. On Windows and macOS, whose
/// file systems ignore case by default, the comparison ignores case too: a
/// root that does not exist yet is not resolved, so its case may differ
/// from the folder's.
pub fn check_outside(dir: &Path, root: &Path) -> Result<(), String> {
    let real = |path: &Path| {
        resolved(path).map_err(|e| {
            format!(
                "cannot tell whether {} is outside the queue root {}: {e}",
                dir.display(),
                root.display()
            )
        })
    };
    if inside(&real(dir)?, &real(root)?) {
        return Err(format!(
            "{} is inside the queue root {}; set {ENV} to a folder outside it",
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
///
/// Only a part that is really absent goes by name. A link to nothing is an
/// error, because its target can appear later, and so is a part that
/// cannot be looked at, because it can be a link.
fn resolved(path: &Path) -> Result<PathBuf, String> {
    let failed = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    let path = std::path::absolute(path).map_err(|e| failed(path, e))?;
    let mut real = PathBuf::new();
    for part in path.components() {
        let next = real.join(part);
        match part {
            // A drive prefix alone (`C:`) names a current folder: wait for
            // the root after it.
            Component::Prefix(_) => real = next,
            Component::CurDir => {}
            // No link is left in `real`, so its parent is one name less.
            Component::ParentDir => {
                real.pop();
            }
            Component::RootDir | Component::Normal(_) => match next.canonicalize() {
                Ok(path) => real = path,
                Err(e) if e.kind() == ErrorKind::NotFound => match next.symlink_metadata() {
                    Ok(_) => {
                        return Err(format!(
                            "{} is a link to something that does not exist",
                            next.display()
                        ));
                    }
                    Err(e) if e.kind() == ErrorKind::NotFound => real = next,
                    Err(e) => return Err(failed(&next, e)),
                },
                Err(e) => return Err(failed(&next, e)),
            },
        }
    }
    Ok(real)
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
        let root = t.path().join("root");
        let dir = t.path().join(".cq").join("state").join("app");
        create(&dir, &root).unwrap();
        create(&dir, &root).unwrap();
        assert!(dir.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&t.path().join(".cq")), 0o700);
            assert_eq!(mode(&dir), 0o700);
            // One that exists keeps its mode.
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750)).unwrap();
            create(&dir, &root).unwrap();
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
    fn create_makes_nothing_in_the_queue_root() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let e = create(&root.join(".cq"), &root).unwrap_err().to_string();
        assert!(e.contains("is inside the queue root"), "{e}");
        assert!(!root.join(".cq").exists());
    }

    /// The settings folder is what the queue root would be, once the target
    /// of its link exists.
    #[test]
    fn a_link_to_nothing_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("data");
        let link = t.path().join("queue");
        if !link_dir(&data, &link) {
            eprintln!("skipped: this account cannot make a folder link");
            return;
        }
        let nothing = "is a link to something that does not exist";
        let dir = data.join(".cq");
        for (dir, root) in [(&dir, &link), (&link.join(".cq"), &data)] {
            let e = check_outside(dir, root).unwrap_err();
            assert!(e.contains(nothing), "{e}");
            let e = create(dir, root).unwrap_err().to_string();
            assert!(e.contains(nothing), "{e}");
        }
        assert!(!data.exists());

        std::fs::create_dir(&data).unwrap();
        let e = check_outside(&dir, &link).unwrap_err();
        assert!(e.contains("is inside the queue root"), "{e}");
        // The root as it was given, not what the link leads to.
        assert!(
            e.contains(&format!("queue root {};", link.display())),
            "{e}"
        );
    }

    /// An error that is not "not found", on every system.
    #[test]
    fn links_in_a_circle_are_refused() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        if !link_dir(&a, &b) || !link_dir(&b, &a) {
            eprintln!("skipped: this account cannot make a folder link");
            return;
        }
        let e = check_outside(&a.join(".cq"), &t.path().join("root")).unwrap_err();
        assert!(e.starts_with("cannot tell whether"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_searched_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        let closed = t.path().join("closed");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&closed).unwrap();
        // It leads into the root, and nobody can see that.
        assert!(link_dir(&root, &closed.join("link")));
        let mode = |m| std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(m));
        mode(0o000).unwrap();
        let hidden = closed.join("link").symlink_metadata().is_err();
        let result = check_outside(&closed.join("link").join(".cq"), &root);
        mode(0o700).unwrap();
        if hidden {
            let e = result.unwrap_err();
            assert!(e.starts_with("cannot tell whether"), "{e}");
        } else {
            eprintln!("skipped: this account can search every folder");
        }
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
