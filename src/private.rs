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

use crate::exchange::{Entry, imp as handles};
use crate::fsutil::{self, DurableMoveError, RETRIES, RETRY_DELAY};

#[derive(Debug)]
pub enum PrivateError {
    /// Somebody else has access, and `protect_dir` can change that. The text
    /// names the file or folder and says why.
    Open(String),
    /// Refused too, but for the owner to repair: a link, something of another
    /// kind or of another user, or access rights that this program cannot
    /// change.
    Unfit(String),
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
            Self::Open(why) | Self::Unfit(why) => f.write_str(why),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

pub type Result<T> = std::result::Result<T, PrivateError>;

/// `fsutil::durable_dir` for a folder of the owner only. A folder that exists
/// is never changed: with wider rights it is refused, also when it is new and
/// got them from its parent folder (macOS). `protect_dir` repairs that.
pub fn durable_dir(dir: &Path) -> Result<()> {
    fsutil::durable_dir_in(dir, imp::create_dir)?;
    check_dir(dir)
}

/// Refuse a folder that others have access to.
pub fn check_dir(dir: &Path) -> Result<()> {
    imp::check(&open(dir, imp::LOOK, Kind::Folder)?, dir)
}

/// Why somebody else can change this file or what is in this folder, for
/// `cq-bridge doctor`. Links are followed. `None` when only the owner, the
/// system and its administrators can. Nothing is refused because of it.
pub fn others_can_write(path: &Path) -> io::Result<Option<String>> {
    let path = path.canonicalize()?;
    imp::others_can_write(&imp::open(&path, imp::LOOK)?, &path)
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
    let f = open(path, imp::READ, Kind::File)?;
    imp::check(&f, path)?;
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

/// A folder that only the owner has access to. It is held open, so its files
/// are found in this folder also when its path leads to another one later.
pub struct OwnDir {
    dir: handles::Dir,
    path: PathBuf,
}

/// Take the access of others to the folder away, but not to what is in it.
/// True when there was something to do. Rights that are narrow enough stay
/// as they are.
pub fn protect_dir(path: &Path) -> Result<(OwnDir, bool)> {
    let f = open(path, imp::CHANGE, Kind::Folder)?;
    let changed = protect(&f, path)?;
    let own = OwnDir {
        dir: imp::to_list(f)?,
        path: path.to_owned(),
    };
    Ok((own, changed))
}

impl OwnDir {
    pub fn entries(&self) -> io::Result<Vec<Entry>> {
        handles::list(&self.dir)
    }

    /// `protect_dir` for a file in this folder.
    pub fn protect(&self, name: &str) -> Result<bool> {
        let path = self.path.join(name);
        let f = handles::open_entry(&self.dir, name, imp::CHANGE).map(File::from);
        protect(&of_kind(f, &path, Kind::File)?, &path)
    }
}

/// Everything is done on the one handle `f`, so nothing else can take the
/// place of what was checked.
fn protect(f: &File, path: &Path) -> Result<bool> {
    match imp::check(f, path) {
        Err(PrivateError::Open(_)) => {}
        other => return other.map(|()| false),
    }
    // The rights belong to the file, so they would change at each name.
    if f.metadata()?.is_file() && imp::links(f)? != 1 {
        return Err(PrivateError::Unfit(format!(
            "{} has another name too (a hard link), maybe in another folder, so its access rights were left as they are",
            path.display()
        )));
    }
    imp::protect(f)?;
    imp::check(f, path)?;
    Ok(true)
}

/// To take it over would make a key of somebody else look like the owner's.
fn of_another_user(path: &Path, user: impl fmt::Display) -> PrivateError {
    PrivateError::Unfit(format!(
        "{} belongs to another user ({user}), so a key in it may not be yours. Move it away, then make a new key",
        path.display()
    ))
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    File,
    Folder,
}

/// Open a file or folder, but never what a link leads to.
fn open(path: &Path, access: u32, kind: Kind) -> Result<File> {
    of_kind(imp::open(path, access), path, kind)
}

/// Refuse what is not of this kind. For a link, Windows opens the link
/// itself and Unix fails.
fn of_kind(opened: io::Result<File>, path: &Path, kind: Kind) -> Result<File> {
    let unfit = |why: &str| PrivateError::Unfit(format!("{} {why}", path.display()));
    let f = match opened {
        Err(e) if imp::is_link(&e) => return Err(unfit("is a link")),
        other => other?,
    };
    let found = f.metadata()?;
    if found.is_symlink() {
        return Err(unfit("is a link"));
    }
    match kind {
        Kind::File if !found.is_file() => Err(unfit("is not a file")),
        Kind::Folder if !found.is_dir() => Err(unfit("is not a folder")),
        _ => Ok(f),
    }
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
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, InitializeSecurityDescriptor, OBJECT_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SetKernelObjectSecurity,
        SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SetSecurityDescriptorOwner,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ALL_ACCESS,
        FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
        READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    };

    use super::{PrivateError, of_another_user};
    use crate::exchange::imp::{
        ACCESS_ALLOWED_ACE_TYPE, Ace, DENY_TYPES, Descriptor, INHERIT,
        SECURITY_DESCRIPTOR_REVISION, SYSTEM_SID, WRITE_BITS, allow, build_acl, current_user,
        descriptor, parse_sid, reopen,
    };

    /// BUILTIN\Administrators, the owner of what an elevated shell makes.
    pub const ADMINISTRATORS: &str = "S-1-5-32-544";

    /// Enough to see the rights.
    pub const LOOK: u32 = READ_CONTROL | FILE_READ_ATTRIBUTES;
    pub const READ: u32 = GENERIC_READ;
    /// Enough to see and change the rights. Without access to the content, it
    /// also opens a file that another program shares with nobody.
    pub const CHANGE: u32 = LOOK | WRITE_DAC;

    pub fn open(path: &Path, access: u32) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(access)
            // A folder needs the first one.
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    /// The folder `f`, open to see what is in it.
    pub fn to_list(f: File) -> io::Result<OwnedHandle> {
        reopen(&f.into(), LOOK | FILE_LIST_DIRECTORY)
    }

    /// True for the error of a link that was not opened. Windows opens it.
    pub fn is_link(_: &io::Error) -> bool {
        false
    }

    /// How many names the file has.
    pub fn links(f: &File) -> io::Result<u64> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `f` is open and `info` is valid output space.
        if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.nNumberOfLinks.into())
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
        let user = current_user()?;
        if is_of_another(&d.owner, &user) {
            return Err(of_another_user(path, &d.owner));
        }
        match open_to(&d, &user) {
            Some(why) => Err(PrivateError::Open(format!("{} {why}", path.display()))),
            None => Ok(()),
        }
    }

    pub fn others_can_write(f: &File, _path: &Path) -> io::Result<Option<String>> {
        /// No other person: the creator and the owner of the file, and the
        /// account that has the files of Windows.
        const NOBODY: [&str; 3] = [
            "S-1-3-0",
            "S-1-3-4",
            "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
        ];
        let d = descriptor(&OwnedHandle::from(f.try_clone()?))?;
        let user = current_user()?;
        let is_ours =
            |sid: &str| [&user, SYSTEM_SID, ADMINISTRATORS].contains(&sid) || NOBODY.contains(&sid);
        if !is_ours(&d.owner) {
            return Ok(Some(format!("it belongs to {}", d.owner)));
        }
        let Some(dacl) = &d.dacl else {
            return Ok(Some("it has no access list".to_owned()));
        };
        let other = dacl.iter().find(|ace| {
            let can_write = !DENY_TYPES.contains(&ace.kind) && ace.mask & WRITE_BITS != 0;
            can_write && !is_ours(&ace.sid)
        });
        Ok(other.map(|ace| format!("{} can write there", in_words(&ace.sid))))
    }

    /// The name in English for a group that every Windows has.
    fn in_words(sid: &str) -> &str {
        match sid {
            "S-1-1-0" => "Everyone",
            "S-1-5-11" => "the group Authenticated Users",
            "S-1-5-32-545" => "the group Users",
            other => other,
        }
    }

    /// True unless the owner is `user`, or the administrators, whose place
    /// `protect` gives to `user`.
    pub fn is_of_another(owner: &str, user: &str) -> bool {
        owner != user && owner != ADMINISTRATORS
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

    pub fn protect(f: &File) -> io::Result<()> {
        // The list first: it can give the right to change the owner.
        let list = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
        set_rights(f, list)?;
        // Another new owner is refused by the check after this.
        if descriptor(&f.try_clone()?.into())?.owner == ADMINISTRATORS {
            set_owner(f)?;
        }
        Ok(())
    }

    pub fn set_owner(f: &File) -> io::Result<()> {
        let f = reopen(&f.try_clone()?.into(), FILE_READ_ATTRIBUTES | WRITE_OWNER)?;
        set_rights(&f.into(), OWNER_SECURITY_INFORMATION)
    }

    /// Set this part of the rights of a new file or folder. `SetSecurityInfo`
    /// would also change what is in a folder, and so a file there that has
    /// another name in another folder.
    fn set_rights(f: &File, part: OBJECT_SECURITY_INFORMATION) -> io::Result<()> {
        with_rights(f.metadata()?.is_dir(), |rights| {
            // SAFETY: `f` is open and `rights` is valid.
            if unsafe {
                SetKernelObjectSecurity(f.as_raw_handle(), part, rights.lpSecurityDescriptor)
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })
    }
}

#[cfg(unix)]
mod imp {
    use std::fs::{DirBuilder, File, OpenOptions, Permissions};
    use std::io;
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    use super::{PrivateError, of_another_user};
    use crate::exchange::imp::euid;
    #[cfg(target_os = "macos")]
    use crate::exchange::imp::macos_acl;

    /// The kind of access is the same for each: a file is only opened to
    /// read.
    pub const LOOK: u32 = 0;
    pub const READ: u32 = 0;
    pub const CHANGE: u32 = 0;

    pub fn open(path: &Path, _access: u32) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            // Not a link, and no wait for the other end of a pipe.
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
    }

    /// The folder `f`, open to see what is in it.
    pub fn to_list(f: File) -> io::Result<OwnedFd> {
        Ok(f.into())
    }

    /// True for the error of a link that was not opened.
    pub fn is_link(e: &io::Error) -> bool {
        e.raw_os_error() == Some(libc::ELOOP)
    }

    /// How many names the file has.
    pub fn links(f: &File) -> io::Result<u64> {
        Ok(f.metadata()?.nlink())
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
        // Only root can change the owner.
        if m.uid() != euid() {
            return Err(of_another_user(path, format_args!("number {}", m.uid())));
        }
        #[cfg(target_os = "macos")]
        let fd = OwnedFd::from(f.try_clone()?);
        #[cfg(target_os = "macos")]
        macos_acl::check_mount(&fd, path).map_err(|e| PrivateError::Unfit(e.to_string()))?;
        let mode = m.mode() & 0o7777;
        if mode & 0o077 != 0 {
            return Err(PrivateError::Open(format!(
                "{} is open to other users: its mode is {mode:04o}",
                path.display()
            )));
        }
        #[cfg(target_os = "macos")]
        macos_acl::check_acl(&fd, path, true).map_err(|e| PrivateError::Open(e.to_string()))?;
        Ok(())
    }

    pub fn others_can_write(f: &File, path: &Path) -> io::Result<Option<String>> {
        let m = f.metadata()?;
        if m.uid() != euid() && m.uid() != 0 {
            return Ok(Some(format!("it belongs to user number {}", m.uid())));
        }
        let mode = m.mode() & 0o7777;
        if mode & 0o022 != 0 {
            return Ok(Some(format!("its mode is {mode:04o}")));
        }
        #[cfg(target_os = "macos")]
        if let Err(e) = macos_acl::check_acl(&OwnedFd::from(f.try_clone()?), path, false) {
            return Ok(Some(e.to_string()));
        }
        // Only macOS names it.
        let _ = path;
        Ok(None)
    }

    pub fn protect(f: &File) -> io::Result<()> {
        let mode = if f.metadata()?.is_dir() { 0o700 } else { 0o600 };
        f.set_permissions(Permissions::from_mode(mode))?;
        #[cfg(target_os = "macos")]
        macos_acl::clear_acl(&OwnedFd::from(f.try_clone()?))?;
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
            other => panic!("not open to others: {other:?}"),
        }
    }

    fn unfit(result: Result<impl fmt::Debug>) -> String {
        match result {
            Err(PrivateError::Unfit(why)) => why,
            other => panic!("not unfit: {other:?}"),
        }
    }

    fn open_to_change(path: &Path) -> Result<File> {
        let folder = path.is_dir();
        let kind = if folder { Kind::Folder } else { Kind::File };
        open(path, imp::CHANGE, kind)
    }

    fn check(path: &Path) -> Result<()> {
        imp::check(&open_to_change(path)?, path)
    }

    fn protect(path: &Path) -> Result<bool> {
        super::protect(&open_to_change(path)?, path)
    }

    /// What is open to read only is no reason.
    #[test]
    fn who_can_write_is_said() {
        let (_parent, keys) = setup();
        durable_dir(&keys).unwrap();
        let path = write_tmp(&keys, "key", b"key").unwrap();
        for path in [&keys, &path] {
            assert_eq!(others_can_write(path).unwrap(), None);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            open_up(&path);
            assert_eq!(others_can_write(&path).unwrap(), None);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o620)).unwrap();
            let why = others_can_write(&path).unwrap().unwrap();
            assert_eq!(why, "its mode is 0620");
        }
        #[cfg(windows)]
        {
            use crate::exchange::imp as acl;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_ALL_ACCESS, FILE_GENERIC_READ, WRITE_DAC,
            };
            let f = imp::open(&path, imp::LOOK | WRITE_DAC).unwrap();
            let user = acl::current_user().unwrap();
            let aces = [
                acl::allow(FILE_ALL_ACCESS, 0, &user),
                acl::allow(FILE_GENERIC_READ, 0, EVERYONE),
            ];
            acl::set_dacl(&f.into(), &aces, true).unwrap();
            assert_eq!(others_can_write(&path).unwrap(), None);
            open_up(&path);
            let why = others_can_write(&path).unwrap().unwrap();
            assert_eq!(why, "Everyone can write there");
        }
        assert!(others_can_write(&keys.join("missing")).is_err());
    }

    /// A junction needs no special right.
    #[cfg(windows)]
    fn link_to(folder: &Path, link: &Path) {
        let out = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([link, folder])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }

    #[cfg(unix)]
    fn link_to(folder: &Path, link: &Path) {
        std::os::unix::fs::symlink(folder, link).unwrap();
    }

    /// The owner and who has access, to see that nothing changes.
    #[cfg(windows)]
    fn rights(path: &Path) -> String {
        let f = imp::open(path, imp::LOOK).unwrap();
        format!("{:?}", crate::exchange::imp::descriptor(&f.into()).unwrap())
    }

    #[cfg(unix)]
    fn rights(path: &Path) -> String {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let m = path.symlink_metadata().unwrap();
        format!("{} {:o}", m.uid(), m.permissions().mode())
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
            let d = acl::descriptor(&imp::open(path, imp::LOOK).unwrap().into()).unwrap();
            assert_eq!((d.owner.as_str(), d.protected), (user.as_str(), true));
            let want =
                [user.as_str(), acl::SYSTEM_SID].map(|sid| acl::allow(FILE_ALL_ACCESS, flags, sid));
            assert_eq!(d.dacl.unwrap(), want);
        }
    }

    /// A file of somebody else cannot be made here, but the call is the same.
    #[cfg(windows)]
    #[test]
    fn the_owner_is_set_without_a_change_to_the_access_list() {
        let (_parent, keys) = setup();
        durable_dir(&keys).unwrap();
        let path = write_tmp(&keys, "key", b"key").unwrap();
        for path in [&keys, &path] {
            let before = rights(path);
            imp::set_owner(&open_to_change(path).unwrap()).unwrap();
            assert_eq!(rights(path), before);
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
        why(check_dir(&keys));
        assert!(protect_dir(&keys).unwrap().1);
        assert!(!protect_dir(&keys).unwrap().1);
        durable_dir(&keys).unwrap();
        assert_eq!(read(&path, 10).unwrap(), b"key");
    }

    #[test]
    fn a_missing_file_a_folder_and_a_large_file_are_told_apart() {
        let (_parent, keys) = setup();
        assert!(read(&keys, 10).unwrap_err().is_missing());
        assert!(protect_dir(&keys).err().unwrap().is_missing());
        durable_dir(&keys).unwrap();
        assert!(unfit(read(&keys, 10)).ends_with("is not a file"));
        let path = write_tmp(&keys, "key", b"0123456789").unwrap();
        assert_eq!(read(&path, 10).unwrap().len(), 10);
        let e = read(&path, 9).unwrap_err();
        assert_eq!(e.to_string(), "larger than 9 bytes");
        // A file in the place of the folder.
        assert!(durable_dir(&path).is_err());
        open_up(&path);
        let before = rights(&path);
        for result in [check_dir(&path), protect_dir(&path).map(drop)] {
            assert!(unfit(result).ends_with("is not a folder"));
        }
        assert_eq!(rights(&path), before);
    }

    #[test]
    fn a_link_is_never_followed_and_stays_as_it_is() {
        let (parent, keys) = setup();
        durable_dir(&keys).unwrap();
        let link = parent.path().join("link");
        link_to(&keys, &link);
        let inner = keys.join("inner");
        link_to(parent.path(), &inner);
        let all = [&link, &inner, &keys, &parent.path().to_owned()];
        let before = all.map(|p| rights(p));
        let (own, _) = protect_dir(&keys).unwrap();
        for result in [
            check_dir(&link),
            durable_dir(&link),
            protect_dir(&link).map(drop),
            read(&link, 10).map(drop),
            own.protect("inner").map(drop),
        ] {
            assert!(unfit(result).ends_with("is a link"));
        }
        assert_eq!(all.map(|p| rights(p)), before);
    }

    #[test]
    fn a_file_with_a_name_in_another_folder_keeps_its_rights() {
        let (parent, keys) = setup();
        durable_dir(&keys).unwrap();
        // It has the rights that its own folder gives to each file.
        let outside = parent.path().join("outside");
        std::fs::write(&outside, "not a key").unwrap();
        #[cfg(unix)]
        open_up(&outside);
        open_up(&keys);
        std::fs::hard_link(&outside, keys.join("key")).unwrap();
        let before = rights(&outside);
        // The change to the folder does not reach it either.
        let (own, changed) = protect_dir(&keys).unwrap();
        assert!(changed);
        assert_eq!(rights(&outside), before);
        assert!(unfit(own.protect("key")).contains("has another name too"));
        assert_eq!(rights(&outside), before);
        // With one name left it is a file like any other.
        std::fs::remove_file(&outside).unwrap();
        assert!(own.protect("key").unwrap());
        check(&keys.join("key")).unwrap();
    }

    #[test]
    fn a_folder_that_takes_the_place_of_the_checked_one_is_not_touched() {
        let (parent, keys) = setup();
        let moved = parent.path().join("moved");
        for folder in [&moved, &keys] {
            durable_dir(folder).unwrap();
            std::fs::write(folder.join("key"), "a key").unwrap();
            open_up(&folder.join("key"));
        }
        std::fs::write(keys.join("only here"), "a key").unwrap();
        let (own, _) = protect_dir(&keys).unwrap();
        let other = parent.path().join("other");
        std::fs::rename(&moved, &other).unwrap();
        std::fs::rename(&keys, &moved).unwrap();
        std::fs::rename(&other, &keys).unwrap();
        let before = rights(&keys.join("key"));
        assert_eq!(own.entries().unwrap().len(), 2);
        assert!(own.protect("key").unwrap());
        check(&moved.join("key")).unwrap();
        assert_eq!(rights(&keys.join("key")), before);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_acl_entry_for_another_user_is_refused_until_it_is_protected() {
        use crate::exchange::unix_tests::chmod_acl;
        let (_parent, keys) = setup();
        durable_dir(&keys).unwrap();
        let path = write_tmp(&keys, "key", b"key").unwrap();
        for ace in ["everyone allow read", "daemon allow read"] {
            for path in [&path, &keys] {
                chmod_acl(path, &["+a", ace]);
                let text = why(check(path));
                assert!(text.contains("ACL entry allowing another user"), "{text}");
                assert!(protect(path).unwrap());
                check(path).unwrap();
                // Nothing is left that only looks narrow enough.
                assert!(!protect(path).unwrap());
            }
        }
        chmod_acl(&path, &["+a", "everyone allow read"]);
        why(read(&path, 10));
        protect(&path).unwrap();
        assert_eq!(read(&path, 10).unwrap(), b"key");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_acl_entry_from_the_folder_above_is_refused_before_the_first_byte() {
        use crate::exchange::unix_tests::chmod_acl;
        let (parent, keys) = setup();
        let ace = "everyone allow read,file_inherit,directory_inherit";
        chmod_acl(parent.path(), &["+a", ace]);
        let path = parent.path().join("file");
        let f = imp::create_file(&path).unwrap();
        assert!(why(imp::check(&f, &path)).contains("ACL"));
        assert_eq!(f.metadata().unwrap().len(), 0);
        // Here the check comes between the two steps, and no file is left.
        let e = write_tmp(parent.path(), "key", b"key").unwrap_err();
        assert!(e.to_string().contains("ACL"), "{e}");
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 1);
        // The same for a new folder, which stays.
        assert!(why(durable_dir(&keys)).contains("ACL"));
        assert!(protect_dir(&keys).unwrap().1);
        durable_dir(&keys).unwrap();
        write_tmp(&keys, "key", b"key").unwrap();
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
        for (sid, flags) in [(EVERYONE, 0), (imp::ADMINISTRATORS, 0), (EVERYONE, 0x0B)] {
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
        let owner = imp::ADMINISTRATORS.to_owned();
        assert_eq!(
            refused(Descriptor { owner, ..good }),
            "belongs to S-1-5-32-544"
        );
    }

    /// A file of somebody else cannot be made here, so this is the decision
    /// only.
    #[cfg(windows)]
    #[test]
    fn only_the_user_and_the_administrators_are_no_other_owner() {
        use crate::exchange::imp::SYSTEM_SID;
        const ME: &str = "S-1-5-21-1-2-3-1001";
        for owner in [ME, "S-1-5-32-544"] {
            assert!(!imp::is_of_another(owner, ME), "{owner}");
        }
        for owner in ["S-1-5-21-1-2-3-1002", "S-1-5-32-545", SYSTEM_SID, EVERYONE] {
            assert!(imp::is_of_another(owner, ME), "{owner}");
        }
        let text = unfit(Err::<(), _>(of_another_user(Path::new("key"), SYSTEM_SID)));
        assert!(text.contains("may not be yours. Move it away"), "{text}");
    }

    #[cfg(windows)]
    #[test]
    fn a_file_that_another_command_writes_stops_nothing() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_parent, keys) = setup();
        durable_dir(&keys).unwrap();
        let path = keys.join("key");
        let f = imp::create_file(&path).unwrap();
        assert!(File::open(&path).is_err());
        let (own, _) = protect_dir(&keys).unwrap();
        assert!(!own.protect("key").unwrap());
        drop(f);
        // Also when there is something to change.
        open_up(&path);
        let mut alone = std::fs::OpenOptions::new();
        let _f = alone.write(true).share_mode(0).open(&path).unwrap();
        assert!(File::open(&path).is_err());
        assert!(own.protect("key").unwrap());
    }
}
