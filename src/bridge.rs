//! The files in `bridge/` in the queue root, which `cq` shares with the
//! `cq-bridge` (issue #157, docs/BRIDGE.md). `cq` reads them,
//! writes the entries of the outbox, and removes a hold or a stop flag. The
//! folder exists only once the owner has accepted a remote computer.
//!
//! ```text
//! bridge/remotes.json                   the alias list (`aliases`)
//! bridge/names.json                     every name that was ever in it (`history`)
//! bridge/remotes.lock                   see `locks`, as for the other two
//! bridge/bridge.lock
//! bridge/state.json                     of the running bridge, for `cq-bridge` only
//! bridge/bridge.log                     its log, with `.lock` and `.old`
//! bridge/holds.lock
//! bridge/locks/<computer>.lock
//! bridge/tmp/                           temporary files
//! bridge/outbox/<computer>/<tid>.json   entries that are not finished (`outgoing`)
//! bridge/sent/<computer>/<tid>.json     finished entries
//! bridge/staging/<computer>/<tid>.json  a message before it is published (`incoming`)
//! bridge/prepared/<computer>/<tid>.json records of transfers that are not finished
//! bridge/receipts/<tid>.json            records of finished transfers
//! bridge/replay.json                    up to where records were pruned
//! bridge/held/<computer>/<tid>.json     results that were not delivered
//! bridge/holds/<registration>.json      a pause by that computer (`flags`)
//! bridge/stops/<registration>/<name>.json a sleep by that computer
//! bridge/limits/                        counters, of `cq-bridge` only
//! ```
//!
//! `<tid>` is the transfer ID, `<registration>` that of the computer. The
//! `format` in `remotes.json` covers all of these files but `state.json` and
//! the log, so within one format no field may be added: an unknown field makes
//! a file damaged. Else a program could lose the field when it writes the file
//! again.

pub mod aliases;
#[cfg(any(test, feature = "faults"))]
pub mod fixtures;
pub mod flags;
pub mod history;
pub mod incoming;
pub mod locks;
pub mod names;
pub mod outgoing;
pub mod receipt;
pub mod values;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{CqError, Result};
use crate::fsutil;
use crate::message::{self, Message, MsgType};
use crate::names::{check_name, id_parts};
use crate::root::{Root, message_file};
use crate::send;
use values::{ComputerName, Registration, TransferId};

/// The most bytes that are read of one file in `bridge/`, so nothing writes
/// more: nobody could use the file after that. A message has at
/// most 20 KiB of text, and the history has about 150 bytes for each removed
/// session.
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

/// The longest subject of a message to or from a remote session, in bytes.
pub const MAX_SUBJECT_BYTES: usize = 1024;

/// A folder directly in `bridge/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Folder {
    Tmp,
    Locks,
    Outbox,
    Sent,
    Staging,
    Prepared,
    Receipts,
    Held,
    Holds,
    Stops,
    Limits,
}

impl Folder {
    pub const ALL: [Folder; 11] = [
        Folder::Tmp,
        Folder::Locks,
        Folder::Outbox,
        Folder::Sent,
        Folder::Staging,
        Folder::Prepared,
        Folder::Receipts,
        Folder::Held,
        Folder::Holds,
        Folder::Stops,
        Folder::Limits,
    ];

    fn name(self) -> &'static str {
        match self {
            Folder::Tmp => "tmp",
            Folder::Locks => "locks",
            Folder::Outbox => "outbox",
            Folder::Sent => "sent",
            Folder::Staging => "staging",
            Folder::Prepared => "prepared",
            Folder::Receipts => "receipts",
            Folder::Held => "held",
            Folder::Holds => "holds",
            Folder::Stops => "stops",
            Folder::Limits => "limits",
        }
    }
}

/// Where the files are. Nothing here creates a folder but `make_durable`.
#[derive(Debug, Clone)]
pub struct Bridge {
    dir: PathBuf,
}

impl Bridge {
    pub fn of(root: &Root) -> Self {
        Self {
            dir: root.path().join("bridge"),
        }
    }

