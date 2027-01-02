//! Process helpers: stop an old watcher, check whether a process still
//! runs, check stdin for input without blocking, and connect to a Claude
//! Code session's inbox. Also the rename that never replaces a file, and
//! this computer's own network addresses.
//!
//! Windows and macOS are the targets; the Unix version also works on Linux.

use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use crate::error::{CqError, Result};

pub use imp::{
    InboxConn, can_add_files, file_id, free_space, is_network_volume, local_addresses, open_inbox,
    open_without_waiting, process_alive, rename_no_replace, stdin_has_input, terminate,
};

/// How long `stdin_has_input` waits for the first byte on an open, empty
/// pipe. A pipeline writer (`echo ... | cq done`) can start after `cq`;
/// a heredoc is written before `cq` starts.
const PIPE_GRACE: Duration = Duration::from_millis(100);

/// True when the lowercase file name `theirs` is our executable `mine`, or
/// a copy of it renamed by an install. An install on Windows renames the
/// live `cq.exe`, and an old watcher keeps running from the renamed file.
/// A renamed copy is `<mine>.old` or `<stem>.old`, then `-`, `.` or the
/// end: `cq.exe.old-0156`, `cq.old-2026-10-28-2333.exe`, `cq.old.exe`.
/// Other names are refused, so a process ID reused by another program is
/// never stopped. One reused by another `cq` is caught by `is_other_start`.
fn is_cq_name(theirs: &OsStr, mine: &OsStr) -> bool {
    if theirs == mine {
        return true;
    }
    let theirs = theirs.as_encoded_bytes();
    let stem = Path::new(mine).file_stem().map(OsStr::as_encoded_bytes);
    [Some(mine.as_encoded_bytes()), stem]
        .into_iter()
        .flatten()
        .any(|base| {
            theirs
                .strip_prefix(base)
                .and_then(|rest| rest.strip_prefix(b".old"))
                .is_some_and(|rest| matches!(rest.first(), None | Some(b'-' | b'.')))
        })
}

/// True when the process's start token is known and is not `recorded`, the
/// token its watcher recorded: its ID was reused. False when either is
/// unknown, which leaves only the name check.
fn is_other_start(theirs: Option<u64>, recorded: Option<u64>) -> bool {
    matches!((theirs, recorded), (Some(t), Some(r)) if t != r)
}

pub use imp::start_token;

