// SPDX-License-Identifier: GPL-3.0-or-later
//! What happened while the machine came up and while it went down, kept
//! as two files: boot.log for this boot (the one before stays as
//! boot.previous.log) and shutdown.log for the last shutdown or restart.
//!
//! The lines are held in memory and written in one go, boot.log once the
//! services have settled: early on there may be nowhere to write yet.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_LINES: usize = 5000;
/// A service that never settles shouldn't keep boot.log from being written.
const BOOT_LIMIT: Duration = Duration::from_secs(180);

#[derive(PartialEq)]
enum Phase {
    Boot,
    Up,
    Shutdown,
}

pub struct Record {
    dir: PathBuf,
    phase: Phase,
    lines: Vec<String>,
    started: Instant,
}

impl Record {
    pub fn new(dir: &Path) -> Record {
        Record { dir: dir.to_path_buf(), phase: Phase::Boot, lines: Vec::new(), started: Instant::now() }
    }

    pub fn line(&mut self, text: &str) {
        if self.phase != Phase::Up && self.lines.len() < MAX_LINES {
            self.lines.push(format!("{} {text}", common::sys::date_time(common::sys::unix_now())));
        }
    }

    /// Call as things change; writes boot.log once `settled` (or after a
    /// while regardless).
    pub fn boot_progress(&mut self, settled: bool) {
        if self.phase != Phase::Boot || !(settled || self.started.elapsed() >= BOOT_LIMIT) {
            return;
        }
        let took = common::format::duration(self.started.elapsed().as_secs_f64());
        self.line(&if settled { format!("supervisor: boot finished after {took}") } else { format!("supervisor: still starting services after {took}") });
        self.write_boot();
    }

    fn write_boot(&mut self) {
        let file = self.dir.join("boot.log");
        let _ = std::fs::rename(&file, self.dir.join("boot.previous.log"));
        self.write(&file);
        self.phase = Phase::Up;
    }

    pub fn shutdown_begins(&mut self) {
        if self.phase == Phase::Boot {
            self.write_boot();
        }
        self.phase = Phase::Shutdown;
        self.started = Instant::now();
    }

    pub fn shutdown_over(&mut self) {
        if self.phase == Phase::Shutdown {
            let took = common::format::duration(self.started.elapsed().as_secs_f64());
            self.line(&format!("supervisor: all services stopped after {took}"));
            self.write(&self.dir.join("shutdown.log"));
            self.phase = Phase::Up;
        }
    }

    fn write(&mut self, file: &Path) {
        let mut text = self.lines.join("\n");
        text.push('\n');
        self.lines.clear();
        // Nowhere to write (a read-only disk) just means no record.
        let _ = std::fs::write(file, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_then_shutdown() {
        let dir = std::env::temp_dir().join(format!("supervisor-record-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("boot.log"), "the boot before\n").unwrap();
        std::fs::write(dir.join("shutdown.log"), "the shutdown before\n").unwrap();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();

        let mut r = Record::new(&dir);
        r.line("[  ok  ] early");
        r.boot_progress(false);
        assert_eq!(read("boot.log"), "the boot before\n");
        r.line("[ fail ] broken: exit status 1");
        r.boot_progress(true);
        r.boot_progress(true);
        let boot = read("boot.log");
        assert_eq!(boot.lines().count(), 3);
        assert!(boot.lines().next().unwrap().ends_with(" [  ok  ] early"));
        assert!(boot.contains("boot finished after"));
        assert_eq!(read("boot.previous.log"), "the boot before\n");

        r.line("not part of boot or shutdown");
        assert_eq!(read("shutdown.log"), "the shutdown before\n");
        r.shutdown_begins();
        r.line("[ stop ] early");
        r.shutdown_over();
        let shutdown = read("shutdown.log");
        assert_eq!(shutdown.lines().count(), 2);
        assert!(shutdown.contains("[ stop ] early") && shutdown.contains("all services stopped after"));
        assert_eq!(read("boot.log"), boot);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
