// SPDX-License-Identifier: GPL-3.0-or-later
//! Status lines on the console, written without ever blocking.
//!
//! A console can stop accepting output (Ctrl-S, Scroll Lock, a serial line
//! with flow control). Writing to it normally would then freeze the whole
//! supervisor, so lines are queued and written only as fast as the console
//! takes them. While a service that uses the console runs (a disk password
//! prompt), lines are held back so they don't land in the middle of it.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;

const MAX_BACKLOG: usize = 256 * 1024;

pub struct Console {
    file: Option<File>,
    backlog: VecDeque<u8>,
    dropped: bool,
    /// Don't write now (a console service is running).
    pub held: bool,
}

impl Console {
    pub fn new() -> Console {
        // Re-opening our stderr gives a separate open file, so making it
        // non-blocking doesn't affect anyone else sharing the console.
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
            .open("/proc/self/fd/2")
            .ok();
        Console { file, backlog: VecDeque::new(), dropped: false, held: false }
    }

    pub fn line(&mut self, text: &str) {
        if self.backlog.len() + text.len() + 1 > MAX_BACKLOG {
            self.dropped = true;
            return;
        }
        self.backlog.extend(text.as_bytes());
        self.backlog.push_back(b'\n');
        self.flush();
    }

    pub fn pending(&self) -> bool {
        !self.backlog.is_empty() && !self.held && self.file.is_some()
    }

    pub fn flush(&mut self) {
        if self.held {
            return;
        }
        let Some(f) = self.file.as_mut() else {
            self.backlog.clear();
            return;
        };
        if self.dropped && self.backlog.is_empty() {
            self.dropped = false;
            self.backlog.extend(b"supervisor: (some console messages were dropped)\n");
        }
        while !self.backlog.is_empty() {
            let (a, _) = self.backlog.as_slices();
            match f.write(a) {
                Ok(0) => return,
                Ok(n) => {
                    self.backlog.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(_) => {
                    // The console is gone (hung up serial line). Stop trying.
                    self.file = None;
                    self.backlog.clear();
                    return;
                }
            }
        }
    }
}