/// Whether a volume of the type `magic` of Linux (`statfs(2)`) is on another
/// computer. `None` for a type that can be either, such as FUSE, and for one
/// that is not in the list.
#[cfg(any(target_os = "linux", test))]
fn network_type(magic: u32) -> Option<bool> {
    match magic {
        // NFS, SMB, CIFS, SMB2, Ceph, AFS and Coda.
        0x6969 | 0x517B | 0xFF53_4D42 | 0xFE53_4D42 | 0x00C3_6400 | 0x5346_414F | 0x7375_7245 => {
            Some(true)
        }
        // ext2 to ext4, btrfs, XFS, ZFS, F2FS, tmpfs and overlayfs.
        0xEF53 | 0x9123_683E | 0x5846_5342 | 0x2FC1_2FC1 | 0xF2F5_2010 | 0x0102_1994
        | 0x794C_7630 => Some(false),
        _ => None,
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::ptr::null_mut;
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, GetLastError, HANDLE,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileInformationByHandle,
        GetFileSizeEx, GetFileType,
    };
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    };

    use super::{CqError, PIPE_GRACE, Result};

    pub use inbox_pipe::{InboxConn, open_inbox};

    /// Rename `src` to `dst` in one call that fails with `AlreadyExists`
    /// when `dst` exists: `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`.
    pub fn rename_no_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
        let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
        let (src, dst) = (wide(src), wide(dst));
        // SAFETY: both are NUL-terminated UTF-16 strings that live for the call.
        if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), 0) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Whether the access rights let this process add files to the folder
    /// `dir`. Opens the folder with that right and closes it: nothing is
    /// written. A sandbox or antivirus filter can still refuse a write.
    pub fn can_add_files(dir: &Path) -> std::io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
        };
        std::fs::OpenOptions::new()
            .access_mode(FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)
            .map(drop)
    }

    /// Open a file to read it. Nothing here waits: Windows has no FIFO in
    /// a folder, and a pipe that is busy is an error at once.
    pub fn open_without_waiting(path: &Path) -> std::io::Result<std::fs::File> {
        std::fs::File::open(path)
    }

    /// The volume serial number and file index of an open file. NTFS gives
    /// a file made again under a removed file's name a new index.
    pub fn file_id(f: &std::fs::File) -> Option<(u64, u64)> {
        // SAFETY: an all-zero BY_HANDLE_FILE_INFORMATION is valid, and the
        // handle is open for the call.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
            return None;
        }
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        Some((u64::from(info.dwVolumeSerialNumber), index))
    }

    /// The bytes that this user can still write on the volume of the folder
    /// `dir`.
    pub fn free_space(dir: &Path) -> std::io::Result<u64> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0;
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that lives for the
        // call, `free` receives the number, and the others may be null.
        if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, null_mut(), null_mut()) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(free)
    }

    /// Whether the folder `dir` is on a volume of another computer. `None`
    /// when the system does not say what the volume is.
    pub fn is_network_volume(dir: &Path) -> std::io::Result<Option<bool>> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumePathNameW};
        // The return values of GetDriveTypeW, from winbase.h.
        const REMOVABLE: u32 = 2;
        const FIXED: u32 = 3;
        const REMOTE: u32 = 4;
        const CDROM: u32 = 5;
        const RAMDISK: u32 = 6;
        // Links and mounted folders are followed first.
        let path = dir.canonicalize()?;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut volume = vec![0u16; wide.len() + 1];
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that lives for the
        // call, and `volume` has the length that is given.
        if unsafe { GetVolumePathNameW(wide.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) }
            == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the call above ended `volume` with a NUL.
        Ok(match unsafe { GetDriveTypeW(volume.as_ptr()) } {
            REMOTE => Some(true),
            REMOVABLE | FIXED | CDROM | RAMDISK => Some(false),
            _ => None,
        })
    }

    /// The addresses of the network interfaces that are up, each with its
    /// interface: the number that Windows puts after the `%` of a link-local
    /// address. Asks only this computer.
    pub fn local_addresses() -> std::io::Result<Vec<(std::net::IpAddr, String)>> {
        use std::net::{Ipv4Addr, Ipv6Addr};
        use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA};
        use windows_sys::Win32::NetworkManagement::IpHelper::{
            GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
            GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH, IP_ADAPTER_UNICAST_ADDRESS_LH,
        };
        use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
        use windows_sys::Win32::Networking::WinSock::{
            AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
        };
        const FLAGS: u32 =
            GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        // The size that Microsoft advises to start with. It can grow between
        // two calls.
        let mut len = 15 * 1024;
        let mut buf: Vec<u64> = Vec::new();
        let mut err = ERROR_BUFFER_OVERFLOW;
        for _ in 0..4 {
            buf = vec![0; (len as usize).div_ceil(8)];
            len = (buf.len() * 8) as u32;
            // SAFETY: `buf` is `len` bytes, aligned for the structures.
            err = unsafe {
                GetAdaptersAddresses(
                    u32::from(AF_UNSPEC),
                    FLAGS,
                    std::ptr::null(),
                    buf.as_mut_ptr().cast(),
                    &mut len,
                )
            };
            if err != ERROR_BUFFER_OVERFLOW {
                break;
            }
        }
        match err {
            0 => {}
            ERROR_NO_DATA => return Ok(Vec::new()),
            _ => return Err(std::io::Error::from_raw_os_error(err as i32)),
        }
        let mut out = Vec::new();
        let mut adapter = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        // SAFETY: the call made two linked lists in `buf`, which is alive.
        // Each address has the structure of its family.
        while let Some(a) = unsafe { adapter.as_ref() } {
            adapter = a.Next;
            if a.OperStatus != IfOperStatusUp {
                continue;
            }
            let mut entry = a.FirstUnicastAddress as *const IP_ADAPTER_UNICAST_ADDRESS_LH;
            // SAFETY: as above.
            while let Some(e) = unsafe { entry.as_ref() } {
                entry = e.Next;
                let address = e.Address.lpSockaddr;
                // SAFETY: as above.
                let ip = unsafe {
                    match (*address).sa_family {
                        AF_INET => {
                            let v4 = (*(address as *const SOCKADDR_IN)).sin_addr.S_un.S_addr;
                            Ipv4Addr::from(v4.to_ne_bytes()).into()
                        }
                        AF_INET6 => {
                            Ipv6Addr::from((*(address as *const SOCKADDR_IN6)).sin6_addr.u.Byte)
                                .into()
                        }
                        _ => continue,
                    }
                };
                out.push((ip, a.Ipv6IfIndex.to_string()));
            }
        }
        Ok(out)
    }

    mod inbox_pipe {
        use std::fs::{File, OpenOptions};
        use std::io;
        use std::mem::zeroed;
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use std::ptr::{null, null_mut};
        use std::time::{Duration, Instant};

        use windows_sys::Win32::Foundation::{
            ERROR_IO_PENDING, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
        };
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, WriteFile};
        use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        use super::Handle;

        /// A write to a session's inbox pipe that takes longer has failed,
        /// as on Unix: a session that stops reading fills the pipe.
        pub(super) const INBOX_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

        /// A client end of a Claude Code session's inbox named pipe, opened
        /// for overlapped I/O so that a write can time out.
        pub struct InboxConn(File);

        /// Connect to a session's inbox named pipe (`\\.\pipe\...`), write
        /// only. Fails at once when the pipe does not exist or every
        /// instance is busy; the caller retries.
        pub fn open_inbox(path: &std::ffi::OsStr) -> io::Result<InboxConn> {
            OpenOptions::new()
                .write(true)
                .custom_flags(FILE_FLAG_OVERLAPPED)
                .open(path)
                .map(InboxConn)
        }

        impl io::Write for InboxConn {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                write_within(&self.0, buf, INBOX_WRITE_TIMEOUT)
            }

            /// Every write has finished when it returns.
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        /// How long a timed-out write may take to end once cancelled.
        const CANCEL_WAIT: Duration = Duration::from_secs(1);
        /// At most this many bytes per write; `write_all` sends the rest.
        const MAX_WRITE: usize = 64 * 1024;

        /// One overlapped write that fails with `TimedOut` when it has not
        /// finished within `timeout`. The bytes, the `OVERLAPPED` and the
        /// event are owned here, not borrowed. A timed-out write is
        /// cancelled and waited for up to `CANCEL_WAIT`. If it still has
        /// not ended, all three are leaked, so the kernel can never write
        /// into freed memory, and the write fails all the same: the post's
        /// retries, then exit 8, apply.
        fn write_within(file: &File, buf: &[u8], timeout: Duration) -> io::Result<usize> {
            let h = file.as_raw_handle() as HANDLE;
            // SAFETY: an unnamed, manual-reset, unsignalled event; no
            // security attributes.
            let event = unsafe { CreateEventW(null(), 1, 0, null()) };
            if event.is_null() {
                return Err(io::Error::last_os_error());
            }
            let event = Handle(event);
            let data: Box<[u8]> = buf[..buf.len().min(MAX_WRITE)].into();
            // SAFETY: an all-zero OVERLAPPED is valid (offset 0, no event).
            let mut ov: Box<OVERLAPPED> = Box::new(unsafe { zeroed() });
            ov.hEvent = event.0;
            let mut done = 0u32;
            // SAFETY: `data` holds `data.len()` bytes (at most 64 KiB);
            // `data`, `ov` and the event live until the write has ended,
            // or are leaked below.
            let started =
                unsafe { WriteFile(h, data.as_ptr(), data.len() as u32, null_mut(), &mut *ov) }
                    != 0;
            if !started {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                    return Err(e);
                }
                if !wait(&event, timeout) {
                    // SAFETY: `ov` is the pending write's. A failed cancel
                    // (the write has just ended) changes nothing here.
                    unsafe { CancelIoEx(h, &*ov) };
                    if !wait(&event, CANCEL_WAIT) {
                        std::mem::forget(data);
                        std::mem::forget(ov);
                        std::mem::forget(event);
                        return Err(timed_out(timeout));
                    }
                    // SAFETY: the write has ended; `ov` is its OVERLAPPED.
                    if unsafe { GetOverlappedResult(h, &*ov, &mut done, 0) } == 0 {
                        return Err(timed_out(timeout));
                    }
                    return Ok(done as usize);
                }
            }
            // SAFETY: the write has ended; `ov` is its OVERLAPPED.
            if unsafe { GetOverlappedResult(h, &*ov, &mut done, 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(done as usize)
        }

        /// True when `event` is signalled within `d`. A wait can time
        /// out up to one clock tick (about 16 ms) early, so it waits again
        /// until `d` has passed by the monotonic clock. A failed wait is
        /// false at once, so it never spins.
        fn wait(event: &Handle, d: Duration) -> bool {
            let deadline = Instant::now() + d;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                // Round up, so a wait of under 1 ms is not 0 ms.
                let ms = u32::try_from(left.as_micros().div_ceil(1000)).unwrap_or(u32::MAX - 1);
                // SAFETY: `event` is a live event handle.
                match unsafe { WaitForSingleObject(event.0, ms) } {
                    WAIT_OBJECT_0 => return true,
                    WAIT_TIMEOUT if Instant::now() < deadline => {}
                    _ => return false,
                }
            }
        }

        fn timed_out(timeout: Duration) -> io::Error {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("the inbox pipe took no data for {}s", timeout.as_secs()),
            )
        }

        #[cfg(test)]
        mod tests {
            use std::io::Write;
            use std::sync::mpsc;
            use std::time::{Duration, Instant};

            use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
            use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
            use windows_sys::Win32::System::Pipes::{
                CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
            };

            use super::super::Handle;
            use super::*;

            /// A session that stops reading: the write fails after
            /// `INBOX_WRITE_TIMEOUT` instead of blocking for ever (#86).
            #[test]
            fn a_write_to_a_pipe_nobody_reads_times_out() {
                let name = format!(r"\\.\pipe\cq-test-full-inbox-{}", std::process::id());
                let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
                // SAFETY: `wide` is a NUL-terminated UTF-16 name; no
                // security attributes. A small buffer that is never read.
                let server = unsafe {
                    CreateNamedPipeW(
                        wide.as_ptr(),
                        PIPE_ACCESS_INBOUND,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                        1,
                        0,
                        4096,
                        0,
                        null(),
                    )
                };
                assert!(server != INVALID_HANDLE_VALUE, "CreateNamedPipeW failed");
                let _server = Handle(server);
                let mut conn = open_inbox(std::ffi::OsStr::new(&name)).unwrap();
                let (tx, rx) = mpsc::channel();
                let started = Instant::now();
                std::thread::spawn(move || {
                    let _ = tx.send(conn.write_all(&vec![b'x'; 1 << 20]));
                });
                let res = rx
                    .recv_timeout(INBOX_WRITE_TIMEOUT + Duration::from_secs(10))
                    .expect("the write did not time out");
                let elapsed = started.elapsed();
                let e = res.expect_err("nobody reads the pipe");
                assert_eq!(e.kind(), std::io::ErrorKind::TimedOut, "{e}");
                // A write waits the full timeout, then at most `CANCEL_WAIT`.
                assert!(elapsed >= INBOX_WRITE_TIMEOUT, "{elapsed:?}");
                assert!(
                    elapsed < INBOX_WRITE_TIMEOUT + CANCEL_WAIT + Duration::from_secs(5),
                    "{elapsed:?}"
                );
            }
        }
    }

    /// Owns a process handle and closes it on drop.
    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle came from OpenProcess and is closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// The process handle, or the `GetLastError` code of the failed
    /// `OpenProcess`, read before anything else can change it.
    fn open_or_error(pid: u32, access: u32) -> std::result::Result<Handle, u32> {
        // SAFETY: plain FFI call; a null result means failure.
        let h = unsafe { OpenProcess(access, 0, pid) };
        if h.is_null() {
            // SAFETY: plain FFI call, right after the failed OpenProcess. No
            // Handle exists for the null value, so no CloseHandle runs first.
            Err(unsafe { GetLastError() })
        } else {
            Ok(Handle(h))
        }
    }

    fn open(pid: u32, access: u32) -> Option<Handle> {
        open_or_error(pid, access).ok()
    }

    /// Bytes waiting in a pipe, or `None` when the pipe is closed and empty
    /// (or is not a pipe after all).
    fn pipe_bytes(h: HANDLE) -> Option<u32> {
        let mut avail = 0u32;
        // SAFETY: no buffer is passed; avail is a live u32.
        let ok = unsafe { PeekNamedPipe(h, null_mut(), 0, null_mut(), &mut avail, null_mut()) };
        (ok != 0).then_some(avail)
    }

    /// True when stdin holds input, checked without reading it and without
    /// blocking: bytes waiting in a pipe, or a non-empty file (Git Bash may
    /// pass a heredoc either way). A console, `NUL`, a closed pipe, or an
    /// open pipe that stays empty for `PIPE_GRACE` means no input.
    pub fn stdin_has_input() -> bool {
        let h = std::io::stdin().as_raw_handle() as HANDLE;
        if h.is_null() || h as isize == -1 {
            return false;
        }
        // SAFETY: GetFileType accepts any handle value.
        match unsafe { GetFileType(h) } {
            FILE_TYPE_PIPE => {
                let until = Instant::now() + PIPE_GRACE;
                loop {
                    match pipe_bytes(h) {
                        Some(0) if Instant::now() < until => {
                            sleep(Duration::from_millis(10));
                        }
                        Some(n) => return n > 0,
                        None => return false,
                    }
                }
            }
            FILE_TYPE_DISK => {
                let mut size = 0i64;
                // SAFETY: size is a live i64.
                unsafe { GetFileSizeEx(h, &mut size) != 0 && size > 0 }
            }
            // A console or NUL (FILE_TYPE_CHAR), or unknown.
            _ => false,
        }
    }

    fn image_name(h: HANDLE) -> Option<OsString> {
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        // SAFETY: buf holds len u16 values; len is updated to the length used.
        let ok = unsafe {
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len)
        };
        (ok != 0).then(|| OsString::from_wide(&buf[..len as usize]))
    }

    /// `Some(false)` when no process has this ID or it has exited,
    /// `Some(true)` while it runs (or exists but may not be opened), and
    /// `None` when Windows does not say.
    pub fn process_alive(pid: u32) -> Option<bool> {
        let h = match open_or_error(pid, PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION) {
            Ok(h) => h,
            Err(ERROR_INVALID_PARAMETER) => return Some(false),
            Err(ERROR_ACCESS_DENIED) => return Some(true),
            Err(_) => return None,
        };
        // SAFETY: valid handle with SYNCHRONIZE access; a zero wait only checks.
        match unsafe { WaitForSingleObject(h.0, 0) } {
            WAIT_OBJECT_0 => Some(false),
            WAIT_TIMEOUT => Some(true),
            _ => None,
        }
    }

    /// The process's creation time, in 100-nanosecond steps since 1601,
    /// exactly as Windows keeps it.
    fn start_token_of(h: HANDLE) -> Option<u64> {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetProcessTimes;
        let mut times = [FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        }; 4];
        let [created, exited, kernel, user] = &mut times;
        // SAFETY: the handle has PROCESS_QUERY_LIMITED_INFORMATION access;
        // each pointer is a live FILETIME.
        if unsafe { GetProcessTimes(h, created, exited, kernel, user) } == 0 {
            return None;
        }
        Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    /// A value that tells this process from a later one with the same ID:
    /// its creation time. `None` when it cannot be read.
    pub fn start_token(pid: u32) -> Option<u64> {
        open(pid, PROCESS_QUERY_LIMITED_INFORMATION).and_then(|h| start_token_of(h.0))
    }

    /// Stop the watcher with this process ID and wait up to 5 seconds for it
    /// to exit. Refuses a process that is not a `cq` executable. Leaves a
    /// process whose start token is not `recorded`, the one its watcher
    /// recorded: its ID was reused. The handle keeps naming the process it
    /// opened, so the checks and the stop apply to one process.
    pub fn terminate(pid: u32, recorded: Option<u64>) -> Result<()> {
        let Some(h) = open(
            pid,
            PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
        ) else {
            // Already gone (or not ours to open); the lock retry decides.
            return Ok(());
        };
        let theirs =
            image_name(h.0).and_then(|p| Path::new(&p).file_name().map(|n| n.to_ascii_lowercase()));
        let mine = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_ascii_lowercase()));
        if !matches!((&theirs, &mine), (Some(t), Some(m)) if super::is_cq_name(t, m)) {
            return Err(CqError::error(format!(
                "process {pid} is not a cq watcher ({theirs:?}); not stopping it"
            )));
        }
        if super::is_other_start(start_token_of(h.0), recorded) {
            // Not the watcher that wrote the pid file; the lock retry decides.
            return Ok(());
        }
        // SAFETY: valid handle with PROCESS_TERMINATE and SYNCHRONIZE access.
        unsafe {
            if TerminateProcess(h.0, 1) == 0 {
                return Err(CqError::error(format!(
                    "could not stop the old watcher (process {pid}): {}",
                    std::io::Error::last_os_error()
                )));
            }
            WaitForSingleObject(h.0, 5000);
        }
        Ok(())
    }
}

