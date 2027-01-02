//! The keys of this computer (`docs/BRIDGE.md`, section 4): the key in use,
//! `keys/bridge.pem`, and during a key change the next one,
//! `keys/bridge-next.pem`. Each file holds the private key and its
//! certificate, so one replace changes both. No output, error or `Debug`
//! text has anything of a private key.

use std::io;
use std::path::{Path, PathBuf};

use cq::error::{CqError, Result, exit};
use cq::fsutil::{self, DurableMoveError, MoveError, step_done};
use cq::private::{self, PrivateError};
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ED25519, PublicKeyData};

use crate::check;
use crate::files::{EDITED, Files};
use crate::folders::{Folders, roots};
use crate::net::tls::only_ed25519;
use crate::output::{Done, Outcome};
use crate::pem;
use crate::values::Fingerprint;

pub const FOLDER: &str = "keys";
/// The key in use.
pub const CURRENT: &str = "bridge.pem";
/// The key that `key use` takes into use.
pub const NEXT: &str = "bridge-next.pem";

const MAX_BYTES: u64 = 16 * 1024;
/// For a computer with a key but without `bridge.toml`, where `init` refuses.
pub const WITHOUT_RULES: &str =
    "Bring it back or write it by hand, or move the keys folder away to start again with a new key";

/// After `key protect` changed something.
const WAS_OPEN: &str = "somebody else may have read or replaced the key before this. Compare cq-bridge fingerprint with the one that the other computers have. If it is not the same, or if somebody may have read the key, change it: cq-bridge key new";

/// A key and its certificate that belong together.
pub struct KeyFile {
    /// The whole file, with the private key.
    pub bytes: Vec<u8>,
    pub fingerprint: Fingerprint,
}

impl KeyFile {
    /// A new Ed25519 key and its certificate. Nothing is written.
    pub fn make() -> Result<Self> {
        let failed = |e: rcgen::Error| CqError::error(format!("cannot make a key: {e}"));
        let key = KeyPair::generate_for(&PKCS_ED25519).map_err(failed)?;
        let mut params = CertificateParams::new(Vec::new()).map_err(failed)?;
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, "cq-bridge");
        let certificate = params.self_signed(&key).map_err(failed)?;
        let text = pem::write(&key.serialize_der(), certificate.der());
        // The check of every later read, before the file is used.
        Self::parse(text.into_bytes())
            .map_err(|why| CqError::error(format!("cannot make a key: the new file {why}")))
    }

    fn parse(bytes: Vec<u8>) -> std::result::Result<Self, String> {
        let text = std::str::from_utf8(&bytes).map_err(|_| "is not text")?;
        let (key, certificate) = pem::read(text)?;
        let key = KeyPair::try_from(key)
            .ok()
            .filter(|key| key.algorithm() == &PKCS_ED25519)
            .ok_or("has a private key that is not a valid Ed25519 key")?;
        let public = public_key(&certificate).ok_or("has a certificate that is not valid")?;
        if public != key.subject_public_key_info() {
            return Err("has a certificate that belongs to another key".to_owned());
        }
        let fingerprint = Fingerprint::of(&certificate);
        Ok(Self { bytes, fingerprint })
    }

    /// The key file `name`, or `None` when it does not exist. Its access
    /// rights are checked first, and those of its folder.
    pub fn read(settings: &Path, name: &str) -> Result<Option<Self>> {
        let path = settings.join(FOLDER).join(name);
        Self::look(settings, name).map_err(|e| match e {
            Unusable::Content(why) => {
                let fix = instead_of(settings, name);
                CqError::new(exit::INVALID, format!("{} {why}. {fix}", path.display()))
            }
            Unusable::Access(e) => refused(&path, e),
        })
    }

    /// `read` for `doctor`, which has its own words for what to do.
    pub fn look(settings: &Path, name: &str) -> std::result::Result<Option<Self>, Unusable> {
        let folder = settings.join(FOLDER);
        let bytes =
            private::check_dir(&folder).and_then(|()| private::read(&folder.join(name), MAX_BYTES));
        match bytes {
            Ok(bytes) => Self::parse(bytes).map(Some).map_err(Unusable::Content),
            Err(e) if e.is_missing() => Ok(None),
            Err(PrivateError::Io(e)) if e.kind() == io::ErrorKind::InvalidData => {
                Err(Unusable::Content(format!("is {e}")))
            }
            Err(e) => Err(Unusable::Access(e)),
        }
    }
}

/// Why a key file cannot be used.
pub enum Unusable {
    /// What is wrong with the file, without its name.
    Content(String),
    Access(PrivateError),
}

/// How to get another key in the place of `name`, which is not valid.
pub fn instead_of(settings: &Path, name: &str) -> String {
    let there = |path: &Path| path.symlink_metadata().is_ok();
    if !there(&settings.join(EDITED)) {
        format!("{EDITED} does not exist. {WITHOUT_RULES}")
    } else if name == NEXT {
        "Delete it. For another next key after that: cq-bridge key new".to_owned()
    } else if there(&settings.join(FOLDER).join(NEXT)) {
        "To put the next key in its place: cq-bridge key use".to_owned()
    } else {
        "To put a new key in its place: cq-bridge key new, then cq-bridge key use".to_owned()
    }
}

/// The error for a key file or its folder that cannot be used.
pub fn refused(path: &Path, e: PrivateError) -> CqError {
    match e {
        PrivateError::Open(why) => CqError::refused(format!(
            "{why}. Only the owner may have access to the keys. To repair that: cq-bridge key protect. If somebody may have read or replaced the key, change it then"
        )),
        PrivateError::Unfit(why) => CqError::refused(format!(
            "{why}. The keys must be real files of the owner, in a real folder. cq-bridge key protect cannot repair that"
        )),
        PrivateError::Io(e) => CqError::io(path.display(), e),
    }
}

