// SPDX-License-Identifier: GPL-3.0-or-later
//! The live state of one service.

use std::collections::VecDeque;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::time::Instant;

use common::config::Service;
use common::protocol::LogLine;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Not running.
    Stopped,
    /// Wants to start, waiting for dependencies or a restart delay.
    Waiting,
    /// Process started but not ready yet (or a oneshot still running).
    Starting,
    /// Up and ready.
    Running,
    /// An `on-demand` service with its sockets open, waiting for the first
    /// connection to start the program.
    Listening,
    /// A oneshot that finished successfully, or a service with no `run`.
    Done,
    /// Being stopped.
    Stopping,
    /// Ended with an error and won't restart on its own.
    Failed,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Stopped => "stopped",
            State::Waiting => "waiting",
            State::Starting => "starting",
            State::Running => "running",
            State::Listening => "listening",
            State::Done => "done",
            State::Stopping => "stopping",
            State::Failed => "failed",
        }
    }

    /// Up and usable by services that depend on it.
    pub fn ready(self) -> bool {
        matches!(self, State::Running | State::Done | State::Listening)
    }

    /// Has (or may have) processes or work in progress.
    pub fn active(self) -> bool {
        matches!(self, State::Starting | State::Running | State::Done | State::Stopping | State::Listening)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deadline {
    /// Not ready in time: kill and count as a failure.
    StartTimeout,
    /// Didn't stop in time: SIGKILL everything.
    StopKill,
    /// Still not gone after SIGKILL (stuck in the kernel): stop waiting.
    Abandon,
}

pub const KEEP_LINES: usize = 200;

pub struct Svc {
    pub name: String,
    /// The service file, even when it has errors.
    pub file: Option<PathBuf>,
    pub def: Result<Service, String>,
    /// The file was changed into something broken while the service was
    /// running; it keeps the last good settings until this is fixed.
    pub file_problem: Option<String>,
    /// Its file was deleted. Once stopped, it's left out of lists.
    pub removed: bool,
    pub state: State,
    pub target: Target,
    /// Start again once stopped (set by `restart`).
    pub restart_after_stop: bool,
    /// Main process.
    pub pid: Option<i32>,
    /// The launcher of a `forking` service, until it exits.
    pub launcher_pid: Option<i32>,
    /// The `stop` command while it runs.
    pub stop_pid: Option<i32>,
    pub since: Instant,
    pub started_at: Option<Instant>,
    pub ready_at: Option<Instant>,
    /// The first start and readiness since the supervisor started, for
    /// `svctrl timeline`; later restarts don't move them.
    pub first_started_at: Option<Instant>,
    pub first_ready_at: Option<Instant>,
    pub restart_times: VecDeque<Instant>,
    pub restarts: u32,
    pub restart_at: Option<Instant>,
    pub deadline: Option<(Instant, Deadline)>,
    /// When to print "ok" for a plain daemon, if it is still running then.
    pub announce_at: Option<Instant>,
    /// Next time to check a `ready = "file:..."` path.
    pub poll_at: Option<Instant>,
    /// Process group of the main process (its pid, thanks to setsid).
    pub pgid: Option<i32>,
    /// When the process group's first process started (see leftovers.rs).
    pub pgid_start: u64,
    pub reason: Option<String>,
    /// Failure message to use when the process we just killed exits.
    pub pending_failure: Option<String>,
    pub status_text: Option<String>,
    pub output: Output,
    pub notify: Option<UnixDatagram>,
    pub ready_pipe: Option<OwnedFd>,
    pub cgroup: Option<PathBuf>,
    /// Crashes in a row, for growing restart delays.
    pub crash_streak: u32,
    /// The program said not to restart it (a `give-up-codes` exit).
    pub no_restart: bool,
    /// When the program must have sent WATCHDOG=1 by; `watchdog_kill` once
    /// it has been sent SIGABRT for missing it.
    pub watchdog_at: Option<Instant>,
    pub watchdog_kill: bool,
    /// Processes from the last run that wouldn't die (stuck in the kernel):
    /// their cgroup and process group. The service can't start until
    /// they're gone, or two copies would run.
    pub stuck: Option<(Option<PathBuf>, Option<i32>)>,
    /// Out-of-memory kills counted in the cgroup when it started.
    pub oom_kills: u64,
    /// Open `listen` sockets (and the socket file to remove when closing).
    /// Kept across restarts, so connections wait instead of failing.
    pub listeners: Vec<(OwnedFd, Option<PathBuf>)>,
    /// The listeners are in epoll, to start the program on a connection.
    pub listen_watched: bool,
}

impl Svc {
    /// Deleted and no longer running: as if it never existed.
    pub fn gone(&self) -> bool {
        self.removed && !self.state.active() && !self.has_processes()
    }

    pub fn new(name: String, file: Option<PathBuf>, def: Result<Service, String>) -> Svc {
        Svc {
            name,
            file,
            def,
            file_problem: None,
            removed: false,
            state: State::Stopped,
            target: Target::Down,
            restart_after_stop: false,
            pid: None,
            launcher_pid: None,
            stop_pid: None,
            since: Instant::now(),
            started_at: None,
            ready_at: None,
            first_started_at: None,
            first_ready_at: None,
            restart_times: VecDeque::new(),
            restarts: 0,
            restart_at: None,
            deadline: None,
            announce_at: None,
            poll_at: None,
            pgid: None,
            pgid_start: 0,
            reason: None,
            pending_failure: None,
            status_text: None,
            output: Output::default(),
            notify: None,
            ready_pipe: None,
            cgroup: None,
            crash_streak: 0,
            no_restart: false,
            watchdog_at: None,
            watchdog_kill: false,
            stuck: None,
            oom_kills: 0,
            listeners: Vec::new(),
            listen_watched: false,
        }
    }

    pub fn set_state(&mut self, state: State) {
        if self.state != state {
            self.state = state;
            self.since = Instant::now();
        }
    }

    /// The word shown to users.
    pub fn state_word(&self) -> &'static str {
        if self.state == State::Waiting && self.restart_at.is_some() {
            "restarting"
        } else {
            self.state.word()
        }
    }

    pub fn needs(&self) -> &[String] {
        self.def.as_ref().map(|d| d.needs.as_slice()).unwrap_or(&[])
    }

    pub fn wants(&self) -> &[String] {
        self.def.as_ref().map(|d| d.wants.as_slice()).unwrap_or(&[])
    }

    pub fn after(&self) -> &[String] {
        self.def.as_ref().map(|d| d.after.as_slice()).unwrap_or(&[])
    }

    /// Does this service list `other` in needs, wants or after?
    pub fn refers_to(&self, other: &str) -> bool {
        self.needs().iter().chain(self.wants()).chain(self.after()).any(|n| n == other)
    }

    /// Any process of ours still alive for this service?
    pub fn has_processes(&self) -> bool {
        self.pid.is_some() || self.launcher_pid.is_some() || self.stop_pid.is_some()
    }
}

