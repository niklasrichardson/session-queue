//! Wait until a socket has something to do, for a limited time. The standard
//! library has only the time-outs of the socket. On Windows, a read that
//! meets its time-out at the moment that bytes arrive can fail with "I/O
//! operation is in progress", and can lose the bytes.

use std::io;
use std::net::TcpStream;
use std::time::Duration;

#[derive(Clone, Copy)]
pub enum For {
    Reading,
    Writing,
}

#[cfg(test)]
thread_local! {
    /// How often this thread has asked the system.
    pub static ASKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Done once, after the next answer of the system.
    pub static AFTER: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// The time is over, or a signal came earlier.
    Nothing,
    /// There are bytes, or there is room.
    Ready,
    /// The connection has ended, at least from the other side. What it sent
    /// before can still be read. A write can work or not.
    Ended,
}

pub fn poll(tcp: &TcpStream, what: For, wait: Duration) -> io::Result<Found> {
    // Rounded up, or the last millisecond would be a busy loop.
    let wait = wait.as_micros().div_ceil(1000);
    #[cfg(test)]
    ASKED.with(|n| n.set(n.get() + 1));
    let found = ask(tcp, what, i32::try_from(wait).unwrap_or(i32::MAX));
    #[cfg(test)]
    if let Some(act) = AFTER.take() {
        act();
    }
    match found {
        Ok((0, _)) => Ok(Found::Nothing),
        Ok((_, true)) => Ok(Found::Ready),
        Ok((_, false)) => Ok(Found::Ended),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(Found::Nothing),
        Err(e) => Err(e),
    }
}

/// The number of sockets with an event, and whether it is the wanted one.
#[cfg(windows)]
fn ask(tcp: &TcpStream, what: For, wait: i32) -> io::Result<(i32, bool)> {
    use std::os::windows::io::AsRawSocket;

    use windows_sys::Win32::Networking::WinSock::{
        POLLRDNORM, POLLWRNORM, SOCKET, SOCKET_ERROR, WSAPOLLFD, WSAPoll,
    };

    let mut fd = WSAPOLLFD {
        fd: tcp.as_raw_socket() as SOCKET,
        events: match what {
            For::Reading => POLLRDNORM,
            For::Writing => POLLWRNORM,
        },
        revents: 0,
    };
    // SAFETY: one entry, which lives until the call returns. `tcp` keeps the
    // socket open.
    match unsafe { WSAPoll(&mut fd, 1, wait) } {
        SOCKET_ERROR => Err(io::Error::last_os_error()),
        n => Ok((n, fd.revents & fd.events != 0)),
    }
}

#[cfg(unix)]
fn ask(tcp: &TcpStream, what: For, wait: i32) -> io::Result<(i32, bool)> {
    use std::os::fd::AsRawFd;

    let mut fd = libc::pollfd {
        fd: tcp.as_raw_fd(),
        events: match what {
            For::Reading => libc::POLLIN,
            For::Writing => libc::POLLOUT,
        },
        revents: 0,
    };
    // SAFETY: one entry, which lives until the call returns. `tcp` keeps the
    // descriptor open.
    match unsafe { libc::poll(&mut fd, 1, wait) } {
        -1 => Err(io::Error::last_os_error()),
        n => Ok((n, fd.revents & fd.events != 0)),
    }
}