/// The public key in a certificate, as its `SubjectPublicKeyInfo` in DER.
/// `None` unless the certificate is complete (RFC 5280, section 4.1), of
/// version 3 as the ones that `KeyFile::make` makes, and signed with the
/// Ed25519 key that belongs to it. The signature covers what this does not
/// look at, such as the dates.
fn public_key(certificate: &[u8]) -> Option<&[u8]> {
    const SEQUENCE: u8 = 0x30;
    const INTEGER: u8 = 0x02;
    const BIT_STRING: u8 = 0x03;
    const VERSION_3: [u8; 5] = [0xA0, 0x03, 0x02, 0x01, 0x02];
    /// The `AlgorithmIdentifier` of Ed25519 (RFC 8410, section 3).
    const ALGORITHM: [u8; 7] = [0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x70];
    let (content, rest) = element(certificate, SEQUENCE)?;
    let (fields, after) = element(content, SEQUENCE)?;
    let signed = &content[..content.len() - after.len()];
    let (signature, more) = element(after.strip_prefix(&ALGORITHM)?, BIT_STRING)?;
    // No bits are unused.
    let signature = signature.strip_prefix(&[0])?;
    if !rest.is_empty() || !more.is_empty() {
        return None;
    }
    let (_, fields) = element(fields.strip_prefix(&VERSION_3)?, INTEGER)?;
    // The same algorithm as outside the signed part.
    let mut fields = fields.strip_prefix(&ALGORITHM)?;
    // Issuer, dates and subject.
    for _ in 0..3 {
        (_, fields) = element(fields, SEQUENCE)?;
    }
    let (key, rest) = element(fields, SEQUENCE)?;
    let (bits, more) = element(key.strip_prefix(&ALGORITHM)?, BIT_STRING)?;
    if !more.is_empty() {
        return None;
    }
    let bits = bits.strip_prefix(&[0])?;
    let mut kinds = only_ed25519().all.iter();
    let is_signed = kinds.any(|k| k.verify_signature(bits, signed, signature).is_ok());
    is_signed.then(|| &fields[..fields.len() - rest.len()])
}

/// The content of the DER element with this tag at the start of `der`, and
/// what follows it.
fn element(der: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let [found, len, rest @ ..] = der else {
        return None;
    };
    if *found != tag {
        return None;
    }
    let (len, rest) = match len {
        0..=0x7F => (usize::from(*len), rest),
        0x81 | 0x82 => {
            let (len, rest) = rest.split_at_checked(usize::from(len - 0x80))?;
            let shortest = if len.len() == 1 { 0x80 } else { 0x100 };
            let len = len.iter().fold(0, |n, b| n << 8 | usize::from(*b));
            // DER has one way to write a length.
            if len < shortest {
                return None;
            }
            (len, rest)
        }
        _ => return None,
    };
    rest.split_at_checked(len)
}

/// The fingerprints of this computer: of the key in use and of the next one,
/// where there is one. No other computer may have one of them (section 2.1).
pub fn own(settings: &Path) -> Result<Vec<Fingerprint>> {
    let current = KeyFile::read(settings, CURRENT)?;
    let next = KeyFile::read(settings, NEXT)?;
    let both = current.into_iter().chain(next);
    Ok(both.map(|key| key.fingerprint).collect())
}

/// `cq-bridge fingerprint`.
pub fn fingerprint(settings: &Path, next: bool) -> Result<Fingerprint> {
    let name = if next { NEXT } else { CURRENT };
    let Some(key) = KeyFile::read(settings, name)? else {
        let path = settings.join(FOLDER).join(name);
        return Err(missing(&path, &how_to_get(settings, next)));
    };
    Ok(key.fingerprint)
}

/// What makes the key file that is missing.
pub fn how_to_get(settings: &Path, next: bool) -> String {
    let rules = settings.join(EDITED).exists();
    match (rules, next) {
        (false, _) if has_key(settings) => {
            format!("{EDITED} does not exist either. {WITHOUT_RULES}")
        }
        (false, _) => "cq-bridge init makes the first key".to_owned(),
        (true, true) => "cq-bridge key new makes the next key".to_owned(),
        (true, false) if has_key(settings) => {
            "cq-bridge key use takes the next key into use".to_owned()
        }
        (true, false) => "to make a key: cq-bridge key new, then cq-bridge key use".to_owned(),
    }
}

fn has_key(settings: &Path) -> bool {
    let there = |name| settings.join(FOLDER).join(name).symlink_metadata().is_ok();
    there(CURRENT) || there(NEXT)
}

fn missing(path: &Path, fix: &str) -> CqError {
    CqError::new(
        exit::INVALID,
        format!("{} does not exist; {fix}", path.display()),
    )
}

/// Say what is really there after the move of `key` to `path` (section 3.5).
/// `Ok` means that it is there and durable.
pub fn moved(
    result: std::result::Result<(), DurableMoveError>,
    path: &Path,
    key: &KeyFile,
) -> Result<()> {
    let path_text = path.display();
    match result {
        Ok(()) => Ok(()),
        Err(DurableMoveError::NotDurable(e)) => {
            private::rewrite_durable(path, &key.bytes).map_err(|_| {
                CqError::error(format!(
                    "{path_text} is in its place, but a power cut could undo that: {e}"
                ))
            })
        }
        Err(DurableMoveError::NotMoved(MoveError::Exists)) => Err(CqError::refused(format!(
            "{path_text} exists already, and it is never replaced"
        ))),
        Err(DurableMoveError::NotMoved(MoveError::Gone)) => Err(CqError::error(format!(
            "the new file for {path_text} is gone; nothing changed there"
        ))),
        Err(DurableMoveError::NotMoved(MoveError::Failed(e))) => Err(CqError::error(format!(
            "nothing changed: cannot write {path_text}: {e}"
        ))),
        Err(DurableMoveError::Unknown(e)) => Err(CqError::error(format!(
            "cannot tell whether {path_text} changed: {e}"
        ))),
    }
}

/// The start of `key new` and `key use`: the folders, and both rules files
/// read under the lock. `own` is the queue root of `cq`.
fn start(settings: &Path, own: Option<&Path>) -> Result<(Folders, Files)> {
    // Before a folder is made. Without this file, a new key would only stop
    // `init` from working.
    let edited = settings.join(EDITED);
    if let Err(e) = edited.symlink_metadata() {
        return Err(if e.kind() == io::ErrorKind::NotFound {
            let fix = if has_key(settings) {
                WITHOUT_RULES
            } else {
                "cq-bridge init makes it, with the first key"
            };
            missing(&edited, fix)
        } else {
            CqError::io(edited.display(), e)
        });
    }
    let folders = Folders::open(settings, &roots(&Files::read(settings), own))?;
    Ok((folders, Files::read(settings)))
}

