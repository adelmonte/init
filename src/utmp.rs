// SPDX-License-Identifier: GPL-3.0-or-later
//! Login records: /run/utmp (who is logged in now, when the system booted)
//! and /var/log/wtmp (history, read by `last`).
//!
//! - boot: a "reboot" entry, so `who -b` and `last reboot` work
//! - shutdown: a "shutdown" entry in the history
//! - a getty's line ends: its entry is marked dead, so `who` doesn't
//!   keep showing a user who logged out
//!
//! Only glibc implements these files; with other C libraries these do nothing.

#[cfg(target_env = "gnu")]
const UTMP: &str = "/run/utmp";
#[cfg(target_env = "gnu")]
const WTMP: &str = "/var/log/wtmp";

/// The file path, moved under $SUPERVISOR_ROOT when that is set (tests only).
#[cfg(target_env = "gnu")]
fn path(p: &str) -> String {
    match std::env::var("SUPERVISOR_ROOT") {
        Ok(root) if !root.is_empty() => format!("{}{p}", root.trim_end_matches('/')),
        _ => p.to_string(),
    }
}

#[cfg(target_env = "gnu")]
mod imp {
    use std::ffi::CString;

    extern "C" {
        fn updwtmpx(file: *const libc::c_char, ut: *const libc::utmpx);
    }

    fn fill(dst: &mut [libc::c_char], s: &str) {
        for (d, b) in dst.iter_mut().zip(s.bytes()) {
            *d = b as libc::c_char;
        }
    }

    fn entry(kind: libc::c_short, user: &str, line: &str, id: &str) -> libc::utmpx {
        let mut ut: libc::utmpx = unsafe { std::mem::zeroed() };
        ut.ut_type = kind;
        fill(&mut ut.ut_user, user);
        fill(&mut ut.ut_line, line);
        fill(&mut ut.ut_id, id);
        let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
        if unsafe { libc::uname(&mut uts) } == 0 {
            let rel = unsafe { std::ffi::CStr::from_ptr(uts.release.as_ptr()) }.to_string_lossy().into_owned();
            fill(&mut ut.ut_host, &rel);
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        ut.ut_tv.tv_sec = now.as_secs() as _;
        ut.ut_tv.tv_usec = now.subsec_micros() as _;
        ut
    }

    fn write_utmp(ut: &libc::utmpx) {
        let f = CString::new(super::path(super::UTMP)).unwrap();
        unsafe {
            libc::utmpxname(f.as_ptr());
            libc::setutxent();
            libc::pututxline(ut);
            libc::endutxent();
        }
    }

    fn write_wtmp(ut: &libc::utmpx) {
        let f = CString::new(super::path(super::WTMP)).unwrap();
        unsafe { updwtmpx(f.as_ptr(), ut) };
    }

    pub fn boot() {
        // A fresh /run/utmp each boot, owned by group utmp so login tools can write it.
        let (utmp, wtmp) = (super::path(super::UTMP), super::path(super::WTMP));
        let _ = std::fs::write(&utmp, b"");
        set_group_utmp(&utmp);
        if !std::path::Path::new(&wtmp).exists() {
            let _ = std::fs::write(&wtmp, b"");
            set_group_utmp(&wtmp);
        }
        let ut = entry(libc::BOOT_TIME, "reboot", "~", "~~");
        write_utmp(&ut);
        write_wtmp(&ut);
    }

    pub fn shutdown() {
        let ut = entry(libc::RUN_LVL, "shutdown", "~~", "~~");
        write_wtmp(&ut);
    }

    pub fn line_ended(line: &str, pid: i32) {
        let f = CString::new(super::path(super::UTMP)).unwrap();
        let mut key = entry(libc::LOGIN_PROCESS, "", line, "");
        key.ut_pid = pid;
        unsafe {
            libc::utmpxname(f.as_ptr());
            libc::setutxent();
            let found = libc::getutxline(&key);
            if found.is_null() {
                libc::endutxent();
                return;
            }
            let mut ut = *found;
            ut.ut_type = libc::DEAD_PROCESS;
            ut.ut_user.iter_mut().for_each(|c| *c = 0);
            ut.ut_host.iter_mut().for_each(|c| *c = 0);
            let fresh = entry(libc::DEAD_PROCESS, "", line, "");
            ut.ut_tv = fresh.ut_tv;
            libc::setutxent();
            libc::pututxline(&ut);
            libc::endutxent();
            write_wtmp(&ut);
        }
    }

    fn set_group_utmp(path: &str) {
        if let Some(gid) = crate::sys::lookup_group("utmp") {
            if let Ok(p) = CString::new(path) {
                unsafe {
                    libc::chown(p.as_ptr(), 0, gid);
                    libc::chmod(p.as_ptr(), 0o664);
                }
            }
        }
    }
}

#[cfg(not(target_env = "gnu"))]
mod imp {
    pub fn boot() {}
    pub fn shutdown() {}
    pub fn line_ended(_line: &str, _pid: i32) {}
}

/// Write the boot record. Call once /run and /var/log are writable.
pub fn boot() {
    imp::boot()
}

/// Write the shutdown record.
pub fn shutdown() {
    imp::shutdown()
}

/// A login terminal's process ended: mark its record dead.
pub fn line_ended(line: &str, pid: i32) {
    imp::line_ended(line, pid)
}
