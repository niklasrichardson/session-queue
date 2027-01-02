//! File operations with the Windows retry rules.
//!
//! Windows can refuse a rename while another process (antivirus, the search
//! indexer, a reader) holds the file open, so moves retry 3 times over about
//! 1 second before they fail.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, SystemTime};

#[cfg(any(test, feature = "faults"))]
use crate::faults::{self, Step};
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
        match rename(src, dst, platform::rename_no_replace) {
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

/// Why `move_durable` failed.
#[derive(Debug)]
pub enum DurableMoveError {
    /// Nothing was moved.
    NotMoved(MoveError),
    /// The file was moved, but a power cut can undo that.
    NotDurable(io::Error),
    /// Nobody can tell whether the file was moved.
    Unknown(io::Error),
}

impl fmt::Display for DurableMoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use DurableMoveError::{NotDurable, NotMoved, Unknown};
        match self {
            NotMoved(MoveError::Gone) => f.write_str("the file is gone"),
            NotMoved(MoveError::Exists) => f.write_str("the target exists already"),
            NotMoved(MoveError::Failed(e)) | NotDurable(e) | Unknown(e) => e.fmt(f),
        }
    }
}

/// `move_with_retry`, for a move that survives a power cut once this returns
/// without an error. On Windows the move is one `MoveFileExW` call with
/// `MOVEFILE_WRITE_THROUGH`; on Unix it is a rename, then a flush of both
/// folders.
///
/// The caller holds a lock under which nobody else moves `src`: after an
/// error, this looks where the file is to say what happened, and a move by
/// another process can look like its own. So it must not replace
/// `move_with_retry` where no lock is held, such as in a claim.
pub fn move_durable(src: &Path, dst: &Path) -> Result<(), DurableMoveError> {
    use DurableMoveError::{NotDurable, NotMoved, Unknown};
    let mut last = None;
    for attempt in 0..=RETRIES {
        match src.try_exists() {
            Ok(true) => {}
            Ok(false) => return Err(NotMoved(MoveError::Gone)),
            Err(e) => return Err(NotMoved(MoveError::Failed(e))),
        }
        let e = match rename(src, dst, rename_new) {
            // A failed flush is not tried again here: a second one can
            // succeed although the first one lost something.
            Ok(()) => return flush_move(src, dst).map_err(NotDurable),
            Err(e) => e,
        };
        match src.try_exists() {
            Ok(true) => {}
            // The call did not find `src`, or found `dst` taken, so it was
            // not this call that moved `src`.
            Ok(false)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::AlreadyExists
                ) =>
            {
                return Err(NotMoved(MoveError::Gone));
            }
            Ok(false) if dst.exists() => return Err(NotDurable(e)),
            _ => return Err(Unknown(e)),
        }
        // `src` is still there. From here on as in `move_with_retry`.
        if e.kind() == io::ErrorKind::Unsupported {
            return Err(NotMoved(MoveError::Failed(e)));
        }
        if e.kind() == io::ErrorKind::AlreadyExists || dst.exists() {
            return Err(NotMoved(MoveError::Exists));
        }
        last = Some(e);
        if attempt < RETRIES {
            sleep(RETRY_DELAY);
        }
    }
    Err(NotMoved(MoveError::Failed(
        last.expect("at least one attempt"),
    )))
}

/// `move_durable` that replaces `dst`, for a file in `keys/`: the file keeps
/// the access rights that it was made with. After a crash, `dst` is the old
/// file or the new one. The caller holds a lock, as for `move_durable`.
pub fn replace_with(src: &Path, dst: &Path) -> Result<(), DurableMoveError> {
    use DurableMoveError::{NotDurable, NotMoved, Unknown};
    let mut attempt = 0;
    loop {
        match src.try_exists() {
            Ok(true) => {}
            Ok(false) => return Err(NotMoved(MoveError::Gone)),
            Err(e) => return Err(NotMoved(MoveError::Failed(e))),
        }
        let e = match rename(src, dst, rename_over) {
            Ok(()) => return flush_move(src, dst).map_err(NotDurable),
            Err(e) => e,
        };
        match src.try_exists() {
            Ok(true) if attempt >= RETRIES => return Err(NotMoved(MoveError::Failed(e))),
            Ok(true) => {
                attempt += 1;
                sleep(RETRY_DELAY);
            }
            // Nobody else moves `src`, so this call did.
            Ok(false) if dst.exists() => return Err(NotDurable(e)),
            _ => return Err(Unknown(e)),
        }
    }
}