/// How the other computers name this one.
fn name(files: &Files) -> &str {
    files.edited.as_ref().map_or("NAME", |r| r.name.as_str())
}

/// `cq-bridge key new`: make the next key. The key in use stays.
pub fn new(settings: &Path, own: Option<&Path>) -> Result<Done> {
    let (folders, files) = start(settings, own)?;
    let path = folders.keys.join(NEXT);
    if path.symlink_metadata().is_ok() {
        return Err(CqError::refused(format!(
            "{} exists already, so a key change has started. To see its fingerprint: cq-bridge fingerprint --next. To finish the change: cq-bridge key use. To start again, delete that file first",
            path.display()
        )));
    }
    let key = KeyFile::make()?;
    put_new(&key, &path)?;
    step_done("key-new.moved");

    let mut done = Done::new(Outcome::Applied);
    done.changes.push(format!("Made {}", path.display()));
    done.waiting = check::waiting(&Files::read(settings));
    done.fingerprint = Some(key.fingerprint);
    if folders.keys.join(CURRENT).symlink_metadata().is_ok() {
        done.notes
            .push("the old key stays in use until cq-bridge key use".to_owned());
        done.next.push(format!(
            "on each other computer: cq-bridge computer key {} --add {}, then the owner runs cq-bridge accept there",
            name(&files),
            key.fingerprint
        ));
        done.next
            .push("after that, here: cq-bridge key use".to_owned());
    } else {
        done.notes
            .push("this computer has no key in use yet".to_owned());
        done.next.push("cq-bridge key use".to_owned());
    }
    Ok(done)
}

/// Write `key` to `path`, where no file is, in one durable move.
fn put_new(key: &KeyFile, path: &Path) -> Result<()> {
    let tmp = write_tmp(key, path)?;
    step_done("key-new.written");
    moved(fsutil::move_durable(&tmp, path), path, key).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// A temporary file next to `path`, for the owner only from the start.
pub fn write_tmp(key: &KeyFile, path: &Path) -> Result<PathBuf> {
    let folder = path.parent().unwrap_or(path);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    private::write_tmp(folder, &format!(".{name}"), &key.bytes)
        .map_err(|e| CqError::io(format!("write a key in {}", folder.display()), e))
}

/// `cq-bridge key use`: the next key replaces the key in use, in one step.
pub fn use_next(settings: &Path, own: Option<&Path>) -> Result<Done> {
    let (folders, files) = start(settings, own)?;
    let path = folders.keys.join(CURRENT);
    let next = folders.keys.join(NEXT);
    // An old key that cannot be used stops nothing: it is replaced.
    let old = KeyFile::read(settings, CURRENT);
    let Some(key) = KeyFile::read(settings, NEXT)? else {
        // An earlier call can have done the replace and then failed to save
        // it (exit 70). This call cannot know that: a save of the old key
        // fails in the same way.
        let Some(key) = old? else {
            return Err(missing(&next, "cq-bridge key new makes it"));
        };
        private::rewrite_durable(&path, &key.bytes).map_err(|e| {
            let way = way_on(&path, &e);
            with(CqError::io(format!("save {}", path.display()), e), way)
        })?;
        return Err(CqError::new(
            exit::INVALID,
            format!(
                "the key in use is {}, and it is saved now. There is no next key: {} does not exist. Compare this fingerprint with the one that cq-bridge key new printed. If it is the same, the change is complete. If not, or if key new was not run, this is still the old key: remove its fingerprint nowhere. To start a change: cq-bridge key new",
                key.fingerprint,
                next.display()
            ),
        ));
    };
    // On Unix, a rename over another name of the same file does nothing.
    if let Ok(Some(old)) = &old
        && old.fingerprint == key.fingerprint
    {
        return Err(CqError::refused(format!(
            "{} has the key that is in use already, {}, so nothing was changed. No other computer may remove that fingerprint. Delete {} and keep {}. For a new key after that: cq-bridge key new",
            next.display(),
            key.fingerprint,
            next.display(),
            path.display()
        )));
    }
    let result = fsutil::replace_with(&next, &path);
    let way = match &result {
        Err(DurableMoveError::NotMoved(MoveError::Failed(e))) => way_on(&path, e),
        Err(DurableMoveError::NotMoved(_)) => "",
        _ => AGAIN,
    };
    moved(result, &path, &key).map_err(|e| with(e, way))?;
    step_done("key-use.moved");

    let mut done = Done::new(Outcome::Applied);
    done.changes
        .push(format!("{} has the next key now", path.display()));
    done.waiting = check::waiting(&Files::read(settings));
    done.fingerprint = Some(key.fingerprint);
    done.in_force = true;
    let remove = |old: &str| {
        format!(
            "on each other computer: cq-bridge computer key {} --remove {old}",
            name(&files)
        )
    };
    match old {
        Ok(Some(old)) => done.next.push(remove(&old.fingerprint.to_string())),
        Ok(None) => {}
        Err(_) => {
            done.notes.push(format!(
                "the old key could not be read, so its fingerprint is not known here. OLD is the one that is not {}",
                key.fingerprint
            ));
            done.next.push(remove("OLD"));
        }
    }
    Ok(done)
}

const AGAIN: &str = ". Run cq-bridge key use again";

/// What to do when `key use` cannot write `path`. The same command helps only
/// when the cause can end.
fn way_on(path: &Path, e: &io::Error) -> &'static str {
    use io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
    match path.symlink_metadata() {
        Ok(m) if m.is_dir() => {
            ". A folder is in its place. Move that away, then run cq-bridge key use again"
        }
        Ok(m) if cfg!(windows) && m.permissions().readonly() => {
            ". The file is read-only. Change that, then run cq-bridge key use again"
        }
        // On Windows, another program can have the file open.
        _ if cfg!(unix) && matches!(e.kind(), PermissionDenied | ReadOnlyFilesystem) => "",
        _ => AGAIN,
    }
}

