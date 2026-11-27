// SPDX-License-Identifier: GPL-3.0-or-later
//! Remembering process groups when there are no cgroups.
//!
//! Without cgroups, a supervisor that crashed leaves its services running
//! with nobody watching them, and a new supervisor would start a second copy
//! of each. So the process group of every running service is written to a
//! small file (next to the control socket), and a new supervisor stops the
//! groups listed there before starting anything.
//!
//! Each entry records when the group's first process started, so a process
//! group number reused by something unrelated is never touched.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub fn file_for(socket: &Path) -> PathBuf {
    socket.with_extension("pids")
}

/// When a process started, in clock ticks since boot (field 22 of
/// /proc/<pid>/stat), plus its process group.
fn stat(pid: i32) -> Option<(u64, i32)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name (field 2) can contain spaces; skip past its ")".
    let rest = &text[text.rfind(')')? + 2..];
    let fields: Vec<&str> = rest.split(' ').collect();
    // `rest` starts at field 3, so field N is fields[N - 3].
    Some((fields.get(19)?.parse().ok()?, fields.get(2)?.parse().ok()?))
}

pub fn start_time(pid: i32) -> Option<u64> {
    stat(pid).map(|(t, _)| t)
}

/// Write the list: (process group, start time, service name).
pub fn save(file: &Path, groups: &[(i32, u64, String)]) {
    let text: String = groups.iter().map(|(g, t, n)| format!("{g} {t} {n}\n")).collect();
    let tmp = file.with_extension("pids.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, file);
    }
}

/// Stop what an earlier supervisor left behind. Returns the names of the
/// services that had processes left.
pub fn clean(file: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(file) else { return Vec::new() };
    let _ = std::fs::remove_file(file);
    let mut targets: Vec<(i32, i32)> = Vec::new();
    let mut names = Vec::new();
    let all: Vec<i32> = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect();
    for line in text.lines() {
        let mut w = line.splitn(3, ' ');
        let (Some(Ok(group)), Some(Ok(started)), Some(name)) =
            (w.next().map(str::parse::<i32>), w.next().map(str::parse::<u64>), w.next())
        else {
            continue;
        };
        // Members of that group that started no earlier than the group did.
        // Anything older can't belong to it.
        let members: Vec<i32> =
            all.iter().copied().filter(|&p| stat(p).is_some_and(|(t, g)| g == group && t >= started)).collect();
        if !members.is_empty() {
            names.push(name.to_string());
            targets.extend(members.into_iter().map(|p| (p, group)));
        }
    }
    if targets.is_empty() {
        return names;
    }
    for &(p, _) in &targets {
        unsafe { libc::kill(p, libc::SIGTERM) };
    }
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end && targets.iter().any(|&(p, _)| unsafe { libc::kill(p, 0) } == 0) {
        // Ours if they were re-parented to us; reap so they don't linger.
        while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
        std::thread::sleep(Duration::from_millis(50));
    }
    for &(p, g) in &targets {
        if stat(p).is_some_and(|(_, now)| now == g) {
            unsafe { libc::kill(p, libc::SIGKILL) };
        }
    }
    names
}
