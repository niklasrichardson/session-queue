//! The clean-up of temporary files that a crash has left (`docs/BRIDGE.md`,
//! section 3.5). In `bridge/tmp/` every file is one. In the settings folder
//! they are next to the files that they replace, so only their names tell.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use cq::bridge::{Bridge, Folder};

use crate::files::EDITED;
use crate::keys;

const AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Delete the temporary files that are 1 day old at `now`. Returns how many.
/// A file that cannot be deleted stays for the next time.
pub fn sweep(settings: &Path, bridge: &Bridge, now: SystemTime) -> usize {
    let tmp = bridge.folder(Folder::Tmp);
    // Behind a link are the files of somebody else.
    let is_own = bridge.check_not_redirected([tmp.clone()]).is_ok();
    let in_bridge = if is_own {
        sweep_in(&tmp, now, |_| true)
    } else {
        0
    };
    let state = settings.join("state").join("bridge");
    let keys = settings.join(keys::FOLDER);
    let in_settings = [
        (settings, EDITED),
        (&state, "accepted.toml"),
        (&keys, keys::CURRENT),
        (&keys, keys::NEXT),
    ];
    let in_settings = in_settings
        .into_iter()
        .map(|(folder, file)| sweep_in(folder, now, |name| is_temporary(name, file)));
    in_bridge + in_settings.sum::<usize>()
}

/// `name` is `.FILE.PID.RANDOM.tmp`, as `fsutil::write_tmp` and
/// `private::write_tmp` make it for `file`.
fn is_temporary(name: &str, file: &str) -> bool {
    let middle = name
        .strip_prefix('.')
        .and_then(|rest| rest.strip_prefix(file)?.strip_prefix('.'))
        .and_then(|rest| rest.strip_suffix(".tmp"));
    let Some((pid, random)) = middle.and_then(|m| m.split_once('.')) else {
        return false;
    };
    let is_pid = !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit());
    is_pid && random.len() == 4 && random.bytes().all(|b| b.is_ascii_hexdigit())
}

fn sweep_in(folder: &Path, now: SystemTime, is_ours: impl Fn(&str) -> bool) -> usize {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let old = entries.filter(|entry| {
        // Not the target of a link. A time in the future is not old.
        let modified = entry
            .metadata()
            .ok()
            .filter(fs::Metadata::is_file)
            .and_then(|m| m.modified().ok());
        let age = modified.and_then(|time| now.duration_since(time).ok());
        age.is_some_and(|age| age >= AGE) && is_ours(&entry.file_name().to_string_lossy())
    });
    old.filter(|entry| fs::remove_file(entry.path()).is_ok())
        .count()
}

#[cfg(test)]
mod tests {
    use cq::fsutil;

    use super::*;
    use crate::fixtures::Setup;

    /// Write each file with this age.
    fn put(files: &[std::path::PathBuf], age: Duration) {
        for file in files {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "x").unwrap();
            fsutil::set_modified(file, SystemTime::now() - age).unwrap();
        }
    }

    #[test]
    fn only_old_temporary_files_go() {
        let setup = Setup::accepted();
        let (settings, bridge) = (setup.settings(), setup.bridge());
        let tmp = bridge.folder(Folder::Tmp);
        let old = [
            tmp.join("state.json.12.00ab.tmp"),
            tmp.join(".remotes.json.12.00ab.tmp"),
            tmp.join("whatever"),
            settings.join(".bridge.toml.12.00ab.tmp"),
            settings.join("state/bridge/.accepted.toml.12.00ab.tmp"),
            settings.join("keys/.bridge.pem.12.00ab.tmp"),
            settings.join("keys/.bridge-next.pem.12.00ab.tmp"),
        ];
        let others = [
            settings.join("config.toml"),
            settings.join("bridge.toml.12.00ab.tmp"),
            settings.join(".bridge.toml.swp"),
            settings.join(".bridge.toml.old.00ab.tmp"),
            settings.join(".config.toml.12.00ab.tmp"),
            settings.join("state/bridge/.rules.lock.12.00ab.tmp"),
            settings.join("state/.accepted.toml.12.00ab.tmp"),
            settings.join("keys/bridge.pem"),
            settings.join("keys/.bridge.pem.12.00abc.tmp"),
            settings.join("keys/mine.tmp"),
            bridge.dir().join("x.tmp"),
        ];
        put(&old, AGE - Duration::from_secs(60));
        put(&others, 2 * AGE);
        fs::create_dir(tmp.join("folder")).unwrap();
        let before = setup.content();
        assert_eq!(sweep(&settings, &bridge, SystemTime::now()), 0);
        assert!(setup.content() == before);

        put(&old, AGE);
        // With a clock that was wrong.
        let future = tmp.join("future");
        fs::write(&future, "x").unwrap();
        let later = SystemTime::now() + 2 * AGE;
        fsutil::set_modified(&future, later).unwrap();
        assert_eq!(sweep(&settings, &bridge, SystemTime::now()), old.len());
        assert!(old.iter().all(|f| !f.exists()));
        assert!(others.iter().all(|f| f.exists()));
        assert!(future.exists() && tmp.join("folder").exists());
    }

    /// The names that the programs really use.
    #[test]
    fn the_temporary_files_of_the_programs_are_known() {
        let dir = tempfile::tempdir().unwrap();
        for file in [EDITED, "accepted.toml", keys::CURRENT, keys::NEXT] {
            let tmp = fsutil::write_tmp(dir.path(), &format!(".{file}"), b"x").unwrap();
            let name = tmp.file_name().unwrap().to_str().unwrap();
            assert!(is_temporary(name, file), "{name}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn nothing_behind_a_link_goes() {
        let setup = Setup::accepted();
        let (settings, bridge) = (setup.settings(), setup.bridge());
        let other = setup.root().join("other");
        put(&[other.join("file")], 2 * AGE);
        fs::create_dir(bridge.dir()).unwrap();
        std::os::unix::fs::symlink(&other, bridge.folder(Folder::Tmp)).unwrap();
        assert_eq!(sweep(&settings, &bridge, SystemTime::now()), 0);
        assert!(other.join("file").exists());
    }
}