#[cfg(unix)]
mod imp {
    use std::ffi::OsString;
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsFd, AsRawFd, RawFd};
    use std::os::unix::fs::FileTypeExt;
    use std::path::{Path, PathBuf};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    use super::{CqError, PIPE_GRACE, Result};

    /// How long `terminate` waits after SIGTERM before it sends SIGKILL.
    const KILL_AFTER: Duration = Duration::from_secs(5);
    /// A write to a session's inbox socket that takes longer has failed.
    const INBOX_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

    /// A connection to a Claude Code session's inbox socket.
    pub type InboxConn = std::os::unix::net::UnixStream;

    /// Rename `src` to `dst` in one call that fails with `AlreadyExists`
    /// when `dst` exists: `renamex_np(RENAME_EXCL)` on macOS,
    /// `renameat2(RENAME_NOREPLACE)` on Linux. Where the system or the file
    /// system has no such call, it fails with `Unsupported` and moves
    /// nothing. There is no fallback: a link-then-remove move could leave a
    /// message under two names if the process died between the two steps.
    pub fn rename_no_replace(src: &Path, dst: &Path) -> io::Result<()> {
        #[cfg(any(target_vendor = "apple", target_os = "linux"))]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let c = |p: &Path| {
                CString::new(p.as_os_str().as_bytes())
                    .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
            };
            let (from, to) = (c(src)?, c(dst)?);
            // SAFETY: both are NUL-terminated C strings that live for the call.
            #[cfg(target_vendor = "apple")]
            let rc = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
            // SAFETY: as above; AT_FDCWD makes both paths relative to the
            // current folder, as `rename` does.
            #[cfg(target_os = "linux")]
            let rc = unsafe {
                libc::renameat2(
                    libc::AT_FDCWD,
                    from.as_ptr(),
                    libc::AT_FDCWD,
                    to.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            };
            if rc == 0 {
                Ok(())
            } else {
                let e = io::Error::last_os_error();
                let code = e.raw_os_error();
                if code == Some(libc::ENOTSUP)
                    || code == Some(libc::EINVAL)
                    || code == Some(libc::ENOSYS)
                {
                    Err(unsupported(&e.to_string()))
                } else {
                    Err(e)
                }
            }
        }
        #[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
        {
            let _ = (src, dst);
            Err(unsupported("this system has no such call"))
        }
    }

    fn unsupported(why: &str) -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!("no rename that refuses to replace a file ({why}); the queue root needs one"),
        )
    }

    /// Whether the access rights let this process add files to the folder
    /// `dir`. Asks the system (`access`): nothing is written. A sandbox can
    /// still refuse a write.
    pub fn can_add_files(dir: &Path) -> io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: a NUL-terminated C string that lives for the call.
        if unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Open a file to read it, without waiting for a writer when it is a
    /// FIFO.
    pub fn open_without_waiting(path: &Path) -> io::Result<File> {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)
    }

    /// The device and inode of an open file. A removed file's inode can be
    /// given to the next new file, so callers add the modified time.
    pub fn file_id(f: &File) -> Option<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        let m = f.metadata().ok()?;
        Some((m.dev(), m.ino()))
    }

    /// The bytes that this user can still write on the volume of the folder
    /// `dir`.
    pub fn free_space(dir: &Path) -> io::Result<u64> {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        // SAFETY: an all-zero statvfs is valid, `path` is a NUL-terminated
        // string that lives for the call, and `info` receives the result.
        let mut info: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(path.as_ptr(), &mut info) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // The size of these numbers is not the same on every system.
        #[allow(clippy::unnecessary_cast)]
        let free = (info.f_bavail as u64).saturating_mul(info.f_frsize as u64);
        Ok(free)
    }

    /// Whether the folder `dir` is on a volume of another computer. `None`
    /// when the system does not say what the volume is.
    pub fn is_network_volume(dir: &Path) -> io::Result<Option<bool>> {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        // SAFETY: an all-zero statfs is valid, `path` is a NUL-terminated
        // string that lives for the call, and `info` receives the result.
        let mut info: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(path.as_ptr(), &mut info) } != 0 {
            return Err(io::Error::last_os_error());
        }
        #[cfg(target_os = "macos")]
        let is_network = Some(info.f_flags & libc::MNT_LOCAL as u32 == 0);
        // The size of this number is not the same on every system, and some
        // give it a sign. Each of these has 32 bits.
        #[cfg(target_os = "linux")]
        #[allow(clippy::unnecessary_cast)]
        let is_network = super::network_type(info.f_type as u32);
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let is_network = None;
        Ok(is_network)
    }

    /// The addresses of the network interfaces that are up, each with its
    /// interface: the name after the `%` of a link-local address. Asks only
    /// this computer.
    pub fn local_addresses() -> io::Result<Vec<(std::net::IpAddr, String)>> {
        use std::net::{Ipv4Addr, Ipv6Addr};
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: `list` receives a list that is freed below.
        if unsafe { libc::getifaddrs(&mut list) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut out = Vec::new();
        let mut entry = list as *const libc::ifaddrs;
        // SAFETY: every entry of the list is valid until it is freed.
        while let Some(e) = unsafe { entry.as_ref() } {
            entry = e.ifa_next;
            if e.ifa_addr.is_null() || e.ifa_flags & libc::IFF_UP as libc::c_uint == 0 {
                continue;
            }
            // SAFETY: an address has the structure of its family.
            let ip = unsafe {
                match i32::from((*e.ifa_addr).sa_family) {
                    libc::AF_INET => {
                        let v4 = (*(e.ifa_addr as *const libc::sockaddr_in)).sin_addr.s_addr;
                        Ipv4Addr::from(v4.to_ne_bytes()).into()
                    }
                    libc::AF_INET6 => {
                        let v6 = (*(e.ifa_addr as *const libc::sockaddr_in6))
                            .sin6_addr
                            .s6_addr;
                        let mut v6 = Ipv6Addr::from(v6).segments();
                        // macOS can keep the number of the interface here.
                        if v6[0] & 0xffc0 == 0xfe80 {
                            v6[1] = 0;
                        }
                        Ipv6Addr::from(v6).into()
                    }
                    _ => continue,
                }
            };
            // SAFETY: the name is NUL-terminated.
            let name = unsafe { std::ffi::CStr::from_ptr(e.ifa_name) };
            out.push((ip, name.to_string_lossy().into_owned()));
        }
        // SAFETY: the list of `getifaddrs`, freed once.
        unsafe { libc::freeifaddrs(list) };
        Ok(out)
    }

    /// Connect to a session's inbox Unix socket.
    pub fn open_inbox(path: &std::ffi::OsStr) -> io::Result<InboxConn> {
        let s = InboxConn::connect(path)?;
        s.set_write_timeout(Some(INBOX_WRITE_TIMEOUT))?;
        Ok(s)
    }

    /// Bytes waiting to be read on `fd` (a pipe or socket), or `None` when
    /// the count is not available.
    fn bytes_waiting(fd: RawFd) -> Option<usize> {
        let mut n: libc::c_int = 0;
        // SAFETY: FIONREAD writes one c_int to a live c_int.
        let r = unsafe { libc::ioctl(fd, libc::FIONREAD, &mut n) };
        (r == 0).then_some(n.max(0) as usize)
    }

    /// True when stdin holds input, checked without reading it and without
    /// blocking: bytes waiting in a pipe or socket, or a non-empty file. A
    /// terminal, `/dev/null`, a closed pipe, or an open pipe that stays
    /// empty for `PIPE_GRACE` means no input. A socket counts as a pipe:
    /// Node's child-process pipes (Claude Code's tools and hooks) are
    /// socket pairs on Unix.
    pub fn stdin_has_input() -> bool {
        let stdin = io::stdin();
        let fd = stdin.as_fd();
        let Ok(meta) = fd
            .try_clone_to_owned()
            .map(File::from)
            .and_then(|f| f.metadata())
        else {
            return false;
        };
        let kind = meta.file_type();
        if kind.is_file() {
            return meta.len() > 0;
        }
        if !(kind.is_fifo() || kind.is_socket()) {
            // A terminal, /dev/null, or unknown.
            return false;
        }
        let raw = fd.as_raw_fd();
        let until = Instant::now() + PIPE_GRACE;
        loop {
            match bytes_waiting(raw) {
                Some(0) => {}
                Some(_) => return true,
                None => return false,
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let mut p = libc::pollfd {
                fd: raw,
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = left.as_millis().clamp(1, 1000) as libc::c_int;
            // SAFETY: one live pollfd.
            let n = unsafe { libc::poll(&mut p, 1, ms) };
            if n > 0 {
                // Readable or hung up: bytes, or the end of the input.
                return bytes_waiting(raw).is_some_and(|b| b > 0);
            }
            if n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return false;
            }
            // Timed out or interrupted: check the clock again.
        }
    }

    /// The executable of a running process.
    #[cfg(target_os = "macos")]
    fn exe_path(pid: libc::pid_t) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: buf holds buf.len() bytes; the call writes at most that many.
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n <= 0 {
            return None;
        }
        buf.truncate(n as usize);
        Some(PathBuf::from(OsString::from_vec(buf)))
    }

    /// The executable of a running process.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn exe_path(pid: libc::pid_t) -> Option<PathBuf> {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let p = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        // A binary replaced by a rebuild shows as "<path> (deleted)".
        let bytes = p.as_os_str().as_bytes();
        let bytes = bytes.strip_suffix(b" (deleted)").unwrap_or(bytes);
        Some(PathBuf::from(OsString::from_vec(bytes.to_vec())))
    }

    /// The command name of a running process, from `ps`.
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    fn exe_path(pid: libc::pid_t) -> Option<PathBuf> {
        let out = std::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "comm="])
            .output()
            .ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        let name = text.trim();
        (out.status.success() && !name.is_empty()).then(|| PathBuf::from(name))
    }

    fn exe_name(p: &Path) -> Option<OsString> {
        p.file_name().map(|n| n.to_ascii_lowercase())
    }

    /// `Ok` when the process runs an executable with our file name, or a
    /// renamed copy of it; else its file name, if known.
    fn check_cq(pid: libc::pid_t) -> std::result::Result<(), Option<OsString>> {
        let theirs = exe_path(pid).and_then(|p| exe_name(&p));
        let mine = std::env::current_exe().ok().and_then(|p| exe_name(&p));
        match (&theirs, &mine) {
            (Some(t), Some(m)) if super::is_cq_name(t, m) => Ok(()),
            _ => Err(theirs),
        }
    }

    /// A value that tells this process from a later one with the same ID:
    /// its start time in microseconds, from `proc_pidinfo`. `None` when it
    /// cannot be read.
    #[cfg(target_os = "macos")]
    pub fn start_token(pid: u32) -> Option<u64> {
        let pid = libc::pid_t::try_from(pid).ok().filter(|p| *p > 0)?;
        // SAFETY: proc_bsdinfo is plain data, for which all zeros is valid.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: info is a live proc_bsdinfo of `size` bytes.
        let n = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
        };
        if n != size {
            return None;
        }
        info.pbi_start_tvsec
            .checked_mul(1_000_000)?
            .checked_add(info.pbi_start_tvusec)
    }

    /// A value that tells this process from a later one with the same ID:
    /// its start time in clock ticks after boot, field 22 of
    /// `/proc/<pid>/stat`. Unlike a wall-clock time, it does not move when
    /// the clock is set. `None` when it cannot be read.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn start_token(pid: u32) -> Option<u64> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The command name in field 2 is in brackets and may hold spaces
        // and brackets; field 3 follows its last `)`.
        let rest = &stat[stat.rfind(')')? + 1..];
        rest.split_whitespace().nth(19)?.parse().ok()
    }

    /// Not known on other systems: only the executable name is checked.
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    pub fn start_token(_pid: u32) -> Option<u64> {
        None
    }

    /// True while the process exists and we may signal it.
    fn alive(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks; pid is positive.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// `Some(false)` when no process has this ID, `Some(true)` while one
    /// exists (signal 0 succeeds, or is refused with EPERM), and `None` for
    /// an ID that cannot be checked or another error.
    pub fn process_alive(pid: u32) -> Option<bool> {
        // 0 and negative values would name process groups.
        let raw = libc::pid_t::try_from(pid).ok().filter(|p| *p > 0)?;
        if alive(raw) {
            return Some(true);
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Some(false),
            Some(libc::EPERM) => Some(true),
            _ => None,
        }
    }

    /// Stop the watcher with this process ID: SIGTERM, then SIGKILL if it
    /// has not exited after 5 seconds. Refuses a process that is not a `cq`
    /// executable. Leaves a process whose start token is not `recorded`,
    /// the one its watcher recorded: its ID was reused. Both checks run
    /// again before SIGKILL.
    pub fn terminate(pid: u32, recorded: Option<u64>) -> Result<()> {
        // 0 and negative values would signal process groups.
        let raw = libc::pid_t::try_from(pid).unwrap_or(0);
        if raw <= 0 || !alive(raw) {
            // Already gone (or not ours to signal); the lock retry decides.
            return Ok(());
        }
        if let Err(theirs) = check_cq(raw) {
            return Err(CqError::error(format!(
                "process {pid} is not a cq watcher ({theirs:?}); not stopping it"
            )));
        }
        if super::is_other_start(start_token(pid), recorded) {
            // Not the watcher that wrote the pid file; the lock retry decides.
            return Ok(());
        }
        // SAFETY: plain FFI call on a positive pid.
        if unsafe { libc::kill(raw, libc::SIGTERM) } != 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::ESRCH) {
                return Ok(());
            }
            return Err(CqError::error(format!(
                "could not stop the old watcher (process {pid}): {e}"
            )));
        }
        let until = Instant::now() + KILL_AFTER;
        while alive(raw) {
            if Instant::now() >= until {
                // Check again: the ID may belong to a new process by now.
                if check_cq(raw).is_ok() && !super::is_other_start(start_token(pid), recorded) {
                    // SAFETY: plain FFI call on a positive pid.
                    unsafe { libc::kill(raw, libc::SIGKILL) };
                }
                break;
            }
            sleep(Duration::from_millis(50));
        }
        Ok(())
    }
}

