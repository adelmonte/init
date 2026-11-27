// SPDX-License-Identifier: GPL-3.0-or-later
//! Linux cgroups (v2), used to track every process a service starts.
//!
//! Each service gets a folder under the base cgroup. Anything the service
//! spawns stays in that folder, even if it double-forks, so stopping a
//! service can kill all of it, and memory use can be read per service.
//! When cgroups aren't available (no delegation for a user, cgroup v1 only),
//! the supervisor falls back to process groups.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use common::paths::Mode;

const CGROUP_FS: &str = "/sys/fs/cgroup";

pub struct Cgroups {
    pub base: PathBuf,
}

impl Cgroups {
    /// Set up the base cgroup, or None if it can't be used.
    pub fn new(mode: Mode) -> Option<Cgroups> {
        if std::env::var_os("SUPERVISOR_NO_CGROUPS").is_some() {
            return None;
        }
        let root = Path::new(CGROUP_FS);
        if !root.join("cgroup.controllers").exists() {
            return None; // not cgroup v2
        }
        let base = match mode {
            Mode::System => {
                let base = root.join("services");
                fs::create_dir_all(&base).ok()?;
                // Turn on memory and process accounting for the services.
                // Errors are fine: we only lose the memory numbers.
                // Errors are fine here too: cpu can't be turned on while
                // real-time tasks sit in other cgroups, for one.
                for c in ["+memory", "+pids", "+cpu"] {
                    let _ = fs::write(root.join("cgroup.subtree_control"), c);
                    let _ = fs::write(base.join("cgroup.subtree_control"), c);
                }
                clean_leftovers(&base);
                base
            }
            Mode::User => {
                // Only usable if our own cgroup was delegated to us.
                let own = own_cgroup()?;
                let procs = own.join("cgroup.procs");
                if !writable(&procs) {
                    return None;
                }
                let base = own.join("services");
                fs::create_dir_all(&base).ok()?;
                for c in ["+memory", "+pids", "+cpu"] {
                    let _ = fs::write(base.join("cgroup.subtree_control"), c);
                }
                base
            }
        };
        Some(Cgroups { base })
    }

    /// The cgroup folder for a service, created if needed.
    pub fn create(&self, name: &str) -> Option<PathBuf> {
        let dir = self.base.join(name);
        fs::create_dir_all(&dir).ok()?;
        Some(dir)
    }
}

/// Apply a service's limits to its cgroup. Settings it doesn't use are
/// reset, since the folder can outlive a run. Returns what couldn't be set.
pub fn set_limits(dir: &Path, def: &common::config::Service) -> Vec<String> {
    let mut problems = Vec::new();
    let mut set = |file: &str, value: String, wanted: bool, what: &str| {
        if fs::write(dir.join(file), &value).is_err() && wanted {
            problems.push(format!("couldn't set {what} (is the cgroup controller turned on?)"));
        }
    };
    let opt = |v: Option<u64>| v.map_or("max".to_string(), |n| n.to_string());
    set("memory.max", opt(def.memory_max), def.memory_max.is_some(), "memory-max");
    set("pids.max", opt(def.max_processes), def.max_processes.is_some(), "max-processes");
    set("cpu.weight", def.cpu_weight.unwrap_or(100).to_string(), def.cpu_weight.is_some(), "cpu-weight");
    let group = def.out_of_memory == common::config::OutOfMemory::Stop;
    set("memory.oom.group", if group { "1" } else { "0" }.into(), false, "out-of-memory");
    problems
}

/// How many processes the kernel killed in this cgroup for lack of memory.
pub fn oom_kills(dir: &Path) -> u64 {
    fs::read_to_string(dir.join("memory.events"))
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("oom_kill "))
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0)
}

/// Open a cgroup's process list for a child to write "0" into (joining it).
pub fn open_procs(dir: &Path) -> Option<File> {
    OpenOptions::new().write(true).open(dir.join("cgroup.procs")).ok()
}

/// Kill every process in the cgroup.
pub fn kill_all(dir: &Path) {
    if fs::write(dir.join("cgroup.kill"), "1").is_ok() {
        return;
    }
    // Kernels before 5.14 have no cgroup.kill.
    for pid in pids(dir) {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

pub fn pids(dir: &Path) -> Vec<i32> {
    fs::read_to_string(dir.join("cgroup.procs"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

pub fn memory(dir: &Path) -> Option<u64> {
    fs::read_to_string(dir.join("memory.current")).ok()?.trim().parse().ok()
}

/// Remove the cgroup folder if it is empty. Harmless if it isn't.
pub fn remove(dir: &Path) {
    let _ = fs::remove_dir(dir);
}

/// If a previous supervisor crashed, its services are still running as
/// orphans that nobody tracks. Kill them so they can be started fresh
/// instead of running twice.
fn clean_leftovers(base: &Path) {
    let Ok(entries) = fs::read_dir(base) else { return };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() || pids(&dir).is_empty() {
            remove(&dir);
            continue;
        }
        eprintln!(
            "supervisor: killing leftover processes of {} from a previous run",
            entry.file_name().to_string_lossy()
        );
        kill_all(&dir);
        for _ in 0..50 {
            if pids(&dir).is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        remove(&dir);
    }
}

fn own_cgroup() -> Option<PathBuf> {
    let text = fs::read_to_string("/proc/self/cgroup").ok()?;
    let line = text.lines().find(|l| l.starts_with("0::"))?;
    Some(Path::new(CGROUP_FS).join(line[3..].trim_start_matches('/')))
}

fn writable(path: &Path) -> bool {
    OpenOptions::new().write(true).open(path).map(|mut f| f.flush().is_ok()).unwrap_or(false)
}
