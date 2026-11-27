// SPDX-License-Identifier: GPL-3.0-or-later
//! The event loop plumbing: epoll and signalfd.

use common::sys::check;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

pub struct Epoll {
    fd: OwnedFd,
}

/// What an epoll event is about. Packed into the event's u64.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Token {
    Signal,
    Listener,
    Client(u64),
    Output(usize),
    Notify(usize),
    ReadyFd(usize),
    Listen(usize),
}

impl Token {
    fn pack(self) -> u64 {
        let (kind, n) = match self {
            Token::Signal => (1, 0),
            Token::Listener => (2, 0),
            Token::Client(id) => (3, id),
            Token::Output(i) => (4, i as u64),
            Token::Notify(i) => (5, i as u64),
            Token::ReadyFd(i) => (6, i as u64),
            Token::Listen(i) => (7, i as u64),
        };
        (kind << 48) | (n & 0xffff_ffff_ffff)
    }

    fn unpack(v: u64) -> Option<Token> {
        let n = v & 0xffff_ffff_ffff;
        Some(match v >> 48 {
            1 => Token::Signal,
            2 => Token::Listener,
            3 => Token::Client(n),
            4 => Token::Output(n as usize),
            5 => Token::Notify(n as usize),
            6 => Token::ReadyFd(n as usize),
            7 => Token::Listen(n as usize),
            _ => return None,
        })
    }
}

pub const READ: u32 = libc::EPOLLIN as u32;
pub const WRITE: u32 = libc::EPOLLOUT as u32;

impl Epoll {
    pub fn new() -> io::Result<Epoll> {
        let fd = check(unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) })?;
        Ok(Epoll { fd: unsafe { OwnedFd::from_raw_fd(fd) } })
    }

    fn ctl(&self, op: i32, fd: RawFd, token: Token, events: u32) -> io::Result<()> {
        let mut ev = libc::epoll_event { events, u64: token.pack() };
        check(unsafe { libc::epoll_ctl(self.fd.as_raw_fd(), op, fd, &mut ev) })?;
        Ok(())
    }

    pub fn add(&self, fd: RawFd, token: Token, events: u32) -> io::Result<()> {
        self.ctl(libc::EPOLL_CTL_ADD, fd, token, events)
    }

    pub fn modify(&self, fd: RawFd, token: Token, events: u32) -> io::Result<()> {
        self.ctl(libc::EPOLL_CTL_MOD, fd, token, events)
    }

    pub fn remove(&self, fd: RawFd) {
        unsafe { libc::epoll_ctl(self.fd.as_raw_fd(), libc::EPOLL_CTL_DEL, fd, std::ptr::null_mut()) };
    }

    /// Wait for events. `timeout_ms` of -1 waits forever.
    pub fn wait(&self, timeout_ms: i32) -> io::Result<Vec<(Token, u32)>> {
        let mut events: [libc::epoll_event; 64] = unsafe { std::mem::zeroed() };
        let n = unsafe { libc::epoll_wait(self.fd.as_raw_fd(), events.as_mut_ptr(), 64, timeout_ms) };
        if n == -1 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                return Ok(Vec::new());
            }
            return Err(e);
        }
        Ok(events[..n as usize]
            .iter()
            .filter_map(|e| Token::unpack(e.u64).map(|t| (t, e.events)))
            .collect())
    }
}

/// Signals delivered through a file descriptor instead of handlers.
pub struct SignalFd {
    pub fd: OwnedFd,
}

impl SignalFd {
    /// Block `signals` for the process and create a signalfd for them.
    pub fn new(signals: &[i32]) -> io::Result<SignalFd> {
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for &s in signals {
                libc::sigaddset(&mut set, s);
            }
            check(libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()))?;
            let fd = check(libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK))?;
            Ok(SignalFd { fd: OwnedFd::from_raw_fd(fd) })
        }
    }

    /// Read all pending signal numbers.
    pub fn read(&self) -> Vec<i32> {
        let mut out = Vec::new();
        loop {
            let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of::<libc::signalfd_siginfo>();
            let n = unsafe { libc::read(self.fd.as_raw_fd(), &mut info as *mut _ as *mut libc::c_void, size) };
            if n != size as isize {
                return out;
            }
            out.push(info.ssi_signo as i32);
        }
    }
}

/// Set O_NONBLOCK on a file descriptor.
pub fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    let flags = check(unsafe { libc::fcntl(fd, libc::F_GETFL) })?;
    check(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) })?;
    Ok(())
}

/// A pipe with both ends close-on-exec, the read end non-blocking.
pub fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    check(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) })?;
    let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    set_nonblocking(r.as_raw_fd())?;
    Ok((r, w))
}
