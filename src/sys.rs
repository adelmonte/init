// SPDX-License-Identifier: GPL-3.0-or-later
//! Thin, safe wrappers over the few libc calls the programs share.

use std::ffi::{CStr, CString};
use std::io;

/// Turn a libc "-1 means error" return value into an io::Result.
pub fn check(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

pub fn euid() -> u32 {
    unsafe { libc::geteuid() }
}

pub fn is_tty(fd: i32) -> bool {
    unsafe { libc::isatty(fd) == 1 }
}

const SIGNALS: &[(&str, i32)] = &[
    ("HUP", libc::SIGHUP),
    ("INT", libc::SIGINT),
    ("QUIT", libc::SIGQUIT),
    ("ILL", libc::SIGILL),
    ("TRAP", libc::SIGTRAP),
    ("ABRT", libc::SIGABRT),
    ("BUS", libc::SIGBUS),
    ("FPE", libc::SIGFPE),
    ("KILL", libc::SIGKILL),
    ("USR1", libc::SIGUSR1),
    ("SEGV", libc::SIGSEGV),
    ("USR2", libc::SIGUSR2),
    ("PIPE", libc::SIGPIPE),
    ("ALRM", libc::SIGALRM),
    ("TERM", libc::SIGTERM),
    ("CHLD", libc::SIGCHLD),
    ("CONT", libc::SIGCONT),
    ("STOP", libc::SIGSTOP),
    ("TSTP", libc::SIGTSTP),
    ("WINCH", libc::SIGWINCH),
    ("PWR", libc::SIGPWR),
    ("SYS", libc::SIGSYS),
];

/// Parse "TERM", "SIGTERM" or "15".
pub fn parse_signal(s: &str) -> Option<i32> {
    if let Ok(n) = s.parse::<i32>() {
        return (1..=64).contains(&n).then_some(n);
    }
    let upper = s.to_ascii_uppercase();
    let bare = upper.strip_prefix("SIG").unwrap_or(&upper);
    SIGNALS.iter().find(|(n, _)| *n == bare).map(|(_, v)| *v)
}

/// "SIGTERM" for 15, "signal 40" for unnamed ones.
pub fn signal_name(sig: i32) -> String {
    match SIGNALS.iter().find(|(_, v)| *v == sig) {
        Some((n, _)) => format!("SIG{n}"),
        None => format!("signal {sig}"),
    }
}

/// Describe a wait() status in plain words.
pub fn describe_exit(status: i32) -> (bool, String) {
    if libc::WIFEXITED(status) {
        let code = libc::WEXITSTATUS(status);
        (code == 0, format!("exited with code {code}"))
    } else if libc::WIFSIGNALED(status) {
        let sig = libc::WTERMSIG(status);
        let core = if libc::WCOREDUMP(status) { " (core dumped)" } else { "" };
        (false, format!("killed by {}{core}", signal_name(sig)))
    } else {
        (false, format!("ended with status {status}"))
    }
}

/// Local wall-clock time of a unix timestamp as "HH:MM:SS".
pub fn clock_time(unix_secs: i64) -> String {
    let tm = local_tm(unix_secs);
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Local date and time of a unix timestamp as "YYYY-MM-DD HH:MM:SS".
pub fn date_time(unix_secs: i64) -> String {
    let tm = local_tm(unix_secs);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

fn local_tm(unix_secs: i64) -> libc::tm {
    #[allow(deprecated)]
    let t = unix_secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    tm
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// A user account, as found in /etc/passwd (or another NSS source).
#[derive(Debug, Clone)]
pub struct User {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
    pub shell: String,
}

// Lookups read /etc/passwd and /etc/group first, and only ask the C
// library (NSS: LDAP, sssd...) for names not found there. The supervisor is
// single-threaded, so an NSS lookup stuck on an unreachable network server
// would freeze every service; this way only network accounts can.

fn file_entries(path: &str) -> Vec<Vec<String>> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.starts_with('#') && !l.starts_with('+') && !l.starts_with('-'))
        .map(|l| l.split(':').map(String::from).collect::<Vec<_>>())
        .collect()
}

fn passwd_file_user(name: &str) -> Option<User> {
    let by_uid = name.parse::<u32>().ok();
    file_entries("/etc/passwd").into_iter().filter(|f| f.len() >= 7).find_map(|f| {
        let uid = f[2].parse::<u32>().ok()?;
        if f[0] != name && by_uid != Some(uid) {
            return None;
        }
        Some(User { name: f[0].clone(), uid, gid: f[3].parse().ok()?, home: f[5].clone(), shell: f[6].clone() })
    })
}

/// Look up a user by name, or by number if `name` is all digits.
pub fn lookup_user(name: &str) -> Option<User> {
    if let Some(u) = passwd_file_user(name) {
        return Some(u);
    }
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = if let Ok(uid) = name.parse::<u32>() {
        unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut result) }
    } else {
        let cname = CString::new(name).ok()?;
        unsafe { libc::getpwnam_r(cname.as_ptr(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut result) }
    };
    if rc != 0 || result.is_null() {
        return None;
    }
    let s = |p: *const libc::c_char| -> String {
        if p.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    };
    Some(User {
        name: s(pw.pw_name),
        uid: pw.pw_uid,
        gid: pw.pw_gid,
        home: s(pw.pw_dir),
        shell: s(pw.pw_shell),
    })
}

/// Look up a group id by name, or by number if `name` is all digits.
pub fn lookup_group(name: &str) -> Option<u32> {
    if let Ok(gid) = name.parse::<u32>() {
        return Some(gid);
    }
    if let Some(gid) = file_entries("/etc/group").into_iter().find(|f| f.len() >= 3 && f[0] == name).and_then(|f| f[2].parse().ok()) {
        return Some(gid);
    }
    let cname = CString::new(name).ok()?;
    let mut gr: libc::group = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut result: *mut libc::group = std::ptr::null_mut();
    let rc = unsafe { libc::getgrnam_r(cname.as_ptr(), &mut gr, buf.as_mut_ptr(), buf.len(), &mut result) };
    if rc != 0 || result.is_null() {
        return None;
    }
    Some(gr.gr_gid)
}

/// All groups a user belongs to (their primary group plus supplementary ones).
pub fn user_groups(user: &str, primary: u32) -> Vec<u32> {
    if passwd_file_user(user).is_some() {
        // A local user: their groups are in /etc/group.
        let mut groups = vec![primary];
        for f in file_entries("/etc/group").into_iter().filter(|f| f.len() >= 4) {
            if f[3].split(',').any(|m| m == user) {
                if let Ok(gid) = f[2].parse::<u32>() {
                    if !groups.contains(&gid) {
                        groups.push(gid);
                    }
                }
            }
        }
        return groups;
    }
    let Ok(cname) = CString::new(user) else { return vec![primary] };
    let mut n: libc::c_int = 64;
    loop {
        let mut groups = vec![0 as libc::gid_t; n as usize];
        let before = n;
        let rc = unsafe { libc::getgrouplist(cname.as_ptr(), primary, groups.as_mut_ptr(), &mut n) };
        if rc >= 0 {
            groups.truncate(n as usize);
            return groups;
        }
        if n <= before {
            n = before * 2;
        }
        if n > 65536 {
            return vec![primary];
        }
    }
}

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// Write the whole buffer to a raw fd, ignoring errors. Used for console output
/// from PID 1 and from forked children where std's machinery is unavailable.
pub fn write_fd(fd: i32, mut data: &[u8]) {
    while !data.is_empty() {
        let n = unsafe { libc::write(fd, data.as_ptr() as *const libc::c_void, data.len()) };
        if n <= 0 {
            if n == -1 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        data = &data[n as usize..];
    }
}

/// Shield this process from the kernel's out-of-memory killer. For init and
/// the system supervisor: if they get killed, nothing restarts services.
pub fn protect_from_oom_killer() {
    std::fs::write("/proc/self/oom_score_adj", "-1000").ok();
}

/// Undo `protect_from_oom_killer` in a child, before it runs a program.
/// Only uses raw system calls, so it's safe between fork and exec.
pub fn reset_oom_score() {
    unsafe {
        let fd = libc::open(c"/proc/self/oom_score_adj".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if fd >= 0 {
            libc::write(fd, b"0".as_ptr() as *const libc::c_void, 1);
            libc::close(fd);
        }
    }
}
