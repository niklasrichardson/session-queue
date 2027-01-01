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

/// The next read or write will not block: there are bytes or room, or the
/// connection has ended. False when the time is over, or earlier after a
/// signal.
pub fn is_ready(tcp: &TcpStream, what: For, wait: Duration) -> io::Result<bool> {
    // Rounded up, or the last millisecond would be a busy loop.
    let wait = wait.as_micros().div_ceil(1000);
    match poll(tcp, what, i32::try_from(wait).unwrap_or(i32::MAX)) {
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(false),
        done => done,
    }
}

#[cfg(windows)]
fn poll(tcp: &TcpStream, what: For, wait: i32) -> io::Result<bool> {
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
        n => Ok(n > 0),
    }
}

#[cfg(unix)]
fn poll(tcp: &TcpStream, what: For, wait: i32) -> io::Result<bool> {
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
        n => Ok(n > 0),
    }
}