fn with(e: CqError, more: &str) -> CqError {
    CqError::new(e.code, format!("{}{more}", e.message))
}

/// `cq-bridge key protect`: take the access of others to `keys/` away. It
/// goes on after an error with a file, so that it protects as much as it can.
/// The error says what was done too: the next call does not see it any more.
pub fn protect(settings: &Path) -> Result<Done> {
    let folder = settings.join(FOLDER);
    let mut done = Done::new(Outcome::Unchanged);
    let mut errors: Vec<CqError> = Vec::new();
    let failed = |path: &Path, e| match e {
        PrivateError::Open(why) | PrivateError::Unfit(why) => CqError::refused(why),
        PrivateError::Io(e) => CqError::io(path.display(), e),
    };
    let only_owner = |path: &Path| format!("Only the owner has access to {} now", path.display());
    // The folder first: after it, nobody else can put a file in.
    let (keys, changed) = private::protect_dir(&folder).map_err(|e| {
        if e.is_missing() {
            missing(&folder, "there is no key to protect")
        } else {
            failed(&folder, e)
        }
    })?;
    if changed {
        done.changes.push(only_owner(&folder));
    }
    let all = keys.entries().unwrap_or_else(|e| {
        errors.push(failed(&folder, e.into()));
        Vec::new()
    });
    for entry in all {
        let path = folder.join(&entry.name);
        if entry.dir && !entry.link {
            // It can stay open to others, with a key in it.
            errors.push(CqError::refused(format!(
                "{} is a folder, so it was left as it is. Move it out of {}",
                path.display(),
                folder.display()
            )));
            continue;
        }
        if entry.inexact {
            errors.push(CqError::refused(format!(
                "the name of {} is not valid Unicode, so it was left as it is. Rename it or move it out of {}",
                path.display(),
                folder.display()
            )));
            continue;
        }
        // A temporary file can hold a key too.
        match keys.protect(&entry.name) {
            Ok(true) => done.changes.push(only_owner(&path)),
            Ok(false) => {}
            // Moved by another command since the folder was read.
            Err(e) if e.is_missing() => {}
            Err(e) => errors.push(failed(&path, e)),
        }
    }
    if let Some(first) = errors.first() {
        let all: Vec<&str> = errors.iter().map(|e| e.message.as_str()).collect();
        let mut text = format!("not everything is protected: {}", all.join("; "));
        if !done.changes.is_empty() {
            text.push_str(&format!(". {}. Note: {WAS_OPEN}", done.changes.join(". ")));
        }
        return Err(CqError::new(first.code, text));
    }
    if !done.changes.is_empty() {
        done.result = Outcome::Applied;
        done.in_force = true;
        done.notes.push(WAS_OPEN.to_owned());
    } else {
        done.notes
            .push("only the owner has access already".to_owned());
    }
    done.waiting = check::waiting(&Files::read(settings));
    Ok(done)
}

#[cfg(test)]
mod tests {
    use cq::faults::Disk;
    use rcgen::{PKCS_ECDSA_P256_SHA256, SigningKey};

    use super::*;
    use crate::fixtures::{Setup, edit};
    use crate::init;

    /// A certificate that OpenSSL 3 made (`openssl req -x509 -newkey ed25519
    /// -subj /CN=cq-bridge`). Its key was deleted.
    const CERTIFICATE: &str = "\
        MIIBPjCB8aADAgECAhRORVfB5prYtUgu7gm6Bt5uys/MMzAFBgMrZXAwFDESMBAG\
        A1UEAwwJY3EtYnJpZGdlMCAXDTI2MTIzMTIzMjE1NFoYDzIxMjYxMjA3MjMyMTU0\
        WjAUMRIwEAYDVQQDDAljcS1icmlkZ2UwKjAFBgMrZXADIQB0J9YqM3Q/3WyT1vy7\
        YUUiUcdnbeyoUYcmNTfWYbZwX6NTMFEwHQYDVR0OBBYEFBxE0TshMvL5KNLd1i/h\
        npncLJK2MB8GA1UdIwQYMBaAFBxE0TshMvL5KNLd1i/hnpncLJK2MA8GA1UdEwEB\
        /wQFMAMBAf8wBQYDK2VwA0EA4/RNMz5oLoyRuWE95kXPpCSafWhP0tJ8hpsHfhbe\
        skrqhYsrDxifAqO9CLV/LEJuY4fGPXBINbtGfHRF3ckACQ==";
    /// What `openssl x509 -fingerprint -sha256` says about it, and Python's
    /// `hashlib`, in groups of 4.
    const ITS_FINGERPRINT: &str =
        "SHA256:5E61-CCDC-425C-AC92-F660-E4B4-5966-87DA-18B8-7502-7EFF-0CF3-CACC-369F-06BF-716A";
    /// What `openssl x509 -pubkey` says.
    const ITS_PUBLIC_KEY: &str = "MCowBQYDK2VwAyEAdCfWKjN0P91sk9b8u2FFIlHHZ23sqFGHJjU31mG2cF8=";

    #[test]
    fn the_fingerprint_and_the_public_key_are_those_of_openssl() {
        let der = pem::from_base64(CERTIFICATE).unwrap();
        let fingerprint = Fingerprint::of(&der);
        assert_eq!(fingerprint.to_string(), ITS_FINGERPRINT);
        assert_eq!(Fingerprint::parse(ITS_FINGERPRINT).unwrap(), fingerprint);
        assert_eq!(
            fingerprint.on_two_lines(),
            "SHA256:5E61-CCDC-425C-AC92-F660-E4B4-5966-87DA-\n       \
             18B8-7502-7EFF-0CF3-CACC-369F-06BF-716A"
        );
        let public = pem::from_base64(ITS_PUBLIC_KEY).unwrap();
        assert_eq!(public_key(&der).unwrap(), public);
        // Cut off anywhere, or with more after it, it is no certificate.
        for len in 0..der.len() {
            assert_eq!(public_key(&der[..len]), None, "{len}");
        }
        assert_eq!(public_key(&[&der[..], &[0]].concat()), None);
    }