/// Make a file durable that was found in its place, without writing it: a
/// message, which a session may be moving, or a stop flag, which `cq wake`
/// may be removing. The file is never created; "not found" means that it is
/// gone. On Windows this flushes only the file. Windows does not say that
/// this covers an earlier move, so a power cut could still undo that move.
/// It also cannot open a read-only file for that, so there such a file gives
/// "permission denied". `cq` makes no read-only files.
pub fn flush_found(path: &Path) -> io::Result<()> {
    let mut attempt = 0;
    let f = loop {
        // Windows flushes only a file that is open for writing.
        let opened = OpenOptions::new()
            .read(true)
            .write(cfg!(windows))
            .open(path);
        match opened {
            Ok(f) => break f,
            Err(e) if e.kind() == io::ErrorKind::NotFound || attempt >= RETRIES => return Err(e),
            Err(_) => {
                attempt += 1;
                sleep(RETRY_DELAY);
            }
        }
    };
    flush_file(&f, path)?;
    flush_dir(parent(path)?)?;
    #[cfg(all(any(test, feature = "faults"), windows))]
    faults::flushed(parent(path)?, false);
    Ok(())
}

/// Make a move durable that was done before, by a plain rename or by a
/// `move_durable` whose flush failed: `flush_found` for the file at `dst`,
/// then a flush of the folder `from` that it left. The caller holds a lock
/// under which nobody moves the file. On Windows the gap of `flush_found`
/// stays.
pub fn flush_moved(from: &Path, dst: &Path) -> io::Result<()> {
    flush_found(dst)?;
    flush_removals(from)
}

/// Make a file durable that was found in its place, by writing the same
/// content again, and return that content. The caller holds the lock under
/// which every other program writes or removes the file. "Not found" means
/// that there is no such file. Not for `keys/`, as for `write_durable`. The
/// temporary file goes in `tmp_dir`, as for `write_durable_via`. That can be
/// the folder of `path`, as for `write_durable`.
pub fn rewrite_durable(path: &Path, tmp_dir: &Path) -> io::Result<Vec<u8>> {
    let bytes = read_with_retry(path)?;
    write_durable_via(tmp_dir, path, &bytes)?;
    Ok(bytes)
}

/// Remove a file so that it stays removed after a power cut once this
/// returns without an error: a durable move into `tmp_dir`, then a delete
/// there. A file that is gone already may have been removed by a run whose
/// flush failed, so then its folder is flushed. Windows has no documented
/// call for that: there, such a file can come back after a power cut.
///
/// The file can stay in `tmp_dir`, after an error or when the delete fails.
/// So `tmp_dir` must be a folder that is swept: the bridge is to delete files
/// in `bridge/tmp/` after 1 day. Nothing sweeps the `tmp/` of the queue root.
pub fn remove_durable(path: &Path, tmp_dir: &Path) -> io::Result<()> {
    let stem = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = tmp_file(tmp_dir, &stem);
    match move_durable(path, &tmp) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp);
            Ok(())
        }
        Err(DurableMoveError::NotMoved(MoveError::Gone)) => flush_removals(parent(path)?),
        Err(DurableMoveError::NotMoved(MoveError::Exists)) => {
            Err(io::ErrorKind::AlreadyExists.into())
        }
        // A moved file stays in `tmp_dir`: its removal is not durable.
        Err(
            DurableMoveError::NotMoved(MoveError::Failed(e))
            | DurableMoveError::NotDurable(e)
            | DurableMoveError::Unknown(e),
        ) => Err(e),
    }
}

/// Read a whole file, retrying errors other than "not found".
pub fn read_with_retry(path: &Path) -> io::Result<Vec<u8>> {
    with_retry(|| fs::read(path))
}

/// Read a file that another program may have put there: it never waits, and
/// never reads more than `max` bytes. Links are followed. `InvalidData` when
/// it is no regular file, for example a FIFO, and `FileTooLarge` when it has
/// more.
pub fn read_regular(path: &Path, max: usize) -> io::Result<Vec<u8>> {
    with_retry(|| read_regular_once(path, max))
}

/// The same with one try, for a caller that looks again soon.
pub fn read_regular_once(path: &Path, max: usize) -> io::Result<Vec<u8>> {
    // Opening a device can do something, so look first.
    check_regular(&fs::metadata(path)?)?;
    read_open(platform::open_without_waiting(path)?, max)
}

/// Another file may have taken the place of the one that was looked at.
fn read_open(file: File, max: usize) -> io::Result<Vec<u8>> {
    check_regular(&file.metadata()?)?;
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        let e = format!("it has more than {max} bytes");
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, e));
    }
    Ok(bytes)
}

fn check_regular(meta: &fs::Metadata) -> io::Result<()> {
    if meta.is_file() {
        return Ok(());
    }
    let e = "it is not a regular file";
    Err(io::Error::new(io::ErrorKind::InvalidData, e))
}

