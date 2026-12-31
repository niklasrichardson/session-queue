//! Files and folders for the owner only, such as the keys of `cq-bridge`
//! (`docs/BRIDGE.md`, section 3.1).
//!
//! | System | Rights |
//! | --- | --- |
//! | Windows | A protected access list with the owner and SYSTEM |
//! | macOS, Linux | Mode 0700 for a folder and 0600 for a file; on macOS also no entry for others in the extended access list |
//!
//! The call that creates a file or folder sets the rights, so there is no
//! moment with wider ones. They are checked before the first byte is written:
//! some volumes, such as FAT, ignore them. They are checked again at every
//! read, on the open file that is then read.

use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::thread::sleep;

use crate::fsutil::{self, DurableMoveError, RETRIES, RETRY_DELAY};

#[derive(Debug)]
pub enum PrivateError {
    /// Somebody else has access, or it is no plain file or folder. The text
    /// names it and says why.
    Open(String),
    Io(io::Error),
}

impl PrivateError {
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Io(e) if e.kind() == io::ErrorKind::NotFound)
    }
}

impl From<io::Error> for PrivateError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl fmt::Display for PrivateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(why) => f.write_str(why),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

pub type Result<T> = std::result::Result<T, PrivateError>;

/// `fsutil::durable_dir` for a folder of the owner only. A folder that exists
/// is never changed: with wider rights it is refused, also when it is new and
/// got them from its parent folder (macOS). `protect` repairs that.
pub fn durable_dir(dir: &Path) -> Result<()> {
    fsutil::durable_dir_in(dir, imp::create_dir)?;
    check(dir)
}

/// Refuse a file or folder that others have access to.
pub fn check(path: &Path) -> Result<()> {
    imp::check(&open(path, imp::LOOK)?, path)
}

/// `fsutil::write_tmp` for a file of the owner only.
pub fn write_tmp(dir: &Path, stem: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    fsutil::write_tmp_in(dir, stem, bytes, |path| {
        let f = imp::create_file(path)?;
        match imp::check(&f, path) {
            Ok(()) => Ok(f),
            Err(e) => {
                drop(f);
                let _ = std::fs::remove_file(path);
                Err(io::Error::other(e.to_string()))
            }
        }
    })
}

/// Read a file of at most `max` bytes, unless others have access to it. A
/// larger one is `InvalidData`. Other errors than that and "not found" are
/// tried again.
pub fn read(path: &Path, max: u64) -> Result<Vec<u8>> {
    let mut attempt = 0;
    loop {
        match read_once(path, max) {
            Err(PrivateError::Io(e))
                if !matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                ) && attempt < RETRIES =>
            {
                attempt += 1;
                sleep(RETRY_DELAY);
            }
            result => return result,
        }
    }
}