    /// The DER of a new key and its certificate.
    fn pair() -> (Vec<u8>, Vec<u8>) {
        let key = KeyFile::make().unwrap();
        pem::read(std::str::from_utf8(&key.bytes).unwrap()).unwrap()
    }

    /// A DER sequence of at least 128 bytes.
    fn sequence(parts: &[&[u8]]) -> Vec<u8> {
        let content = parts.concat();
        let [high, low] = u16::try_from(content.len()).unwrap().to_be_bytes();
        let len = if high == 0 {
            vec![0x30, 0x81, low]
        } else {
            vec![0x30, 0x82, high, low]
        };
        [len, content].concat()
    }

    /// Not the file itself, so a failed test prints no key.
    fn why(key: &[u8], certificate: &[u8]) -> String {
        let text = pem::write(key, certificate);
        KeyFile::parse(text.into_bytes())
            .err()
            .expect("it is refused")
    }

    #[test]
    fn a_certificate_must_have_its_own_signature() {
        const LAST: usize = 64;
        let der = pem::from_base64(CERTIFICATE).unwrap();
        // A change anywhere, also in the dates, the algorithm or the signature.
        for i in 0..der.len() {
            let mut changed = der.clone();
            changed[i] ^= 1;
            assert_eq!(public_key(&changed), None, "{i}");
        }
        // Complete as DER, but without the signature or the algorithm.
        let (content, _) = element(&der, 0x30).unwrap();
        let (_, after) = element(content, 0x30).unwrap();
        let signed = &content[..content.len() - after.len()];
        let (algorithm, signature) = after.split_at(after.len() - LAST - 3);
        assert_eq!(sequence(&[signed, algorithm, signature]), der);
        for parts in [
            &[signed][..],
            &[signed, algorithm],
            &[signed, signature],
            &[signed, algorithm, signature, &[0x05, 0x00]],
            &[signed, algorithm, &[0x03, 0x01, 0x00]],
        ] {
            assert_eq!(public_key(&sequence(parts)), None);
        }
        // The same length, written with one byte more than it needs.
        let (len, bits) = signature.split_at(2);
        let long = [&[len[0], 0x81, len[1]], bits].concat();
        assert_eq!(public_key(&sequence(&[signed, algorithm, &long])), None);
    }

    #[test]
    fn a_certificate_must_be_of_version_3_with_one_algorithm() {
        const VERSION: [u8; 5] = [0xA0, 0x03, 0x02, 0x01, 0x02];
        const ED25519: [u8; 7] = [0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x70];
        const ED448: [u8; 7] = [0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x71];
        let (key, der) = pair();
        let key = KeyPair::try_from(key).unwrap();
        let (content, _) = element(&der, 0x30).unwrap();
        let (fields, _) = element(content, 0x30).unwrap();
        let (serial, _) = element(&fields[VERSION.len()..], 0x02).unwrap();
        let (serial, rest) = fields[VERSION.len()..].split_at(2 + serial.len());
        let rest = rest.strip_prefix(&ED25519).unwrap();
        // Each one has a good signature.
        let signed = |version: &[u8], algorithm: &[u8]| {
            let signed = sequence(&[version, serial, algorithm, rest]);
            let signature = key.sign(&signed).unwrap();
            sequence(&[&signed, &ED25519, &[0x03, 0x41, 0x00], &signature])
        };
        assert_eq!(signed(&VERSION, &ED25519), der);
        assert!(public_key(&der).is_some());
        let version_2 = [0xA0, 0x03, 0x02, 0x01, 0x01];
        // Version 1 is the one that is not written.
        for version in [&version_2[..], &[]] {
            assert_eq!(public_key(&signed(version, &ED25519)), None);
        }
        assert_eq!(public_key(&signed(&VERSION, &ED448)), None);
    }

    #[test]
    fn a_key_and_a_certificate_must_belong_together() {
        let ((key, certificate), (other, _)) = (pair(), pair());
        assert!(key != other);
        assert_eq!(
            why(&other, &certificate),
            "has a certificate that belongs to another key"
        );
        // A certificate that names the same subject, from elsewhere.
        let openssl = pem::from_base64(CERTIFICATE).unwrap();
        assert_eq!(
            why(&key, &openssl),
            "has a certificate that belongs to another key"
        );
        assert_eq!(
            why(&key, &certificate[1..]),
            "has a certificate that is not valid"
        );
        let no_key = "has a private key that is not a valid Ed25519 key";
        assert_eq!(why(&key[1..], &certificate), no_key);
        // Another algorithm, in a pair that belongs together.
        let p256 = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let params = CertificateParams::new(Vec::new()).unwrap();
        let certificate = params.self_signed(&p256).unwrap();
        assert_eq!(why(&p256.serialize_der(), certificate.der()), no_key);
        assert_eq!(KeyFile::parse(vec![0xFF]).err().unwrap(), "is not text");
    }

    /// A computer after `init`, and the fingerprint of its key.
    fn setup() -> (Setup, Fingerprint) {
        let t = Setup::new();
        let done = init::run(&t.settings(), &t.init()).unwrap();
        (t, done.fingerprint.unwrap())
    }

    fn current(t: &Setup) -> Option<Fingerprint> {
        let key = KeyFile::read(&t.settings(), CURRENT);
        key.unwrap().map(|k| k.fingerprint)
    }

    fn next(t: &Setup) -> Option<Fingerprint> {
        let key = KeyFile::read(&t.settings(), NEXT);
        key.unwrap().map(|k| k.fingerprint)
    }

    fn new_key(t: &Setup) -> Result<Done> {
        new(&t.settings(), None)
    }

    fn use_key(t: &Setup) -> Result<Done> {
        use_next(&t.settings(), None)
    }

