//! File operations with the Windows retry rules.
//!
//! Windows can refuse a rename while another process (antivirus, the search
//! indexer, a reader) holds the file open, so moves retry 3 times over about
//! 1 second before they fail.

use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, SystemTime};

use crate::platform;

pub const RETRIES: u32 = 3;
pub const RETRY_DELAY: Duration = Duration::from_millis(333);

#[derive(Debug)]
pub enum MoveError {
    /// The source no longer exists.
    Gone,
    /// The destination already exists. Nothing was moved.
    Exists,
    /// The rename still failed after the retries.
    Failed(io::Error),
}

/// Rename `src` to `dst` without replacing an existing `dst`. The check and
/// the rename are one call (`platform::rename_no_replace`), so two moves to
/// one name cannot both succeed, even without a lock.
pub fn move_with_retry(src: &Path, dst: &Path) -> Result<(), MoveError> {
    let mut last = None;
    for attempt in 0..=RETRIES {
        // Gone wins over Exists: a second claim of one message is "gone".
        if !src.exists() {
            return Err(MoveError::Gone);
        }
        match platform::rename_no_replace(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if !src.exists() {
                    return Err(MoveError::Gone);
                }
                // A retry cannot help; nothing was moved.
                if e.kind() == io::ErrorKind::Unsupported {
                    return Err(MoveError::Failed(e));
                }
                // Windows can report a taken name as "access denied".
                if e.kind() == io::ErrorKind::AlreadyExists || dst.exists() {
                    return Err(MoveError::Exists);
                }
                last = Some(e);
            }
        }
        if attempt < RETRIES {
            sleep(RETRY_DELAY);
        }
    }
    Err(MoveError::Failed(last.expect("at least one attempt")))
}

/// Read a whole file, retrying errors other than "not found".
pub fn read_with_retry(path: &Path) -> io::Result<Vec<u8>> {
    let mut attempt = 0;
    loop {
        match fs::read(path) {
            Ok(b) => return Ok(b),
            Err(e) if e.kind() == io::ErrorKind::NotFound || attempt >= RETRIES => return Err(e),
            Err(_) => {
                attempt += 1;
                sleep(RETRY_DELAY);
            }
        }
    }
}

/// Write `bytes` to a new file in `tmp_dir` and flush it to disk.
pub fn write_tmp(tmp_dir: &Path, stem: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let path = tmp_dir.join(format!(
        "{stem}.{}.{:04x}.tmp",
        std::process::id(),
        random_u16()
    ));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(path)
}