fn read_once(path: &Path, max: u64) -> Result<Vec<u8>> {
    let f = open(path, imp::READ)?;
    imp::check(&f, path)?;
    if !f.metadata()?.is_file() {
        return Err(PrivateError::Open(format!(
            "{} is not a file",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    f.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        let why = format!("larger than {max} bytes");
        return Err(io::Error::new(io::ErrorKind::InvalidData, why).into());
    }
    Ok(bytes)
}

/// Make a file durable that was found in its place: put a new file with the
/// same `bytes` there. The caller holds the lock under which it is written.
pub fn rewrite_durable(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let dir = path.parent().unwrap_or(path);
    let tmp = write_tmp(dir, &format!(".{name}"), bytes)?;
    fsutil::replace_with(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        match e {
            DurableMoveError::NotMoved(fsutil::MoveError::Failed(e))
            | DurableMoveError::NotDurable(e)
            | DurableMoveError::Unknown(e) => e,
            DurableMoveError::NotMoved(e) => io::Error::other(format!("{e:?}")),
        }
    })
}

/// Take the access of others away. True when there was something to do.
/// Rights that are narrow enough stay as they are.
pub fn protect(path: &Path) -> Result<bool> {
    match check(path) {
        Err(PrivateError::Open(_)) => {}
        other => return other.map(|()| false),
    }
    imp::protect(path)?;
    check(path)?;
    Ok(true)
}

/// Open a file or folder, but never what a link leads to.
fn open(path: &Path, access: u32) -> Result<File> {
    let refused = || PrivateError::Open(format!("{} is a link", path.display()));
    if path.symlink_metadata()?.is_symlink() {
        return Err(refused());
    }
    let f = imp::open(path, access)?;
    // A link that was put there since: Windows opens the link itself, Unix
    // fails.
    if f.metadata()?.is_symlink() {
        return Err(refused());
    }
    Ok(f)
}

#[cfg(windows)]
mod imp {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::Path;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::Authorization::{SE_FILE_OBJECT, SetSecurityInfo};
    use windows_sys::Win32::Security::{
        InitializeSecurityDescriptor, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SetSecurityDescriptorControl,
        SetSecurityDescriptorDacl, SetSecurityDescriptorOwner,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE,
        FILE_READ_ATTRIBUTES, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    };

    use super::PrivateError;
    use crate::exchange::imp::{
        ACCESS_ALLOWED_ACE_TYPE, Ace, DENY_TYPES, Descriptor, INHERIT,
        SECURITY_DESCRIPTOR_REVISION, SYSTEM_SID, allow, build_acl, current_user, descriptor,
        parse_sid, set_dacl,
    };

    /// Enough to see the rights.
    pub const LOOK: u32 = READ_CONTROL | FILE_READ_ATTRIBUTES;
    pub const READ: u32 = GENERIC_READ;

    pub fn open(path: &Path, access: u32) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(access)
            // A folder needs the first one.
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    /// The owner `user` and SYSTEM. What is made in a folder gets the same
    /// two, if it does not bring its own list.
    fn owner_only(user: &str, folder: bool) -> [Ace; 2] {
        let flags = if folder { INHERIT } else { 0 };
        [user, SYSTEM_SID].map(|sid| allow(FILE_ALL_ACCESS, flags, sid))
    }

    /// Run the creating call `create` with the rights in it.
    fn with_rights<T>(
        folder: bool,
        create: impl FnOnce(&SECURITY_ATTRIBUTES) -> io::Result<T>,
    ) -> io::Result<T> {
        let user = current_user()?;
        let acl = build_acl(&owner_only(&user, folder))?;
        let owner = parse_sid(&user)?;
        let mut sd = SECURITY_DESCRIPTOR::default();
        let psd = &mut sd as *mut SECURITY_DESCRIPTOR as PSECURITY_DESCRIPTOR;
        // SAFETY: `sd`, `acl` and `owner` outlive the call of `create`.
        unsafe {
            if InitializeSecurityDescriptor(psd, SECURITY_DESCRIPTOR_REVISION) == 0
                || SetSecurityDescriptorOwner(psd, owner.0, 0) == 0
                || SetSecurityDescriptorDacl(psd, 1, acl.as_ptr().cast(), 0) == 0
                || SetSecurityDescriptorControl(psd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        create(&SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: psd,
            bInheritHandle: 0,
        })
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    pub fn create_dir(dir: &Path) -> io::Result<()> {
        let dir = wide(dir);
        with_rights(true, |rights| {
            // SAFETY: `dir` is NUL-terminated and `rights` is valid.
            if unsafe { CreateDirectoryW(dir.as_ptr(), rights) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })
    }

    pub fn create_file(path: &Path) -> io::Result<File> {
        let path = wide(path);
        with_rights(false, |rights| {
            // SAFETY: `path` is NUL-terminated and `rights` is valid. Nobody
            // else can open the file while this handle is open.
            let h = unsafe {
                CreateFileW(
                    path.as_ptr(),
                    FILE_GENERIC_WRITE | READ_CONTROL,
                    0,
                    rights,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_NORMAL,
                    null_mut(),
                )
            };
            if h == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a new handle that we own.
            Ok(unsafe { File::from_raw_handle(h) })
        })
    }

    pub fn check(f: &File, path: &Path) -> Result<(), PrivateError> {
        let d = descriptor(&OwnedHandle::from(f.try_clone()?))?;
        match open_to(&d, &current_user()?) {
            Some(why) => Err(PrivateError::Open(format!("{} {why}", path.display()))),
            None => Ok(()),
        }
    }

    /// Why somebody else than `user` and SYSTEM has access with the
    /// descriptor `d`, or can get it. `None` when nobody has.
    pub fn open_to(d: &Descriptor, user: &str) -> Option<String> {
        if d.owner != user {
            return Some(format!("belongs to {}", d.owner));
        }
        let Some(dacl) = &d.dacl else {
            return Some("is open to everyone: it has no access list".to_owned());
        };
        for ace in dacl {
            if DENY_TYPES.contains(&ace.kind) {
                continue;
            }
            if ace.kind != ACCESS_ALLOWED_ACE_TYPE {
                return Some(format!("has an access entry of type {}", ace.kind));
            }
            if ace.sid != user && ace.sid != SYSTEM_SID {
                return Some(format!("is open to {}", ace.sid));
            }
        }
        if !d.protected {
            return Some("takes over the access rights of the folder that it is in".to_owned());
        }
        None
    }

    pub fn protect(path: &Path) -> io::Result<()> {
        let user = current_user()?;
        // The list first: it can give the right to change the owner.
        let f = open(path, LOOK | WRITE_DAC)?;
        let aces = owner_only(&user, f.metadata()?.is_dir());
        let h = OwnedHandle::from(f);
        set_dacl(&h, &aces, true)?;
        if descriptor(&h)?.owner == user {
            return Ok(());
        }
        let h = open(path, LOOK | WRITE_OWNER)?;
        let owner = parse_sid(&user)?;
        // SAFETY: `h` is open and `owner` lives for the call.
        let err = unsafe {
            SetSecurityInfo(
                h.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                owner.0,
                null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if err != 0 {
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        Ok(())
    }
}

#[cfg(unix)]
mod imp {
    use std::fs::{DirBuilder, File, OpenOptions, Permissions};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    use super::PrivateError;
    use crate::exchange::imp::euid;
    #[cfg(target_os = "macos")]
    use crate::exchange::imp::macos_acl;

    /// The kind of access is the same for both: a file is only opened to
    /// read.
    pub const LOOK: u32 = 0;
    pub const READ: u32 = 0;

    pub fn open(path: &Path, _access: u32) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            // Not a link, and no wait for the other end of a pipe.
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
    }

    pub fn create_dir(dir: &Path) -> io::Result<()> {
        DirBuilder::new().mode(0o700).create(dir)
    }

    pub fn create_file(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    }

    pub fn check(f: &File, path: &Path) -> Result<(), PrivateError> {
        let m = f.metadata()?;
        let open = |why: String| Err(PrivateError::Open(format!("{} {why}", path.display())));
        if m.uid() != euid() {
            return open(format!("belongs to the user with the number {}", m.uid()));
        }
        let mode = m.mode() & 0o7777;
        if mode & 0o077 != 0 {
            return open(format!("is open to other users: its mode is {mode:04o}"));
        }
        #[cfg(target_os = "macos")]
        {
            let fd = std::os::fd::OwnedFd::from(f.try_clone()?);
            macos_acl::check_mount(&fd, path)
                .and_then(|()| macos_acl::check_acl(&fd, path, true))
                .map_err(|e| PrivateError::Open(e.to_string()))?;
        }
        Ok(())
    }

    pub fn protect(path: &Path) -> io::Result<()> {
        let f = open(path, LOOK)?;
        let mode = if f.metadata()?.is_dir() { 0o700 } else { 0o600 };
        f.set_permissions(Permissions::from_mode(mode))?;
        #[cfg(target_os = "macos")]
        macos_acl::clear_acl(&std::os::fd::OwnedFd::from(f))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::faults::Disk;

    /// Give others read access, as a careless user can.
    #[cfg(unix)]
    fn open_up(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let old = path.metadata().unwrap().permissions().mode();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(old | 0o055)).unwrap();
    }

    /// The same, also for everything that is made in a folder later.
    #[cfg(windows)]
    fn open_up(path: &Path) {
        use crate::exchange::imp as acl;
        use windows_sys::Win32::Storage::FileSystem::{FILE_ALL_ACCESS, WRITE_DAC};
        let user = acl::current_user().unwrap();
        let aces = [
            acl::allow(FILE_ALL_ACCESS, acl::INHERIT, &user),
            acl::allow(FILE_ALL_ACCESS, acl::INHERIT, EVERYONE),
        ];
        let f = imp::open(path, imp::LOOK | WRITE_DAC).unwrap();
        acl::set_dacl(&f.into(), &aces, true).unwrap();
    }

    #[cfg(windows)]
    const EVERYONE: &str = "S-1-1-0";

    fn why(result: Result<impl fmt::Debug>) -> String {
        match result {
            Err(PrivateError::Open(why)) => why,
            other => panic!("not refused: {other:?}"),
        }
    }

    /// A folder that is open to others, as the parent of the private one.
    fn setup() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        open_up(dir.path());
        let keys = dir.path().join("keys");
        (dir, keys)
    }

    #[test]
    fn the_creating_call_sets_the_rights() {
        let (parent, keys) = setup();
        assert!(!why(check(parent.path())).is_empty());
        // Only the call itself, with no step after it.
        imp::create_dir(&keys).unwrap();
        check(&keys).unwrap();
        // The parent of this file gives its rights to every other file.
        let path = parent.path().join("file");
        let f = imp::create_file(&path).unwrap();
        imp::check(&f, &path).unwrap();
        assert_eq!(f.metadata().unwrap().len(), 0);
        // On Windows nobody can open it before it is complete.
        #[cfg(windows)]
        assert!(File::open(&path).is_err());
        drop(f);
        check(&path).unwrap();
        // It is never one that exists.
        let e = imp::create_file(&path).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
    }

    #[cfg(windows)]
    #[test]
    fn the_access_list_has_the_owner_and_system() {
        use crate::exchange::imp as acl;
        use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
        let (_parent, keys) = setup();
        durable_dir(&keys).unwrap();
        let tmp = write_tmp(&keys, "key", b"key").unwrap();
        let user = acl::current_user().unwrap();
        for (path, flags) in [(&keys, acl::INHERIT), (&tmp, 0)] {
            let d = acl::descriptor(&open(path, imp::LOOK).unwrap().into()).unwrap();
            assert_eq!((d.owner.as_str(), d.protected), (user.as_str(), true));
            let want =
                [user.as_str(), acl::SYSTEM_SID].map(|sid| acl::allow(FILE_ALL_ACCESS, flags, sid));
            assert_eq!(d.dacl.unwrap(), want);
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_modes_are_0700_and_0600() {
        use std::os::unix::fs::PermissionsExt;
        let (_parent, keys) = setup();
        durable_dir(&keys).unwrap();
        let tmp = write_tmp(&keys, "key", b"key").unwrap();
        for (path, mode) in [(&keys, 0o700), (&tmp, 0o600)] {
            let found = path.metadata().unwrap().permissions().mode();
            assert_eq!(found & 0o7777, mode);
        }
    }

    #[test]
    fn a_file_keeps_its_rights_when_it_is_moved_or_replaces_another() {
        let (parent, keys) = setup();
        durable_dir(&keys).unwrap();
        let place = parent.path().join("place");
        let tmp = write_tmp(&keys, "key", b"one").unwrap();
        fsutil::move_durable(&tmp, &place).unwrap();
        assert_eq!(read(&place, 10).unwrap(), b"one");
        open_up(&place);
        let tmp = write_tmp(&keys, "key", b"two").unwrap();
        fsutil::replace_with(&tmp, &place).unwrap();
        assert_eq!(read(&place, 10).unwrap(), b"two");
        rewrite_durable(&place, b"two").unwrap();
        assert_eq!(read(&place, 10).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(&keys).unwrap().count(), 0);
    }

    #[test]
    fn a_file_or_folder_that_others_can_use_is_refused_until_it_is_protected() {
        let (_parent, keys) = setup();
        durable_dir(&keys).unwrap();
        let path = write_tmp(&keys, "key", b"key").unwrap();
        assert!(!protect(&keys).unwrap() && !protect(&path).unwrap());
        open_up(&path);
        assert!(why(read(&path, 10)).starts_with(&path.display().to_string()));
        assert!(protect(&path).unwrap());
        assert_eq!(read(&path, 10).unwrap(), b"key");

        open_up(&keys);
        // The folder is refused as it is, and nothing changes in it.
        why(durable_dir(&keys));
        why(check(&keys));
        assert!(protect(&keys).unwrap());
        durable_dir(&keys).unwrap();
        assert_eq!(read(&path, 10).unwrap(), b"key");
    }

    #[test]
    fn a_missing_file_a_folder_and_a_large_file_are_told_apart() {
        let (_parent, keys) = setup();
        assert!(read(&keys, 10).unwrap_err().is_missing());
        assert!(protect(&keys).unwrap_err().is_missing());
        durable_dir(&keys).unwrap();
        assert!(why(read(&keys, 10)).ends_with("is not a file"));
        let path = write_tmp(&keys, "key", b"0123456789").unwrap();
        assert_eq!(read(&path, 10).unwrap().len(), 10);
        let e = read(&path, 9).unwrap_err();
        assert_eq!(e.to_string(), "larger than 9 bytes");
        // A file in the place of the folder.
        assert!(durable_dir(&path).is_err());
    }

    #[test]
    fn a_link_is_never_followed() {
        let (parent, keys) = setup();
        durable_dir(&keys).unwrap();
        let link = parent.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&keys, &link).unwrap();
        // A junction needs no special right.
        #[cfg(windows)]
        {
            let out = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([&link, &keys])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        for result in [check(&link), durable_dir(&link), protect(&link).map(drop)] {
            assert!(why(result).ends_with("is a link"));
        }
    }

    #[test]
    fn a_new_folder_is_durable_and_a_replaced_file_is_the_old_or_the_new_one() {
        let (_parent, keys) = setup();
        let disk = Disk::watch();
        durable_dir(&keys).unwrap();
        let place = keys.join("key");
        let tmp = write_tmp(&keys, "key", b"one").unwrap();
        fsutil::move_durable(&tmp, &place).unwrap();
        disk.power_cut();
        assert_eq!(std::fs::read(&place).unwrap(), b"one");
        let tmp = write_tmp(&keys, "key", b"two").unwrap();
        disk.fail_flush(&keys);
        let e = fsutil::replace_with(&tmp, &place).unwrap_err();
        assert!(matches!(e, DurableMoveError::NotDurable(_)), "{e:?}");
        assert_eq!(std::fs::read(&place).unwrap(), b"two");
        disk.power_cut();
        assert_eq!(std::fs::read(&place).unwrap(), b"one");
    }

    #[cfg(windows)]
    #[test]
    fn who_has_access_by_an_access_list() {
        use crate::exchange::imp::{Ace, Descriptor, SYSTEM_SID, allow};
        use imp::open_to;
        const ME: &str = "S-1-5-21-1-2-3-1001";
        let with = |aces: &[Ace]| Descriptor {
            owner: ME.to_owned(),
            protected: true,
            dacl: Some(aces.to_vec()),
            label: Vec::new(),
        };
        let good = with(&[allow(1, 0, ME), allow(1, 0, SYSTEM_SID)]);
        assert_eq!(open_to(&good, ME), None);
        // Nobody at all, or an entry that only takes access away.
        assert_eq!(open_to(&with(&[]), ME), None);
        let deny = Ace {
            kind: 1,
            ..allow(1, 0, EVERYONE)
        };
        assert_eq!(open_to(&with(&[deny]), ME), None);

        let refused = |d: Descriptor| open_to(&d, ME).unwrap();
        // Administrators too, and an entry that only children get.
        for (sid, flags) in [(EVERYONE, 0), ("S-1-5-32-544", 0), (EVERYONE, 0x0B)] {
            let d = with(&[allow(1, 0, ME), allow(1, flags, sid)]);
            assert_eq!(refused(d), format!("is open to {sid}"));
        }
        let callback = Ace {
            kind: 9,
            ..allow(1, 0, ME)
        };
        assert_eq!(refused(with(&[callback])), "has an access entry of type 9");
        assert!(
            refused(Descriptor {
                dacl: None,
                ..good.clone()
            })
            .contains("everyone")
        );
        assert!(
            refused(Descriptor {
                protected: false,
                ..good.clone()
            })
            .contains("takes over")
        );
        let owner = "S-1-5-32-544".to_owned();
        assert_eq!(
            refused(Descriptor { owner, ..good }),
            "belongs to S-1-5-32-544"
        );
    }
}