/// An owned agent process and its tree: a Job Object on Windows, a process
/// group on Unix. Only the spawning `cq` holds the non-inheritable job
/// handle. For `spawn_agent` the job kills the tree when that handle closes,
/// so even forced dispatcher termination kills it; a `spawn_tree` job does
/// not.
pub struct Agent {
    pub child: std::process::Child,
    #[cfg(windows)]
    job: std::os::windows::io::OwnedHandle,
}

#[cfg(windows)]
mod agent_windows {
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use std::ptr::null;
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread,
        THREAD_SUSPEND_RESUME,
    };

    fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            // SAFETY: successful Win32 call returned a new owned handle.
            Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
        }
    }

    // Stable Rust cannot access Child's primary thread handle. A process
    // created suspended has not run any user code; enumerate its initial
    // thread and resume it only after successful job assignment.
    fn resume(pid: u32) -> io::Result<()> {
        // SAFETY: creates a thread snapshot; it is closed by OwnedHandle.
        let snapshot = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
        // SAFETY: THREADENTRY32 is a plain Win32 output structure.
        let mut entry: THREADENTRY32 = unsafe { zeroed() };
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        // SAFETY: snapshot and output pointer are valid.
        let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
        while found != 0 {
            if entry.th32OwnerProcessID == pid {
                // SAFETY: opens only the suspended child's thread.
                let thread =
                    owned(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) })?;
                // SAFETY: thread is an owned handle with suspend/resume access.
                let previous = unsafe { ResumeThread(thread.as_raw_handle()) };
                if previous == u32::MAX {
                    return Err(io::Error::last_os_error());
                }
                // A running helper thread is not proof that the suspended
                // primary thread resumed. Continue until a suspended thread ran.
                if previous > 0 {
                    return Ok(());
                }
            }
            // SAFETY: snapshot and output pointer remain valid.
            found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
        }
        Err(io::Error::other("could not find suspended agent thread"))
    }

    pub fn spawn(
        command: &mut std::process::Command,
        kill_on_close: bool,
    ) -> io::Result<super::Agent> {
        // SAFETY: null security attributes make the job non-inheritable;
        // null name prevents any other process opening it by name.
        let job = owned(unsafe { CreateJobObjectW(null(), null()) })?;
        if kill_on_close {
            // SAFETY: plain Win32 configuration structure, zero is valid initially.
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: live job and correctly sized configuration buffer.
            if unsafe {
                SetInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of_val(&limits) as u32,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_SUSPENDED);
        let mut child = command.spawn()?;
        // SAFETY: Child owns a live process handle. No agent code has run.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        if let Err(error) = resume(child.id()) {
            // The process is still suspended, and a job without
            // kill-on-close does not end it when dropped.
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(super::Agent { child, job })
    }
}