fn with_retry(read: impl Fn() -> io::Result<Vec<u8>>) -> io::Result<Vec<u8>> {
    use io::ErrorKind::{FileTooLarge, InvalidData, NotFound};
    let mut attempt = 0;
    loop {
        match read() {
            Ok(b) => return Ok(b),
            Err(e)
                if matches!(e.kind(), NotFound | InvalidData | FileTooLarge)
                    || attempt >= RETRIES =>
            {
                return Err(e);
            }
            Err(_) => {
                attempt += 1;
                sleep(RETRY_DELAY);
            }
        }
    }
}

fn tmp_file(tmp_dir: &Path, stem: &str) -> PathBuf {
    tmp_dir.join(format!(
        "{stem}.{}.{:04x}.tmp",
        std::process::id(),
        random_u16()
    ))
}

/// Write `bytes` to a new file in `tmp_dir` and flush it to disk. A file
/// whose write or flush failed is deleted: a second flush can succeed
/// although the content is lost.
pub fn write_tmp(tmp_dir: &Path, stem: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    write_tmp_in(tmp_dir, stem, bytes, |path| {
        OpenOptions::new().write(true).create_new(true).open(path)
    })
}

/// `write_tmp` with a file that `create` makes, for a file with access rights
/// of its own (`private`). `create` refuses a path that exists.
pub(crate) fn write_tmp_in(
    tmp_dir: &Path,
    stem: &str,
    bytes: &[u8],
    create: impl FnOnce(&Path) -> io::Result<File>,
) -> io::Result<PathBuf> {
    let path = tmp_file(tmp_dir, stem);
    #[cfg(any(test, feature = "faults"))]
    let before = faults::files(&[&path]);
    let mut f = create(&path)?;
    #[cfg(any(test, feature = "faults"))]
    faults::changed(before);
    let written = f.write_all(bytes).and_then(|()| flush_file(&f, &path));
    drop(f);
    if let Err(e) = written {
        let _ = fs::remove_file(&path);
        return Err(e);
    }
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
        match rename(&tmp, dst, |src, dst| fs::rename(src, dst)) {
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
/// The new file gets default access rights, not those of the old one, so
/// this must not write a file in `keys/`.
pub fn write_durable(dst: &Path, bytes: &[u8]) -> io::Result<()> {
    write_durable_via(parent(dst)?, dst, bytes)
}

/// `write_durable` with the temporary file in `tmp_dir`, on the same volume,
/// with the name `.NAME.PID.RANDOM.tmp`.
/// A crash can leave it there, so `tmp_dir` must be a folder that is swept,
/// as for `remove_durable`.
pub fn write_durable_via(tmp_dir: &Path, dst: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = dst.file_name().unwrap_or_default().to_string_lossy();
    let tmp = write_tmp(tmp_dir, &format!(".{name}"), bytes)?;
    let mut attempt = 0;
    loop {
        match replace_durable(&tmp, dst) {
            Ok(()) => return Ok(()),
            // Without `tmp` the file is in its place and only the flush
            // failed, so another try would find nothing to move.
            Err(e) if attempt >= RETRIES || matches!(tmp.try_exists(), Ok(false)) => {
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

fn replace_durable(src: &Path, dst: &Path) -> io::Result<()> {
    rename(src, dst, rename_over)?;
    flush_move(src, dst)
}

/// Rename over an existing `dst`; `flush_move` then makes it durable.
fn rename_over(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING;
        move_through(src, dst, MOVEFILE_REPLACE_EXISTING)
    }
    #[cfg(unix)]
    {
        fs::rename(src, dst)
    }
}

/// Rename without replacing `dst`; `flush_move` then makes it durable.
fn rename_new(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        move_through(src, dst, 0)
    }
    #[cfg(unix)]
    {
        platform::rename_no_replace(src, dst)
    }
}

/// `MoveFileExW` with `MOVEFILE_WRITE_THROUGH`: it returns once the move is
/// on the disk.
#[cfg(windows)]
fn move_through(src: &Path, dst: &Path, flags: u32) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let (src, dst) = (wide(src), wide(dst));
    let flags = flags | MOVEFILE_WRITE_THROUGH;
    // SAFETY: both are NUL-terminated UTF-16 strings that live for the call.
    if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    #[cfg(any(test, feature = "faults"))]
    if flags & MOVEFILE_WRITE_THROUGH != 0 {
        faults::moved_through();
    }
    Ok(())
}

/// One rename by `call`, which the pretend disk of a test can fail or undo.
fn rename(src: &Path, dst: &Path, call: impl Fn(&Path, &Path) -> io::Result<()>) -> io::Result<()> {
    #[cfg(any(test, feature = "faults"))]
    let before = {
        faults::reached(Step::Rename, dst)?;
        faults::files(&[src, dst])
    };
    call(src, dst)?;
    #[cfg(any(test, feature = "faults"))]
    {
        faults::changed(before);
        faults::reached(Step::Renamed, dst)?;
    }
    Ok(())
}

/// Flush the folders of a rename, the new one first.
fn flush_move(src: &Path, dst: &Path) -> io::Result<()> {
    let (from, to) = (parent(src)?, parent(dst)?);
    flush_dir(to)?;
    if from != to {
        flush_dir(from)?;
    }
    Ok(())
}

fn flush_file(f: &File, path: &Path) -> io::Result<()> {
    #[cfg(any(test, feature = "faults"))]
    faults::reached(Step::Flush, path)?;
    #[cfg(not(any(test, feature = "faults")))]
    let _ = path;
    f.sync_all()
}

/// Make the removal of files from `dir` last when an earlier run removed them
/// and could not flush the folder. A folder that is not there holds no file,
/// so that is no error. Windows has no documented call for this: there it does
/// nothing, and such a file can come back after a power cut.
pub fn flush_removals(dir: &Path) -> io::Result<()> {
    if cfg!(windows) {
        return Ok(());
    }
    match flush_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        res => res,
    }
}

/// Flush a folder, so that the renames in it survive a power cut. Windows
/// has no documented call for this, so there it does nothing: the callers
/// move with `MOVEFILE_WRITE_THROUGH`, or flush the file itself.
fn flush_dir(dir: &Path) -> io::Result<()> {
    #[cfg(any(test, feature = "faults"))]
    faults::reached(Step::Flush, dir)?;
    if cfg!(unix) {
        File::open(dir)?.sync_all()?;
    }
    #[cfg(any(test, feature = "faults"))]
    faults::flushed(dir, cfg!(windows));
    Ok(())
}

/// Create the folder `dir` when it is missing, and make it durable. Its
/// parent folder must exist. The parent is flushed also when `dir` exists: a
/// program that ended too early, or a plain `create_dir_all`, may have made
/// it without a flush, and until then a power cut can take it away with
/// everything in it. Windows has no documented call for that; there this
/// only creates `dir`, and it is an assumption that NTFS saves the new folder
/// no later than a write-through move into it.
pub fn durable_dir(dir: &Path) -> io::Result<()> {
    durable_dir_in(dir, |dir| fs::create_dir(dir))
}

/// `durable_dir` with a folder that `create` makes, for one with access
/// rights of its own (`private`).
pub(crate) fn durable_dir_in(
    dir: &Path,
    create: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    match create(dir) {
        Ok(()) => {
            #[cfg(any(test, feature = "faults"))]
            faults::made_folder(dir);
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => {}
        Err(e) => return Err(e),
    }
    flush_dir(parent(dir)?)
}

/// The step `name` is reached, between a look and what relies on it. A test
/// can let another program act here (see `faults`); without the feature
/// `faults` this does nothing.
pub fn step(name: &str) {
    #[cfg(any(test, feature = "faults"))]
    faults::act_at(name);
    #[cfg(not(any(test, feature = "faults")))]
    let _ = name;
}

/// The durable step `name` is done. A crash test can end the program here
/// (see `faults`); without the feature `faults` this does nothing.
pub fn step_done(name: &str) {
    #[cfg(any(test, feature = "faults"))]
    faults::step_done(name);
    #[cfg(not(any(test, feature = "faults")))]
    let _ = name;
}

fn parent(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::other("no parent folder"))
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
/// A directory that cannot be listed gives an empty list, and an entry that
/// cannot be read is left out.
pub fn json_stems(dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<String> {
    stems(dir, keep, false).unwrap_or_default()
}

/// `json_stems`, for a caller that must tell a failed listing from an
/// empty directory. A missing directory gives an empty list. An entry that
/// cannot be read fails the whole listing, so a partial list never looks
/// complete (#141).
pub fn try_json_stems(dir: &Path, keep: impl Fn(&str) -> bool) -> io::Result<Vec<String>> {
    stems(dir, keep, true)
}

fn stems(dir: &Path, keep: impl Fn(&str) -> bool, strict: bool) -> io::Result<Vec<String>> {
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let files = entries_where(rd, |e| e.file_type().map(|t| t.is_file()), strict)?;
    let mut out: Vec<String> = files
        .into_iter()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let stem = name.strip_suffix(".json")?;
            keep(stem).then(|| stem.to_owned())
        })
        .collect();
    out.sort();
    Ok(out)
}

/// The names of the folders in `dir`.
pub fn folders(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect()
}

/// `folders`, for a caller that must tell a failed listing from an empty
/// directory, as `try_json_stems` does for files. A link to a folder is one
/// of them.
pub fn try_folders(dir: &Path) -> io::Result<Vec<String>> {
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let is_dir = |e: &fs::DirEntry| fs::metadata(e.path()).map(|m| m.is_dir());
    let mut out: Vec<String> = entries_where(rd, is_dir, true)?
        .into_iter()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    out.sort();
    Ok(out)
}

/// The entries of a directory listing for which `wanted` is true. An entry
/// whose type reads as not found has gone since the listing and is left
/// out. Any other error fails the listing when `strict`, and otherwise
/// leaves out the entry.
pub fn entries_where<E>(
    entries: impl IntoIterator<Item = io::Result<E>>,
    wanted: impl Fn(&E) -> io::Result<bool>,
    strict: bool,
) -> io::Result<Vec<E>> {
    let mut out = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) if strict => return Err(e),
            Err(_) => continue,
        };
        match wanted(&entry) {
            Ok(true) => out.push(entry),
            Ok(false) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) if strict => return Err(e),
            Err(_) => {}
        }
    }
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