    /// `bridge/` itself.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn folder(&self, folder: Folder) -> PathBuf {
        self.dir.join(folder.name())
    }

    /// Make `bridge/`, `tmp/` and `folders` durable, and create the missing
    /// ones. A program does this once at its start, for every folder that it
    /// will write in, also when they exist (see `fsutil::durable_dir`). `cq`
    /// does it only in a command that writes in `bridge/`. After an error it
    /// must not use the folders.
    pub fn make_durable(&self, folders: &[Folder]) -> Result<()> {
        let paths = [Folder::Tmp].iter().chain(folders).map(|f| self.folder(*f));
        for dir in [self.dir.clone()].into_iter().chain(paths) {
            fsutil::durable_dir(&dir)
                .map_err(|e| CqError::io(format!("make {} durable", dir.display()), e))?;
        }
        Ok(())
    }

    /// Refuse (exit 5) a folder in `paths` that is a link or a junction, also
    /// when that is a folder above it, up to `bridge/`. What is in such a
    /// folder is somewhere else, for example in the folder of another
    /// computer, so its name does not say whose it is. A missing folder is
    /// fine.
    pub fn check_not_redirected(&self, paths: impl IntoIterator<Item = PathBuf>) -> Result<()> {
        for path in paths {
            for dir in path.ancestors().take_while(|p| p.starts_with(&self.dir)) {
                match fs::symlink_metadata(dir) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return Err(CqError::refused(format!(
                            "{} is a link or a junction to another folder, so nobody can tell whose files are in it. Nothing in it was changed. Replace it by a real folder first",
                            dir.display()
                        )));
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(CqError::io(format!("look at {}", dir.display()), e)),
                }
            }
        }
        Ok(())
    }

    pub fn remotes(&self) -> PathBuf {
        self.dir.join("remotes.json")
    }

    /// The history of reserved names, under the lock of the alias list.
    pub fn names(&self) -> PathBuf {
        self.dir.join("names.json")
    }

    pub fn remotes_lock(&self) -> PathBuf {
        self.dir.join("remotes.lock")
    }

    pub fn holds_lock(&self) -> PathBuf {
        self.dir.join("holds.lock")
    }

    pub fn bridge_lock(&self) -> PathBuf {
        self.dir.join("bridge.lock")
    }

    /// What the running bridge says about itself. Trusted only while the
    /// bridge lock is held.
    pub fn state(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    pub fn log(&self) -> PathBuf {
        self.dir.join("bridge.log")
    }

    pub fn computer_lock(&self, computer: &ComputerName) -> PathBuf {
        self.folder(Folder::Locks).join(format!("{computer}.lock"))
    }

    pub fn replay(&self) -> PathBuf {
        self.dir.join("replay.json")
    }

    /// The file of one transfer in `outbox/`, `sent/`, `staging/`,
    /// `prepared/` or `held/`.
    pub fn transfer(&self, folder: Folder, computer: &ComputerName, id: &TransferId) -> PathBuf {
        message_file(&self.folder(folder).join(computer.as_str()), id.as_str())
    }

    /// The record of a finished transfer, of any computer.
    pub fn receipt(&self, id: &TransferId) -> PathBuf {
        message_file(&self.folder(Folder::Receipts), id.as_str())
    }

    /// The hold of the computer that `registration` belongs to.
    pub fn hold(&self, registration: &Registration) -> PathBuf {
        let computer = registration.computer();
        message_file(&self.folder(Folder::Holds), computer.as_str())
    }

    /// The stop flag for the local session `name` of the computer that
    /// `registration` belongs to. An invalid name is refused.
    pub fn stop(&self, registration: &Registration, name: &str) -> Result<PathBuf> {
        check_name("session name", name)?;
        let folder = self.folder(Folder::Stops);
        let computer = registration.computer();
        Ok(message_file(&folder.join(computer.as_str()), name))
    }

    /// Write the file at `path` in `bridge/`, or replace it, so that it
    /// survives a power cut once this returns without an error. Its folder is
    /// made durable first. The temporary file goes in `tmp/`, which the
    /// bridge sweeps. The caller holds the lock for the file. A record that
    /// `read` would refuse, or that is too large for it, is not written.
    pub fn write<T: Record>(&self, path: &Path, record: &T) -> io::Result<()> {
        record
            .check(path)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let bytes = bytes_to_write(record)?;
        if let Some(folder) = path.parent() {
            fsutil::durable_dir(folder)?;
        }
        fsutil::write_durable_via(&self.folder(Folder::Tmp), path, &bytes)
    }
}

/// The contents of one kind of file in `bridge/`.
pub trait Record: Serialize + DeserializeOwned {
    /// What to do when the file is full, as a sentence, for a file that only
    /// grows.
    const WHEN_FULL: &str = "";

    /// What the types do not check, and that the file at `path` is the right
    /// place for it. The error says what is wrong.
    fn check(&self, path: &Path) -> std::result::Result<(), String>;
}