/// Start a `cq dispatch` agent in its own job or process group. On Windows
/// the tree ends when `cq` exits, however it exits.
pub fn spawn_agent(command: &mut std::process::Command) -> std::io::Result<Agent> {
    spawn_group(command, true)
}

/// Start `command` in its own job or process group that outlives `cq`: the
/// tree runs on when `cq` exits, and `stop_agent` still ends all of it. Used
/// for `--to-agy` turns, which may finish after the watcher stops.
pub fn spawn_tree(command: &mut std::process::Command) -> std::io::Result<Agent> {
    spawn_group(command, false)
}

fn spawn_group(command: &mut std::process::Command, kill_on_close: bool) -> std::io::Result<Agent> {
    #[cfg(windows)]
    {
        agent_windows::spawn(command, kill_on_close)
    }
    #[cfg(unix)]
    {
        // A process group never ends with its creator.
        let _ = kill_on_close;
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        command.spawn().map(|child| Agent { child })
    }
}

/// Stop the owned job/process group, even if its original process just exited.
/// No taskkill invocation or process-ID lookup can race with process exit.
pub fn stop_agent(agent: &mut Agent) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the job handle stays owned by Agent throughout this call.
        if unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(agent.job.as_raw_handle(), 1)
        } == 0
        {
            return Err(CqError::io(
                "stop agent job",
                std::io::Error::last_os_error(),
            ));
        }
    }
    #[cfg(unix)]
    {
        // SAFETY: spawn_agent made this child's PID its process group ID.
        if unsafe { libc::kill(-(agent.child.id() as i32), libc::SIGKILL) } != 0 {
            let error = std::io::Error::last_os_error();
            let gone = match error.raw_os_error() {
                Some(libc::ESRCH) => true,
                // macOS gives EPERM, not ESRCH, for a group whose only
                // process has exited and is not reaped yet. A group with a
                // live process would have taken the signal.
                Some(libc::EPERM) => matches!(agent.child.try_wait(), Ok(Some(_))),
                _ => false,
            };
            if !gone {
                return Err(CqError::io("stop agent process group", error));
            }
        }
    }
    agent
        .child
        .wait()
        .map_err(|e| CqError::io("reap agent", e))?;
    Ok(())
}