    #[test]
    fn the_old_key_stays_in_use_until_key_use() {
        let (t, old) = setup();
        let done = new_key(&t).unwrap();
        let new = done.fingerprint.unwrap();
        assert!(new != old);
        assert_eq!((done.result, done.file_changed), (Outcome::Applied, false));
        assert!(done.next[0].contains(&format!("computer key pc --add {new}")));
        assert_eq!((current(&t), next(&t)), (Some(old), Some(new)));

        // A second one is refused, and changes nothing.
        let e = new_key(&t).unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert_eq!((current(&t), next(&t)), (Some(old), Some(new)));

        let done = use_key(&t).unwrap();
        assert_eq!(done.fingerprint, Some(new));
        assert!(done.next[0].contains(&format!("computer key pc --remove {old}")));
        assert_eq!((current(&t), next(&t)), (Some(new), None));

        let e = use_key(&t).unwrap_err();
        assert_eq!(e.code, exit::INVALID);
        let start = format!("the key in use is {new}, and it is saved now");
        assert!(e.message.starts_with(&start), "{e}");
        assert_eq!((current(&t), next(&t)), (Some(new), None));
        assert_eq!(t.temporary_files(), 0);
    }

    #[test]
    fn a_next_key_that_is_the_key_in_use_changes_nothing() {
        let (t, old) = setup();
        let keys = t.settings().join(FOLDER);
        for copied in [true, false] {
            let (from, to) = (keys.join(CURRENT), keys.join(NEXT));
            if copied {
                std::fs::copy(from, to).unwrap();
                // On Windows it has the rights that its folder gives.
                protect(&t.settings()).unwrap();
            } else {
                std::fs::hard_link(from, to).unwrap();
            }
            let before = t.content();
            let e = use_key(&t).unwrap_err();
            assert_eq!(e.code, exit::REFUSED);
            assert!(e.message.contains("so nothing was changed"), "{e}");
            assert!(!e.message.contains("--remove"), "{e}");
            assert!(t.content() == before);
            // What the text says.
            std::fs::remove_file(keys.join(NEXT)).unwrap();
            assert_eq!(current(&t), Some(old));
            new_key(&t).unwrap();
            std::fs::remove_file(keys.join(NEXT)).unwrap();
        }
    }

    #[test]
    fn a_crash_leaves_the_old_key_or_the_new_one() {
        for step in ["key-new.written", "key-new.moved"] {
            let (t, old) = setup();
            let disk = Disk::watch();
            assert!(disk.crash_after(step, || new_key(&t)).is_none());
            disk.power_cut();
            assert_eq!(current(&t), Some(old), "{step}");
            // The next key is not there at all, or it is complete.
            let made = next(&t).is_some();
            assert_eq!(made, step == "key-new.moved");
            if !made {
                new_key(&t).unwrap();
            }
            let new = use_key(&t).unwrap().fingerprint;
            assert_eq!(current(&t), new);
        }
        let (t, _) = setup();
        let new = new_key(&t).unwrap().fingerprint;
        let disk = Disk::watch();
        assert!(disk.crash_after("key-use.moved", || use_key(&t)).is_none());
        disk.power_cut();
        assert_eq!((current(&t), next(&t)), (new, None));
    }

    #[test]
    fn a_change_that_is_not_durable_is_no_success() {
        let (t, old) = setup();
        let new = new_key(&t).unwrap().fingerprint;
        let disk = Disk::watch();
        // The replace is not saved, and neither is the repair of that.
        disk.fail_flush(&t.settings().join(FOLDER));
        disk.fail_flush(&t.settings().join(FOLDER));
        let e = use_key(&t).unwrap_err();
        assert_eq!(e.code, exit::ERROR);
        assert!(e.message.contains("a power cut could undo that"), "{e}");
        assert!(e.message.ends_with("Run cq-bridge key use again"), "{e}");
        assert_eq!((current(&t), next(&t)), (new, None));
        disk.power_cut();
        drop(disk);
        // The pretend disk makes the file again without its access rights.
        protect(&t.settings()).unwrap();
        assert_eq!((current(&t), next(&t)), (Some(old), new));
        // Run it again.
        let disk = Disk::watch();
        assert_eq!(use_key(&t).unwrap().fingerprint, new);
        disk.power_cut();
        assert_eq!(current(&t), new);
        drop(disk);

        // Without a power cut, the second call saves the change.
        let (t, _) = setup();
        let new = new_key(&t).unwrap().fingerprint;
        let disk = Disk::watch();
        disk.fail_flush(&t.settings().join(FOLDER));
        disk.fail_flush(&t.settings().join(FOLDER));
        assert_eq!(use_key(&t).unwrap_err().code, exit::ERROR);
        let e = use_key(&t).unwrap_err();
        assert_eq!(e.code, exit::INVALID);
        assert!(e.message.contains("the change is complete"), "{e}");
        disk.power_cut();
        drop(disk);
        protect(&t.settings()).unwrap();
        assert_eq!((current(&t), next(&t)), (new, None));
    }

    /// Exit 70 comes here too when there was never a next key, so it does not
    /// say that the key was changed.
    #[test]
    fn a_failed_save_of_the_old_key_does_not_make_it_the_new_one() {
        let (t, old) = setup();
        let disk = Disk::watch();
        disk.fail_flush(&t.settings().join(FOLDER));
        assert_eq!(use_key(&t).unwrap_err().code, exit::ERROR);
        let e = use_key(&t).unwrap_err();
        assert_eq!(e.code, exit::INVALID);
        let start = format!("the key in use is {old}, and it is saved now. There is no next key");
        assert!(e.message.starts_with(&start), "{e}");
        assert!(!e.message.contains("that key is the new one"), "{e}");
        let compare = "Compare this fingerprint with the one that cq-bridge key new printed";
        assert!(e.message.contains(compare), "{e}");
        assert_eq!((current(&t), next(&t)), (Some(old), None));
    }

    #[test]
    fn an_old_key_that_cannot_be_used_is_replaced_and_a_next_one_is_not_used() {
        let (t, old) = setup();
        let keys = t.settings().join(FOLDER);
        let new = new_key(&t).unwrap().fingerprint;
        let good = std::fs::read(keys.join(NEXT)).unwrap();
        t.replace_key(NEXT, b"not a key");
        let e = use_key(&t).unwrap_err();
        assert_eq!(e.code, exit::INVALID);
        assert_eq!(current(&t), Some(old));
        // Open to others, although its content is right.
        std::fs::write(keys.join("copy"), &good).unwrap();
        std::fs::rename(keys.join("copy"), keys.join(NEXT)).unwrap();
        t.open_up(&keys.join(NEXT));
        let e = use_key(&t).unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert!(e.message.contains("cq-bridge key protect"), "{e}");
        assert_eq!(current(&t), Some(old));

        assert_eq!(protect(&t.settings()).unwrap().result, Outcome::Applied);
        t.replace_key(CURRENT, b"not a key");
        let done = use_key(&t).unwrap();
        assert_eq!(done.fingerprint, new);
        assert!(done.next[0].contains("--remove OLD"));
        assert_eq!(current(&t), new);
    }