/// Captured stdout/stderr of a service.
#[derive(Default)]
pub struct Output {
    /// Read end, watched by epoll. Lives as long as the service entry.
    pub read: Option<OwnedFd>,
    /// Write end, handed to each process the service starts.
    pub write: Option<OwnedFd>,
    partial: Vec<u8>,
    pub lines: VecDeque<LogLine>,
    pub file: Option<std::fs::File>,
}

impl Output {
    /// Read whatever is available and return complete new lines.
    pub fn read_lines(&mut self) -> Vec<String> {
        let Some(fd) = self.read.as_ref() else { return Vec::new() };
        let mut buf = [0u8; 8192];
        let mut new = Vec::new();
        loop {
            let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n <= 0 {
                break;
            }
            self.partial.extend_from_slice(&buf[..n as usize]);
            while let Some(pos) = self.partial.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.partial.drain(..=pos).collect();
                new.push(clean(&line[..line.len() - 1]));
            }
            if self.partial.len() > 4096 {
                let line = std::mem::take(&mut self.partial);
                new.push(clean(&line));
            }
        }
        new
    }

    pub fn push(&mut self, text: String) {
        if self.lines.len() >= KEEP_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(LogLine { time: common::sys::unix_now(), text });
    }

    pub fn last(&self, n: usize) -> Vec<LogLine> {
        let skip = self.lines.len().saturating_sub(n);
        self.lines.iter().skip(skip).cloned().collect()
    }
}

fn clean(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    s.trim_end_matches('\r').to_string()
}