/// Write a small file through `tmp/` so readers never see it half-written.
/// Replaces an existing file.
pub fn write_atomic(tmp_dir: &Path, dst: &Path, bytes: &[u8]) -> io::Result<()> {
    let stem = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = write_tmp(tmp_dir, &stem, bytes)?;
    let mut attempt = 0;
    loop {
        match fs::rename(&tmp, dst) {
            Ok(()) => return Ok(()),
            Err(e) if attempt >= RETRIES => {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            Err(_) => {
                attempt += 1;
                sleep(RETRY_DELAY);
            }
        }
    }
}

/// Write a small file so that it survives a crash or power cut once this
/// returns: a temporary file in the same folder, flushed, then renamed over
/// `dst`. On Windows the rename is one `MoveFileExW` call with
/// `MOVEFILE_WRITE_THROUGH`; on Unix it is `rename`, then a flush of the
/// folder. Readers see the old file or the new one, never part of one.
/// Used for the `--agy-broker` job record; `write_atomic` is unchanged.
pub fn write_durable(dst: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = dst
        .parent()
        .ok_or_else(|| io::Error::other("no parent folder"))?;
    let stem = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = write_tmp(dir, &format!(".{stem}"), bytes)?;
    let mut attempt = 0;
    loop {
        match replace_durable(&tmp, dst) {
            Ok(()) => return Ok(()),
            Err(e) if attempt >= RETRIES => {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            Err(_) => {
                attempt += 1;
                sleep(RETRY_DELAY);
            }
        }
    }
}

#[cfg(windows)]
fn replace_durable(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let (src, dst) = (wide(src), wide(dst));
    // SAFETY: both are NUL-terminated UTF-16 strings that live for the call.
    if unsafe {
        MoveFileExW(
            src.as_ptr(),
            dst.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn replace_durable(src: &Path, dst: &Path) -> io::Result<()> {
    fs::rename(src, dst)?;
    let dir = dst
        .parent()
        .ok_or_else(|| io::Error::other("no parent folder"))?;
    File::open(dir)?.sync_all()
}

/// Set a file's modified time to now.
pub fn touch(path: &Path) -> io::Result<()> {
    set_modified(path, SystemTime::now())
}

/// Set a file's modified time.
pub fn set_modified(path: &Path, time: SystemTime) -> io::Result<()> {
    let f = OpenOptions::new().write(true).open(path)?;
    f.set_modified(time)
}

/// `touch`, retrying errors other than "not found".
pub fn touch_with_retry(path: &Path) -> io::Result<()> {
    let mut attempt = 0;
    loop {
        match touch(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound || attempt >= RETRIES => return Err(e),
            Err(_) => {
                attempt += 1;
                sleep(RETRY_DELAY);
            }
        }
    }
}

pub fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Names of the `*.json` files in `dir` whose stem passes `keep`, sorted.
/// A directory that cannot be listed gives an empty list.
pub fn json_stems(dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<String> {
    try_json_stems(dir, keep).unwrap_or_default()
}

/// `json_stems`, for a caller that must tell a failed listing from an
/// empty directory. A missing directory gives an empty list.
pub fn try_json_stems(dir: &Path, keep: impl Fn(&str) -> bool) -> io::Result<Vec<String>> {
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let stem = name.strip_suffix(".json")?;
            keep(stem).then(|| stem.to_owned())
        })
        .collect();
    out.sort();
    Ok(out)
}

/// Open (or create) a file for locking.
pub fn open_lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// 16 random bits for IDs and temp names. `RandomState` is seeded from the
/// operating system's random source; the time and process ID add more.
pub fn random_u16() -> u16 {
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u32(std::process::id());
    if let Ok(d) = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH) {
        h.write_u128(d.as_nanos());
    }
    let v = h.finish();
    (v ^ (v >> 16) ^ (v >> 32) ^ (v >> 48)) as u16
}

#[cfg(test)]
mod tests {
    use super::{MoveError, move_with_retry, try_json_stems};
    use std::fs;
    use std::sync::{Arc, Barrier};

    /// A missing folder is empty; one that cannot be listed is an error.
    #[test]
    fn a_failed_listing_is_not_an_empty_folder() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        assert!(try_json_stems(&missing, |_| true).unwrap().is_empty());
        let file = dir.path().join("file");
        fs::write(&file, "").unwrap();
        assert!(try_json_stems(&file, |_| true).is_err());
        fs::write(dir.path().join("a.json"), "").unwrap();
        assert_eq!(try_json_stems(dir.path(), |_| true).unwrap(), ["a"]);
    }

    #[test]
    fn a_move_never_replaces_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a.json"), dir.path().join("b.json"));
        fs::write(&src, "new").unwrap();
        fs::write(&dst, "old").unwrap();
        assert!(matches!(
            move_with_retry(&src, &dst),
            Err(MoveError::Exists)
        ));
        assert_eq!(fs::read_to_string(&dst).unwrap(), "old");
        assert_eq!(fs::read_to_string(&src).unwrap(), "new");
    }

    #[test]
    fn a_move_to_a_free_name_moves_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a.json"), dir.path().join("b.json"));
        fs::write(&src, "new").unwrap();
        move_with_retry(&src, &dst).unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read_to_string(&dst).unwrap(), "new");
    }

    #[test]
    fn a_missing_source_is_gone_even_when_the_destination_exists() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a.json"), dir.path().join("b.json"));
        fs::write(&dst, "old").unwrap();
        assert!(matches!(move_with_retry(&src, &dst), Err(MoveError::Gone)));
        assert_eq!(fs::read_to_string(&dst).unwrap(), "old");
    }

    /// Threads move their own file to one name at the same moment, with no
    /// lock. Exactly one wins; the others keep their file.
    #[test]
    fn parallel_moves_to_one_name_have_one_winner() {
        const N: usize = 8;
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("taken.json");
        let barrier = Arc::new(Barrier::new(N));
        let handles: Vec<_> = (0..N)
            .map(|i| {
                let src = dir.path().join(format!("{i}.tmp"));
                fs::write(&src, i.to_string()).unwrap();
                let (dst, barrier) = (dst.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    (i, move_with_retry(&src, &dst))
                })
            })
            .collect();
        let mut winners = Vec::new();
        for h in handles {
            match h.join().unwrap() {
                (i, Ok(())) => winners.push(i),
                (_, Err(MoveError::Exists)) => {}
                (i, Err(e)) => panic!("move {i} failed: {e:?}"),
            }
        }
        assert_eq!(winners.len(), 1, "winners: {winners:?}");
        assert_eq!(fs::read_to_string(&dst).unwrap(), winners[0].to_string());
        for i in (0..N).filter(|i| *i != winners[0]) {
            assert!(dir.path().join(format!("{i}.tmp")).exists());
        }
    }
}