    #[test]
    fn a_key_that_is_not_valid_gets_advice_that_works() {
        let (t, _) = setup();
        let (settings, root) = (t.settings(), t.root());
        let keys = settings.join(FOLDER);
        // With a computer, `bridge.toml` is not valid either then.
        t.write_edited(&t.pc());
        let advice = |next: bool| {
            let e = fingerprint(&settings, next).unwrap_err();
            assert_eq!(e.code, exit::INVALID);
            e.message
        };
        t.replace_key(CURRENT, b"not a key");
        assert!(advice(false).ends_with("cq-bridge key new, then cq-bridge key use"));
        new(&settings, Some(&root)).unwrap();
        assert!(advice(false).ends_with("in its place: cq-bridge key use"));
        t.replace_key(NEXT, b"not a key");
        assert!(advice(true).contains("Delete it"));
        std::fs::remove_file(keys.join(NEXT)).unwrap();
        let made = new(&settings, Some(&root)).unwrap().fingerprint;
        use_next(&settings, Some(&root)).unwrap();
        assert_eq!(current(&t), made);
        t.replace_key(CURRENT, b"not a key");
        std::fs::remove_file(settings.join(EDITED)).unwrap();
        assert!(advice(false).ends_with(WITHOUT_RULES));
    }

    #[test]
    fn key_use_says_why_it_cannot_write_and_what_to_do() {
        let (t, _) = setup();
        let path = t.settings().join(FOLDER).join(CURRENT);
        let new = new_key(&t).unwrap().fingerprint;
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        // So that it cannot be replaced by a file on any system.
        std::fs::write(path.join("file"), "").unwrap();
        let e = use_key(&t).unwrap_err();
        assert_eq!(e.code, exit::ERROR);
        assert!(e.message.contains("A folder is in its place"), "{e}");
        assert_eq!(next(&t), new);
        std::fs::remove_dir_all(&path).unwrap();
        assert_eq!(use_key(&t).unwrap().fingerprint, new);

        #[cfg(windows)]
        {
            let read_only = |on| {
                let mut p = path.metadata().unwrap().permissions();
                p.set_readonly(on);
                std::fs::set_permissions(&path, p).unwrap();
            };
            let says = |text: &str| {
                let e = use_key(&t).unwrap_err();
                assert_eq!(e.code, exit::ERROR);
                assert!(e.message.contains(text), "{e}");
            };
            read_only(true);
            // With nothing to change, it only saves the key in use.
            says("The file is read-only");
            let new = new_key(&t).unwrap().fingerprint;
            says("The file is read-only");
            read_only(false);
            // Somebody reads it: that ends.
            use std::os::windows::fs::OpenOptionsExt;
            let open = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&path);
            says(AGAIN);
            drop(open);
            assert_eq!(use_key(&t).unwrap().fingerprint, new);
        }
    }

    #[test]
    fn without_bridge_toml_no_key_is_made() {
        let t = Setup::new();
        for result in [new_key(&t), use_key(&t)] {
            assert_eq!(result.unwrap_err().code, exit::INVALID);
        }
        assert!(!t.settings().join(FOLDER).exists());
        init::run(&t.settings(), &t.init()).unwrap();
    }

    #[test]
    fn a_key_without_bridge_toml_gets_advice_that_works() {
        let (t, _) = setup();
        let keys = t.settings().join(FOLDER);
        std::fs::remove_file(t.settings().join(EDITED)).unwrap();
        let advised = |result: Result<()>| {
            let e = result.unwrap_err();
            assert_eq!(e.code, exit::INVALID);
            assert!(e.message.ends_with(WITHOUT_RULES), "{e}");
        };
        advised(new_key(&t).map(drop));
        advised(use_key(&t).map(drop));
        advised(fingerprint(&t.settings(), true).map(drop));
        std::fs::rename(keys.join(CURRENT), keys.join(NEXT)).unwrap();
        advised(fingerprint(&t.settings(), false).map(drop));
        // `init` is the advice only without a key.
        assert!(init::run(&t.settings(), &t.init()).is_err());
        std::fs::rename(&keys, t.settings().join("old keys")).unwrap();
        let e = fingerprint(&t.settings(), false).unwrap_err();
        assert!(e.message.contains("cq-bridge init"), "{e}");
        init::run(&t.settings(), &t.init()).unwrap();

        // With a next key only, `key new` would refuse.
        std::fs::rename(keys.join(CURRENT), keys.join(NEXT)).unwrap();
        let e = fingerprint(&t.settings(), false).unwrap_err();
        assert!(e.message.contains("cq-bridge key use"), "{e}");
        assert!(use_key(&t).is_ok());
    }

    #[test]
    fn protect_takes_the_access_of_others_away() {
        let (t, old) = setup();
        let keys = t.settings().join(FOLDER);
        new_key(&t).unwrap();
        assert_eq!(protect(&t.settings()).unwrap().result, Outcome::Unchanged);

        // Also a temporary file, which can hold a key.
        std::fs::write(keys.join(".bridge.pem.1.2.tmp"), "a key").unwrap();
        for path in [
            &keys,
            &keys.join(CURRENT),
            &keys.join(".bridge.pem.1.2.tmp"),
        ] {
            t.open_up(path);
        }
        let e = fingerprint(&t.settings(), false).unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        // No key is made in a folder that others can use.
        std::fs::remove_file(keys.join(NEXT)).unwrap();
        assert_eq!(new_key(&t).unwrap_err().code, exit::REFUSED);
        assert!(!keys.join(NEXT).exists());

        let done = protect(&t.settings()).unwrap();
        assert_eq!(done.result, Outcome::Applied);
        assert_eq!(done.changes.len(), 3, "{done:?}");
        assert_eq!(done.notes, [WAS_OPEN]);
        assert_eq!(fingerprint(&t.settings(), false).unwrap(), old);
        assert_eq!(protect(&t.settings()).unwrap().result, Outcome::Unchanged);
    }

    /// A key file whose name is not valid Unicode, next to one that has the
    /// name which stands for it in a text. macOS allows no such name.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn protect_does_not_take_one_file_for_another() {
        #[cfg(windows)]
        let name = {
            use std::os::windows::ffi::OsStringExt;
            std::ffi::OsString::from_wide(&[0xD800])
        };
        #[cfg(unix)]
        let name = {
            use std::os::unix::ffi::OsStringExt;
            std::ffi::OsString::from_vec(vec![0xFF])
        };
        assert_eq!(name.to_string_lossy(), "\u{FFFD}");
        let (t, _) = setup();
        let keys = t.settings().join(FOLDER);
        let (plain, other) = (keys.join("a file"), keys.join("\u{FFFD}"));
        std::fs::write(&plain, "a key").unwrap();
        std::fs::write(&other, "a key").unwrap();
        for path in [&plain, &other, &keys.join(CURRENT)] {
            t.open_up(path);
        }
        std::fs::rename(&plain, keys.join(&name)).unwrap();
        let only = |path: &Path| format!("Only the owner has access to {} now", path.display());
        let e = protect(&t.settings()).expect_err("one file is still open");
        assert_eq!(e.code, exit::REFUSED);
        assert!(e.message.contains("is not valid Unicode"), "{e}");
        assert!(e.message.contains(&only(&keys.join(CURRENT))), "{e}");
        assert_eq!(e.message.matches(&only(&other)).count(), 1, "{e}");
        // What the text says.
        std::fs::rename(keys.join(&name), &plain).unwrap();
        assert_eq!(protect(&t.settings()).unwrap().changes.len(), 1);
    }

    #[test]
    fn protect_says_what_it_cannot_repair_and_does_the_rest() {
        let (t, old) = setup();
        let keys = t.settings().join(FOLDER);
        let outside = t.settings().join("outside");
        std::fs::write(&outside, "not a key").unwrap();
        t.open_up(&outside);
        std::fs::hard_link(&outside, keys.join("a file")).unwrap();
        t.open_up(&keys.join(CURRENT));
        let e = protect(&t.settings()).unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert!(e.message.contains("has another name too"), "{e}");
        // What it did, because the next call does not see that.
        let did = |path: &Path| format!("Only the owner has access to {} now", path.display());
        assert!(e.message.contains(&did(&keys.join(CURRENT))), "{e}");
        assert!(!e.message.contains(&did(&keys)), "{e}");
        assert!(e.message.ends_with(WAS_OPEN), "{e}");
        assert_eq!(current(&t), Some(old));

        // A folder in it can stay open to others, so this is no success.
        std::fs::remove_file(keys.join("a file")).unwrap();
        let folder = keys.join("folder");
        std::fs::create_dir(&folder).unwrap();
        for path in [&folder, &keys, &keys.join(CURRENT)] {
            t.open_up(path);
        }
        for changed in [true, false] {
            let e = protect(&t.settings()).unwrap_err();
            assert_eq!(e.code, exit::REFUSED);
            assert!(e.message.contains("Move it out of"), "{e}");
            for path in [&keys, &keys.join(CURRENT)] {
                assert_eq!(e.message.contains(&did(path)), changed, "{e}");
            }
            assert_eq!(e.message.contains(WAS_OPEN), changed, "{e}");
            assert_eq!(current(&t), Some(old));
        }
        std::fs::rename(&folder, t.settings().join("folder")).unwrap();
        assert_eq!(protect(&t.settings()).unwrap().result, Outcome::Unchanged);

        // A file in the place of the folder: no advice that cannot help.
        std::fs::rename(&keys, t.settings().join("old keys")).unwrap();
        std::fs::write(&keys, "not a folder").unwrap();
        let e = protect(&t.settings()).unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert!(e.message.ends_with("is not a folder"), "{e}");
        let e = fingerprint(&t.settings(), false).unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert!(e.message.contains("key protect cannot repair"), "{e}");
    }

    #[test]
    fn no_computer_may_have_a_fingerprint_of_this_one() {
        let (t, old) = setup();
        let new = new_key(&t).unwrap().fingerprint.unwrap();
        let mac = "SHA256:6342-E78E-BCBC-30A5-F9F7-AB86-91BE-C794-3069-4973-7177-B54F-BF93-27D0-0349-DE2F";
        t.write_edited(&t.pc());
        t.write_accepted(&t.pc());
        assert!(t.read().in_force.is_some());
        for own in [old, new] {
            t.write_edited(&edit(&t.pc(), mac, &own.to_string()));
            let files = t.read();
            let problems = files.edited.unwrap_err();
            assert_eq!(
                problems[0].to_string(),
                "computers.mac.fingerprints must not have the fingerprint of this computer itself"
            );
            assert!(files.in_force.is_none());
        }
        // Without a readable key, nothing shows that it is another one. A
        // key that is not there is no problem.
        t.write_edited(&t.pc());
        assert!(t.read().in_force.is_some());
        let refused = |text: &str| {
            let files = t.read();
            let problems = files.edited.unwrap_err();
            assert!(problems[0].rule.contains(text), "{}", problems[0]);
            assert!(files.in_force.is_none());
        };
        let keys = t.settings().join(FOLDER);
        t.replace_key(NEXT, b"not a key");
        refused(NEXT);
        std::fs::remove_file(keys.join(NEXT)).unwrap();
        assert!(t.read().in_force.is_some());
        new_key(&t).unwrap();
        t.open_up(&keys.join(NEXT));
        refused("cq-bridge key protect");
        std::fs::remove_file(keys.join(NEXT)).unwrap();
        t.open_up(&keys.join(CURRENT));
        refused("cq-bridge key protect");
        std::fs::remove_file(keys.join(CURRENT)).unwrap();
        assert!(t.read().in_force.is_some());
    }
}