/// Why a file in `bridge/` could not be used.
#[derive(Debug)]
pub enum ReadError {
    Missing,
    /// It may be fine, but it cannot be read now.
    Failed(io::Error),
    /// Its content is not valid, and why.
    Damaged(String),
}

/// Read the file at `path`. Any field that `T` does not have, a `null` for a
/// field that is left out when unused, and a value outside its rule make the
/// file damaged.
pub fn read<T: Record>(path: &Path) -> std::result::Result<T, ReadError> {
    parse(&read_bytes(path)?, path).map_err(ReadError::Damaged)
}

/// `read` with one try, for a caller that looks again soon. A file that
/// another program has open for a moment is `Failed`.
pub fn read_once<T: Record>(path: &Path) -> std::result::Result<T, ReadError> {
    let bytes = fsutil::read_regular_once(path, MAX_FILE_BYTES).map_err(read_error)?;
    parse(&bytes, path).map_err(ReadError::Damaged)
}

/// Every session can write in `bridge/`, so this never waits, for example for
/// a FIFO. What is no regular file, or has too much, is `Failed`: nothing
/// shows what was there before.
fn read_bytes(path: &Path) -> std::result::Result<Vec<u8>, ReadError> {
    fsutil::read_regular(path, MAX_FILE_BYTES).map_err(read_error)
}

fn read_error(e: io::Error) -> ReadError {
    match e.kind() {
        io::ErrorKind::NotFound => ReadError::Missing,
        _ => ReadError::Failed(e),
    }
}

fn parse<T: Record>(bytes: &[u8], path: &Path) -> std::result::Result<T, String> {
    let record: T = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let found: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    // Written again, the file would say the same: nothing in it was ignored.
    let known = serde_json::to_value(&record).map_err(|e| e.to_string())?;
    if found != known {
        let field = found
            .as_object()
            .and_then(|o| o.iter().find(|(k, v)| known.get(k) != Some(v)))
            .map_or("a field", |(k, _)| k);
        return Err(format!("{field:?} is not known, or not in the usual form"));
    }
    record.check(path)?;
    Ok(record)
}

/// The contents of a file that holds `record`.
pub fn file_bytes(record: &impl Record) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(record).expect("a record always serialises");
    bytes.push(b'\n');
    bytes
}

/// `file_bytes`, or `FileTooLarge` when nobody could read the file again.
pub(crate) fn bytes_to_write<T: Record>(record: &T) -> io::Result<Vec<u8>> {
    let bytes = file_bytes(record);
    if bytes.len() > MAX_FILE_BYTES {
        let e = format!(
            "it is full: it would have {} bytes, and at most {MAX_FILE_BYTES} are read. The file was not changed{}",
            bytes.len(),
            T::WHEN_FULL
        );
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, e));
    }
    Ok(bytes)
}

/// `Err(problem)` unless `ok`.
fn ensure(ok: bool, problem: &str) -> std::result::Result<(), String> {
    if ok { Ok(()) } else { Err(problem.to_owned()) }
}

/// The name of the file at `path` without `.json`.
fn stem(path: &Path) -> &str {
    path.file_stem().and_then(|s| s.to_str()).unwrap_or("")
}

/// The name of the folder that the file at `path` is in.
fn folder_name(path: &Path) -> &str {
    path.parent().map_or("", stem)
}

/// The rules for a message to or from a remote session, on top of those for
/// every message: an ID made for its sender, no session IDs and no link to a
/// parent, a short subject, and only the hops that a message without links
/// can have.
fn check_message(msg: &Message) -> std::result::Result<(), String> {
    message::validate(&send::file_bytes(msg), &msg.to, &msg.id).map_err(|e| e.reason)?;
    ensure(
        id_parts(&msg.id).is_some_and(|(_, from)| from == msg.from),
        "the message ID names another sender",
    )?;
    ensure(
        msg.from_session_id.is_none() && msg.from_host_session_id.is_none(),
        "the message has a session ID",
    )?;
    ensure(msg.parent.is_none(), "the message has a parent")?;
    ensure(
        msg.subject.len() <= MAX_SUBJECT_BYTES,
        "the subject is longer than 1024 bytes",
    )?;
    let result = msg.kind == MsgType::Result;
    ensure(
        result || msg.reply_to.is_none(),
        "only a result has reply_to",
    )?;
    ensure(
        msg.hops == u32::from(result),
        "hops is not 0, or 1 for a result",
    )
}

#[cfg(test)]
mod tests;