#[cfg(all(test, unix))]
pub fn make_fifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: a NUL-terminated C string that lives for the call.
    let made = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
    assert_eq!(made, 0, "{}", io::Error::last_os_error());
}

#[cfg(test)]
mod tests {
    use super::DurableMoveError::{NotDurable, NotMoved, Unknown};
    use super::{
        MoveError, durable_dir, entries_where, flush_found, flush_moved, modified, move_durable,
        move_with_retry, read_open, read_regular, remove_durable, rewrite_durable, set_modified,
        try_folders, try_json_stems, write_atomic, write_durable, write_durable_via, write_tmp,
    };
    use crate::faults::{Disk, Step};
    use crate::platform;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, SystemTime};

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

    /// An entry or file-type error fails a strict listing, and leaves out
    /// only that entry otherwise. A type that reads as not found is an
    /// entry that has gone (#141).
    #[test]
    fn an_entry_error_fails_a_strict_listing() {
        let gone = || io::Error::from(io::ErrorKind::NotFound);
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        let wanted = |e: &u8| match e {
            1 => Ok(true),
            2 => Ok(false),
            3 => Err(gone()),
            _ => Err(denied()),
        };
        let listing = |bad: Option<io::Error>, last: u8| {
            let mut v: Vec<io::Result<u8>> = vec![Ok(1), Ok(2), Ok(3)];
            v.extend(bad.map(Err));
            v.push(Ok(last));
            v
        };
        assert_eq!(
            entries_where(listing(None, 1), wanted, true).unwrap(),
            [1, 1]
        );
        assert!(entries_where(listing(Some(denied()), 1), wanted, true).is_err());
        assert!(entries_where(listing(None, 4), wanted, true).is_err());
        assert_eq!(
            entries_where(listing(Some(denied()), 4), wanted, false).unwrap(),
            [1]
        );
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

    /// Two folders, and a file `from/a.json` that is durable.
    struct Moving {
        _dir: tempfile::TempDir,
        from: PathBuf,
        to: PathBuf,
        src: PathBuf,
        dst: PathBuf,
    }

    impl Moving {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (from, to) = (dir.path().join("from"), dir.path().join("to"));
            fs::create_dir(&from).unwrap();
            fs::create_dir(&to).unwrap();
            let (src, dst) = (from.join("a.json"), to.join("a.json"));
            fs::write(&src, "new").unwrap();
            Self {
                _dir: dir,
                from,
                to,
                src,
                dst,
            }
        }

        /// The file is only at `dst`.
        fn moved(&self) -> bool {
            !self.src.exists() && fs::read_to_string(&self.dst).is_ok_and(|t| t == "new")
        }

        /// The file is only at `src`.
        fn still_there(&self) -> bool {
            !self.dst.exists() && fs::read_to_string(&self.src).is_ok_and(|t| t == "new")
        }
    }

    fn entries(dir: &Path) -> usize {
        fs::read_dir(dir).unwrap().count()
    }

    /// On Unix the flush of a folder makes the move durable. On Windows it is
    /// the write-through flag of the move, and without that flag this fails.
    /// That Windows keeps such a move after a power cut, and that a plain one
    /// is lost, are assumptions of the pretend disk, not something shown here.
    #[test]
    fn a_durable_move_survives_a_power_cut_and_a_plain_one_does_not() {
        let m = Moving::new();
        let disk = Disk::watch();
        move_with_retry(&m.src, &m.dst).unwrap();
        assert!(m.moved());
        disk.power_cut();
        assert!(m.still_there());
        move_durable(&m.src, &m.dst).unwrap();
        disk.power_cut();
        assert!(m.moved());
    }

    #[test]
    fn a_durable_move_never_replaces_an_existing_file() {
        let m = Moving::new();
        fs::write(&m.dst, "old").unwrap();
        assert!(matches!(
            move_durable(&m.src, &m.dst),
            Err(NotMoved(MoveError::Exists))
        ));
        assert_eq!(fs::read_to_string(&m.dst).unwrap(), "old");
        assert_eq!(fs::read_to_string(&m.src).unwrap(), "new");
        // Gone wins over Exists, as for `move_with_retry`.
        fs::remove_file(&m.src).unwrap();
        assert!(matches!(
            move_durable(&m.src, &m.dst),
            Err(NotMoved(MoveError::Gone))
        ));
    }

    #[test]
    fn a_durable_move_into_a_missing_folder_moves_nothing() {
        let m = Moving::new();
        assert!(matches!(
            move_durable(&m.src, &m.to.join("missing").join("a.json")),
            Err(NotMoved(MoveError::Failed(_)))
        ));
        assert!(m.still_there());
    }

    #[test]
    fn a_failed_rename_is_tried_again() {
        let m = Moving::new();
        let disk = Disk::watch();
        disk.at(Step::Rename, &m.dst, || Err(io::Error::other("busy")));
        move_durable(&m.src, &m.dst).unwrap();
        assert!(m.moved());
    }

    /// The flush of either folder fails: the file has moved, and says so.
    /// Windows flushes no folder. There this stands for a write-through move
    /// that is not on the disk.
    #[test]
    fn a_move_whose_flush_fails_is_moved_but_not_durable() {
        for old_folder in [false, true] {
            let m = Moving::new();
            let disk = Disk::watch();
            disk.fail_flush(if old_folder { &m.from } else { &m.to });
            let res = move_durable(&m.src, &m.dst);
            assert!(matches!(res, Err(NotDurable(_))), "{res:?}");
            assert!(m.moved());
        }
        let m = Moving::new();
        let disk = Disk::watch();
        disk.fail_flush(&m.to);
        move_durable(&m.src, &m.dst).unwrap_err();
        disk.power_cut();
        assert!(m.still_there());
    }

    /// The call fails although it moved the file, as a write-through move
    /// on Windows may. Where the file is decides.
    #[test]
    fn a_failed_call_that_moved_the_file_is_not_called_unmoved() {
        let m = Moving::new();
        let disk = Disk::watch();
        disk.at(Step::Renamed, &m.dst, || Err(io::Error::other("late")));
        let res = move_durable(&m.src, &m.dst);
        assert!(matches!(res, Err(NotDurable(_))), "{res:?}");

        // Somebody took the file on before anyone could look.
        let m = Moving::new();
        let dst = m.dst.clone();
        disk.at(Step::Renamed, &m.dst, move || {
            fs::remove_file(dst)?;
            Err(io::Error::other("late"))
        });
        let res = move_durable(&m.src, &m.dst);
        assert!(matches!(res, Err(Unknown(_))), "{res:?}");
    }

    /// `src` is taken away just before the call.
    #[test]
    fn a_source_that_another_program_moved_is_gone() {
        let m = Moving::new();
        let disk = Disk::watch();
        let src = m.src.clone();
        disk.at(Step::Rename, &m.dst, move || fs::remove_file(src));
        let res = move_durable(&m.src, &m.dst);
        assert!(matches!(res, Err(NotMoved(MoveError::Gone))), "{res:?}");
    }

    /// A move whose flush failed is found in place by the next run. On Windows
    /// it is an assumption that the flush of the file covers its move.
    #[test]
    fn flushing_a_found_file_makes_its_move_durable() {
        let m = Moving::new();
        let disk = Disk::watch();
        disk.fail_flush(&m.to);
        move_durable(&m.src, &m.dst).unwrap_err();
        // Neither a failed flush of the file nor one of its folder is enough.
        for path in [&m.dst, &m.to] {
            disk.fail_flush(path);
            flush_found(&m.dst).unwrap_err();
        }
        flush_found(&m.dst).unwrap();
        disk.power_cut();
        assert!(m.moved());
    }

    /// The age of a message in the inbox is its modified time.
    #[test]
    fn flushing_a_found_file_leaves_its_content_and_time() {
        let m = Moving::new();
        let old = SystemTime::now() - Duration::from_secs(3600);
        set_modified(&m.src, old).unwrap();
        let before = modified(&m.src);
        flush_found(&m.src).unwrap();
        assert_eq!(modified(&m.src), before);
        assert!(m.still_there());
    }

    /// `cq wake` removes a stop flag between the look and the flush.
    #[test]
    fn a_plain_move_can_be_made_durable_later() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        fs::create_dir(&from).unwrap();
        fs::create_dir(&to).unwrap();
        let (src, dst) = (from.join("a"), to.join("a"));
        fs::write(&src, "a").unwrap();
        let disk = Disk::watch();
        move_with_retry(&src, &dst).unwrap();
        disk.fail_flush(&dst);
        assert!(flush_moved(&from, &dst).is_err());
        flush_moved(&from, &dst).unwrap();
        disk.power_cut();
        assert!(dst.exists() && !src.exists());
    }

    /// Only a missing folder is empty.
    #[test]
    fn a_folder_that_cannot_be_listed_is_not_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        assert!(try_folders(&path).unwrap().is_empty());
        fs::create_dir_all(path.join("b")).unwrap();
        fs::write(path.join("c"), "").unwrap();
        assert_eq!(try_folders(&path).unwrap(), ["b"]);
        assert!(try_folders(&path.join("c")).is_err());
    }

    #[test]
    fn flushing_a_file_that_is_gone_does_not_bring_it_back() {
        let m = Moving::new();
        assert_eq!(
            flush_found(&m.dst).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(!m.dst.exists());

        let disk = Disk::watch();
        let src = m.src.clone();
        disk.at(Step::Flush, &m.src, move || fs::remove_file(src));
        let _ = flush_found(&m.src);
        assert!(!m.src.exists());
    }

    #[test]
    fn a_durable_write_survives_a_power_cut_and_a_plain_one_does_not() {
        let m = Moving::new();
        let disk = Disk::watch();
        write_atomic(&m.to, &m.src, b"plain").unwrap();
        disk.power_cut();
        assert_eq!(fs::read_to_string(&m.src).unwrap(), "new");
        write_durable(&m.src, b"durable").unwrap();
        disk.power_cut();
        assert_eq!(fs::read_to_string(&m.src).unwrap(), "durable");
        assert_eq!(entries(&m.from), 1);
    }

    /// The content is in place but not durable. The error is that of the
    /// flush, never "not found", which would read as "no such file".
    #[test]
    fn a_durable_write_whose_flush_fails_reports_the_flush() {
        let m = Moving::new();
        let disk = Disk::watch();
        disk.fail_flush(&m.from);
        let e = write_durable(&m.src, b"next").unwrap_err();
        assert_eq!(e.to_string(), "flush failed");
        assert_eq!(fs::read_to_string(&m.src).unwrap(), "next");
        disk.power_cut();
        assert_eq!(fs::read_to_string(&m.src).unwrap(), "new");

        // The flush of the new content fails: nothing is replaced.
        disk.fail_flush(&m.from.join(".a.json"));
        write_durable(&m.src, b"next").unwrap_err();
        assert_eq!(fs::read_to_string(&m.src).unwrap(), "new");
        // The file with the failed flush is deleted, never used.
        assert_eq!(entries(&m.from), 1);
    }

    #[test]
    fn rewriting_a_found_file_makes_it_durable() {
        let m = Moving::new();
        let disk = Disk::watch();
        disk.fail_flush(&m.from);
        write_durable(&m.src, b"next").unwrap_err();
        disk.fail_flush(&m.from);
        rewrite_durable(&m.src, &m.to).unwrap_err();
        assert_eq!(rewrite_durable(&m.src, &m.to).unwrap(), b"next");
        disk.power_cut();
        assert_eq!(fs::read_to_string(&m.src).unwrap(), "next");

        assert_eq!(
            rewrite_durable(&m.dst, &m.to).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(!m.dst.exists());
    }

    /// The temporary file is only in the named folder, also after a crash
    /// between its write and the move.
    #[test]
    fn a_durable_write_through_another_folder() {
        let m = Moving::new();
        let disk = Disk::watch();
        write_durable_via(&m.to, &m.src, b"next").unwrap();
        disk.power_cut();
        assert_eq!(fs::read_to_string(&m.src).unwrap(), "next");
        assert_eq!((entries(&m.from), entries(&m.to)), (1, 0));

        disk.at(Step::Rename, &m.src, || {
            std::panic::resume_unwind(Box::new("crash"))
        });
        let crash = std::panic::AssertUnwindSafe(|| write_durable_via(&m.to, &m.src, b"last"));
        std::panic::catch_unwind(crash).unwrap_err();
        assert_eq!(fs::read_to_string(&m.src).unwrap(), "next");
        assert_eq!((entries(&m.from), entries(&m.to)), (1, 1));
    }

    #[test]
    fn a_durable_removal_survives_a_power_cut() {
        let m = Moving::new();
        let disk = Disk::watch();
        remove_durable(&m.src, &m.to).unwrap();
        disk.power_cut();
        assert_eq!((entries(&m.from), entries(&m.to)), (0, 0));
    }

    /// A removal whose flush failed finds the file gone the second time.
    /// Windows cannot make that durable, so there the file comes back.
    #[test]
    fn a_removal_that_is_run_again_flushes_the_folder_on_unix() {
        let m = Moving::new();
        let disk = Disk::watch();
        disk.fail_flush(&m.to);
        remove_durable(&m.src, &m.to).unwrap_err();
        assert!(!m.src.exists());
        if cfg!(unix) {
            disk.fail_flush(&m.from);
            remove_durable(&m.src, &m.to).unwrap_err();
        }
        remove_durable(&m.src, &m.to).unwrap();
        disk.power_cut();
        assert_eq!(m.src.exists(), cfg!(windows));
    }

    #[test]
    fn removing_from_a_missing_folder_is_done_already() {
        let m = Moving::new();
        remove_durable(&m.to.join("missing").join("a.json"), &m.to).unwrap();
    }

    /// A new file is lost together with the plain move that published it.
    #[test]
    fn a_power_cut_undoes_every_change_that_is_not_durable() {
        let m = Moving::new();
        let disk = Disk::watch();
        let tmp = write_tmp(&m.from, "b.json", b"b").unwrap();
        move_with_retry(&tmp, &m.to.join("b.json")).unwrap();
        disk.power_cut();
        assert_eq!((entries(&m.from), entries(&m.to)), (1, 0));
    }

    /// Only the flush of the parent keeps a new folder. That of the folder
    /// itself keeps what is in it, but not the folder. Windows flushes no
    /// folder; there the write-through move into it is taken to save both.
    #[test]
    fn a_new_folder_is_lost_with_its_files_until_its_parent_is_flushed() {
        let m = Moving::new();
        let disk = Disk::watch();
        let new = m.to.join("new");
        disk.fail_flush(&m.to);
        durable_dir(&new).unwrap_err();
        assert!(new.is_dir());
        disk.power_cut();
        assert!(!new.exists());

        disk.fail_flush(&m.to);
        durable_dir(&new).unwrap_err();
        move_durable(&m.src, &new.join("a.json")).unwrap();
        disk.power_cut();
        assert!(!m.src.exists());
        assert_eq!(new.join("a.json").exists(), cfg!(windows));
    }

    /// The folder was made by a program that ended before the flush.
    #[test]
    fn a_folder_that_exists_is_made_durable_too() {
        let m = Moving::new();
        let disk = Disk::watch();
        let new = m.to.join("new");
        disk.fail_flush(&m.to);
        durable_dir(&new).unwrap_err();
        // The second program meets a failed flush as well, and says so.
        disk.fail_flush(&m.to);
        durable_dir(&new).unwrap_err();
        durable_dir(&new).unwrap();
        move_durable(&m.src, &new.join("a.json")).unwrap();
        disk.power_cut();
        assert_eq!(fs::read_to_string(new.join("a.json")).unwrap(), "new");
    }

    /// The parent folder of the new folder is new as well.
    #[test]
    fn folders_in_new_folders_survive_a_power_cut() {
        let m = Moving::new();
        let disk = Disk::watch();
        let (outer, inner) = (m.to.join("outer"), m.to.join("outer").join("inner"));
        assert_eq!(
            durable_dir(&inner).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        durable_dir(&outer).unwrap();
        durable_dir(&inner).unwrap();
        write_durable(&inner.join("a.json"), b"new").unwrap();
        disk.power_cut();
        assert_eq!(fs::read_to_string(inner.join("a.json")).unwrap(), "new");
    }

    #[test]
    fn a_file_is_not_taken_for_a_folder() {
        let m = Moving::new();
        assert!(durable_dir(&m.src).is_err());
        assert!(m.still_there());
    }

    #[test]
    fn a_regular_file_is_read_up_to_its_limit() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("a");
        let kind = |max| read_regular(&path, max).unwrap_err().kind();
        assert_eq!(kind(4), io::ErrorKind::NotFound);
        fs::write(&path, "1234").unwrap();
        assert_eq!(read_regular(&path, 4).unwrap(), b"1234");
        assert_eq!(kind(3), io::ErrorKind::FileTooLarge);
        let e = read_regular(t.path(), 4).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        // A device: endless on Unix, and always empty on Windows.
        let device = if cfg!(windows) {
            r"\\.\NUL"
        } else {
            "/dev/zero"
        };
        read_regular(Path::new(device), 4).unwrap_err();
        let opened = platform::open_without_waiting(Path::new(device)).unwrap();
        read_open(opened, 4).unwrap_err();
    }

    /// The second half is a FIFO that takes the place of a file after the
    /// first look.
    #[cfg(unix)]
    #[test]
    fn a_fifo_is_refused_without_waiting() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("fifo");
        super::make_fifo(&path);
        let e = read_regular(&path, 4).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        let opened = platform::open_without_waiting(&path).unwrap();
        let e = read_open(opened, 4).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }
}