static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The signal number (Unix) or console event (Windows) seen last, or -1.
static SIGNAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
/// Windows: Ctrl+C and Ctrl+Break set `INTERRUPTED` instead of ending the
/// process (`install_interrupt_handler`).
#[cfg(windows)]
static CATCH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True once Ctrl+C or Ctrl+Break (Windows console) or SIGINT, SIGTERM or
/// SIGHUP (Unix) arrived after `install_interrupt_handler`. Used by
/// `dispatch` and by `watch --to-inbox` and `--to-codex`.
pub fn interrupted() -> bool {
    INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed)
}

/// The name of the signal or console event that arrived last, such as
/// `SIGTERM` or `CTRL_C_EVENT`.
pub fn signal_name() -> Option<&'static str> {
    let n = SIGNAL.load(std::sync::atomic::Ordering::Relaxed);
    (n >= 0).then(|| name_of(n))
}

#[cfg(windows)]
fn name_of(n: i32) -> &'static str {
    match n {
        0 => "CTRL_C_EVENT",
        1 => "CTRL_BREAK_EVENT",
        2 => "CTRL_CLOSE_EVENT",
        5 => "CTRL_LOGOFF_EVENT",
        6 => "CTRL_SHUTDOWN_EVENT",
        _ => "CTRL_UNKNOWN_EVENT",
    }
}

