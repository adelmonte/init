// SPDX-License-Identifier: GPL-3.0-or-later
//! Forwarding service output to the system log at /dev/log.
//!
//! Whatever syslog daemon is installed (socklog, syslog-ng, rsyslog,
//! busybox syslogd...) receives the lines, tagged with the service name.
//! Before a syslog daemon is up, lines are kept in memory only.

use std::os::unix::net::UnixDatagram;
use std::time::{Duration, Instant};

use common::paths::Mode;

pub struct Syslog {
    sock: Option<UnixDatagram>,
    last_try: Option<Instant>,
    /// Priority: facility daemon (system) or user, severity info.
    pri: u8,
}

impl Syslog {
    pub fn new(mode: Mode) -> Syslog {
        let facility = match mode {
            Mode::System => 3,
            Mode::User => 1,
        };
        Syslog { sock: None, last_try: None, pri: facility * 8 + 6 }
    }

    pub fn send(&mut self, tag: &str, pid: i32, line: &str) {
        if self.sock.is_none() {
            // Don't hammer a missing /dev/log; try at most once a second.
            if self.last_try.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
                return;
            }
            self.last_try = Some(Instant::now());
            let Ok(sock) = UnixDatagram::unbound() else { return };
            if sock.connect("/dev/log").is_err() {
                return;
            }
            let _ = sock.set_nonblocking(true);
            self.sock = Some(sock);
        }
        let msg = if pid > 0 {
            format!("<{}>{tag}[{pid}]: {line}", self.pri)
        } else {
            format!("<{}>{tag}: {line}", self.pri)
        };
        if let Some(sock) = &self.sock {
            if let Err(e) = sock.send(msg.as_bytes()) {
                if e.kind() != std::io::ErrorKind::WouldBlock {
                    self.sock = None;
                }
            }
        }
    }
}