#[cfg(unix)]
fn name_of(n: i32) -> &'static str {
    match n {
        libc::SIGINT => "SIGINT",
        libc::SIGTERM => "SIGTERM",
        libc::SIGHUP => "SIGHUP",
        _ => "SIGNAL",
    }
}

/// Catch Ctrl+C and Ctrl+Break (Windows console) or SIGINT, SIGTERM and
/// SIGHUP (Unix): `interrupted` turns true and the caller stops in its own
/// time. On Windows, a console close, logoff or shutdown still ends the
/// process; the watcher's exit line is written first (`exitlog`).
pub fn install_interrupt_handler() -> Result<()> {
    INTERRUPTED.store(false, std::sync::atomic::Ordering::Relaxed);
    #[cfg(windows)]
    {
        CATCH.store(true, std::sync::atomic::Ordering::Relaxed);
        install_console_handler()?;
    }
    #[cfg(unix)]
    {
        extern "C" fn on_interrupt(sig: libc::c_int) {
            SIGNAL.store(sig, std::sync::atomic::Ordering::Relaxed);
            INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        // SAFETY: static signal handler only writes atomics.
        unsafe {
            if libc::signal(
                libc::SIGINT,
                on_interrupt as *const () as libc::sighandler_t,
            ) == libc::SIG_ERR
                || libc::signal(
                    libc::SIGTERM,
                    on_interrupt as *const () as libc::sighandler_t,
                ) == libc::SIG_ERR
                || libc::signal(
                    libc::SIGHUP,
                    on_interrupt as *const () as libc::sighandler_t,
                ) == libc::SIG_ERR
            {
                return Err(CqError::io(
                    "install signal handler",
                    std::io::Error::last_os_error(),
                ));
            }
        }
    }
    Ok(())
}

/// For a watcher under a Monitor, which keeps the default handling: on
/// Windows, each console event (Ctrl+C, Ctrl+Break, close, logoff,
/// shutdown) writes the watcher's exit line, then ends the process as
/// before. Nothing on Unix, where a handler that writes a file is not
/// async-signal-safe; the next watcher logs the exit instead.
pub fn install_exit_log_handler() -> Result<()> {
    #[cfg(windows)]
    {
        CATCH.store(false, std::sync::atomic::Ordering::Relaxed);
        install_console_handler()?;
    }
    Ok(())
}

#[cfg(windows)]
fn install_console_handler() -> Result<()> {
    /// Windows runs this on a new thread. Returning 0 passes the event to
    /// the default handler, which ends the process.
    unsafe extern "system" fn on_console(kind: u32) -> i32 {
        use std::sync::atomic::Ordering::Relaxed;
        let n = i32::try_from(kind).unwrap_or(i32::MAX);
        SIGNAL.store(n, Relaxed);
        if kind <= 1 && CATCH.load(Relaxed) {
            INTERRUPTED.store(true, Relaxed);
            return 1;
        }
        crate::exitlog::signalled(name_of(n));
        0
    }
    // SAFETY: a static handler that touches only atomics and the exit log.
    if unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_console), 1) }
        == 0
    {
        return Err(CqError::io(
            "install interrupt handler",
            std::io::Error::last_os_error(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        free_space, is_cq_name, is_network_volume, is_other_start, local_addresses, network_type,
        process_alive, start_token,
    };
    use std::ffi::OsStr;

    /// Every system has a loopback interface.
    #[test]
    fn this_computer_has_its_loopback_address() {
        let all = local_addresses().unwrap();
        let loopback = all.iter().find(|(ip, _)| ip.is_loopback());
        assert!(!loopback.expect("a loopback address").1.is_empty());
    }

    #[test]
    fn the_free_space_is_that_of_a_folder_that_exists() {
        let dir = tempfile::tempdir().unwrap();
        // Nothing was written there yet, and no disk is this large.
        let free = free_space(dir.path()).unwrap();
        assert!(free > 0 && free < 1 << 60, "{free}");
        assert!(free_space(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn a_temporary_folder_is_not_on_another_computer() {
        let dir = tempfile::tempdir().unwrap();
        // `None` on a Linux with an unusual volume: never a wrong `true`.
        assert_ne!(is_network_volume(dir.path()).unwrap(), Some(true));
        #[cfg(any(windows, target_os = "macos"))]
        assert_eq!(is_network_volume(dir.path()).unwrap(), Some(false));
        assert!(is_network_volume(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn a_volume_type_that_can_be_either_is_not_known() {
        assert_eq!(network_type(0x6969), Some(true));
        assert_eq!(network_type(0xFF53_4D42), Some(true));
        assert_eq!(network_type(0xEF53), Some(false));
        // FUSE, which sshfs also uses, and 9p, which WSL uses for C:.
        assert_eq!(network_type(0x6573_5546), None);
        assert_eq!(network_type(0x0102_1997), None);
    }

    /// This process has a start token, and it does not change.
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn this_process_has_a_steady_start_token() {
        let token = start_token(std::process::id());
        assert!(token.is_some());
        assert_eq!(start_token(std::process::id()), token);
    }

    #[test]
    fn only_a_known_other_start_counts_as_reused() {
        assert!(is_other_start(Some(2), Some(1)));
        assert!(!is_other_start(Some(1), Some(1)));
        assert!(!is_other_start(None, Some(1)));
        assert!(!is_other_start(Some(1), None));
    }

    #[test]
    fn this_process_is_alive_and_an_exited_child_is_not() {
        assert_eq!(process_alive(std::process::id()), Some(true));
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        child.wait().unwrap();
        // While `child` holds its handle, Windows does not reuse the ID.
        assert_eq!(process_alive(child.id()), Some(false));
    }

    /// No process has this ID, so OpenProcess fails. Its error code must reach
    /// `process_alive` unchanged (an early CloseHandle(NULL) once turned
    /// ERROR_INVALID_PARAMETER into ERROR_INVALID_HANDLE, which read as "not
    /// known" and let a dead watcher count as running).
    #[cfg(windows)]
    #[test]
    fn a_pid_that_cannot_be_opened_is_not_alive() {
        assert_eq!(process_alive(0xFFFF_FFFC), Some(false));
    }

    fn ok(theirs: &str, mine: &str) -> bool {
        is_cq_name(OsStr::new(theirs), OsStr::new(mine))
    }

    #[test]
    fn accepts_our_name_and_renamed_copies() {
        assert!(ok("cq.exe", "cq.exe"));
        assert!(ok("cq.exe.old-0156", "cq.exe"));
        assert!(ok("cq.old-2026-10-28-2333.exe", "cq.exe"));
        assert!(ok("cq.old.exe", "cq.exe"));
        assert!(ok("cq.exe.old", "cq.exe"));
        assert!(ok("cq", "cq"));
        assert!(ok("cq.old-0156", "cq"));
    }

    #[test]
    fn refuses_other_names() {
        assert!(!ok("notepad.exe", "cq.exe"));
        assert!(!ok("cqx.exe", "cq.exe"));
        assert!(!ok("cq-helper.exe", "cq.exe"));
        assert!(!ok("cq_old.exe", "cq.exe"));
        assert!(!ok("old.cq.exe", "cq.exe"));
        assert!(!ok("cq.helper.exe", "cq.exe"));
        assert!(!ok("cq.exe.bak", "cq.exe"));
        assert!(!ok("cq.older.exe", "cq.exe"));
        assert!(!ok("cq.exe.older", "cq.exe"));
        assert!(!ok("cq.exe.helper", "cq.exe"));
        assert!(!ok("cq.old_1.exe", "cq.exe"));
        assert!(!ok("cq.helper", "cq"));
        assert!(!ok("cqd", "cq"));
        assert!(!ok("", "cq.exe"));
        assert!(!ok("cq.exe", ""));
    }
}
