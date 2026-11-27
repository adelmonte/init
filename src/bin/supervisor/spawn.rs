// SPDX-License-Identifier: GPL-3.0-or-later
//! Starting a service's process with everything set up for it.
//!
//! A new process is made in two steps: fork (copy the supervisor) and exec
//! (replace the copy with the service's program). Things like the user, the
//! cgroup and the session are set in between, in `pre_exec`, which runs in the
//! child. Only async-signal-safe calls are allowed there, so everything that
//! needs memory allocation or file lookups is prepared beforehand.

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

pub struct Creds {
    pub uid: u32,
    pub gid: u32,
    pub groups: Vec<u32>,
}

pub struct Spec<'a> {
    pub argv: &'a [String],
    pub env: Vec<(String, String)>,
    pub cwd: String,
    pub creds: Option<Creds>,
    /// Where stdout and stderr go.
    pub output: RawFd,
    /// The service's cgroup.procs file, or None to use a process group only.
    pub cgroup_procs: Option<File>,
    /// (source fd, fd number the program expects) for `ready = "fd:N"`.
    pub ready_fd: Option<(RawFd, i32)>,
    /// (soft, hard) open-file limit.
    pub max_open_files: Option<(u64, u64)>,
    pub max_processes: Option<u64>,
    pub nice: Option<i32>,
    /// Use the console for input and output, as the controlling terminal.
    pub console: Option<File>,
    /// Sockets to pass as fds 3, 4, ... with LISTEN_FDS (`listen`).
    pub listen_fds: Vec<RawFd>,
    pub listen_name: String,
}

/// Everything needed to exec the program ourselves, prepared before the
/// fork. Used for `listen`: LISTEN_PID must be the new process's pid, which
/// is only known after the fork, so it is written into the environment in
/// the child.
struct Exec {
    path: CString,
    _argv: Vec<CString>,
    argv_ptrs: Vec<*const libc::c_char>,
    _env: Vec<CString>,
    pid_entry: Vec<u8>,
    env_ptrs: Vec<*const libc::c_char>,
    fds: Vec<RawFd>,
    moved: Vec<RawFd>,
}

// The pointers only point into the struct's own buffers.
unsafe impl Send for Exec {}
unsafe impl Sync for Exec {}

const PID_PREFIX: &[u8] = b"LISTEN_PID=";

impl Exec {
    fn new(spec: &Spec) -> io::Result<Exec> {
        let cstr = |s: &str| CString::new(s).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "contains a NUL byte"));
        let path_var = spec.env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.as_str());
        let path = cstr(&find_program(&spec.argv[0], path_var).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?)?;
        let argv: Vec<CString> = spec.argv.iter().map(|a| cstr(a)).collect::<io::Result<_>>()?;
        let n = spec.listen_fds.len();
        let names = vec![spec.listen_name.as_str(); n].join(":");
        let mut env: Vec<CString> = spec
            .env
            .iter()
            .filter(|(k, _)| !k.starts_with("LISTEN_"))
            .map(|(k, v)| cstr(&format!("{k}={v}")))
            .collect::<io::Result<_>>()?;
        env.push(cstr(&format!("LISTEN_FDS={n}"))?);
        env.push(cstr(&format!("LISTEN_FDNAMES={names}"))?);
        let mut pid_entry = PID_PREFIX.to_vec();
        pid_entry.resize(PID_PREFIX.len() + 12, 0);
        let mut argv_ptrs: Vec<_> = argv.iter().map(|a| a.as_ptr()).collect();
        argv_ptrs.push(std::ptr::null());
        let mut env_ptrs: Vec<_> = env.iter().map(|e| e.as_ptr()).collect();
        env_ptrs.push(pid_entry.as_ptr() as *const libc::c_char);
        env_ptrs.push(std::ptr::null());
        Ok(Exec { path, _argv: argv, argv_ptrs, _env: env, pid_entry, env_ptrs, fds: spec.listen_fds.clone(), moved: vec![0; n] })
    }

    /// In the child: put the sockets at 3, 4, ..., fill in LISTEN_PID and
    /// exec. Returns only on failure.
    unsafe fn exec(&mut self) -> io::Error {
        // Move them out of the way first, so none is overwritten.
        for (k, &fd) in self.fds.iter().enumerate() {
            self.moved[k] = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 64);
            if self.moved[k] == -1 {
                return io::Error::last_os_error();
            }
        }
        for (k, &fd) in self.moved.iter().enumerate() {
            if libc::dup2(fd, 3 + k as i32) == -1 {
                return io::Error::last_os_error();
            }
            libc::close(fd);
        }
        let mut pid = libc::getpid() as u32;
        let mut digits = [0u8; 10];
        let mut len = 0;
        loop {
            digits[len] = b'0' + (pid % 10) as u8;
            len += 1;
            pid /= 10;
            if pid == 0 {
                break;
            }
        }
        let start = PID_PREFIX.len();
        for k in 0..len {
            self.pid_entry[start + k] = digits[len - 1 - k];
        }
        self.pid_entry[start + len] = 0;
        libc::execve(self.path.as_ptr(), self.argv_ptrs.as_ptr(), self.env_ptrs.as_ptr());
        io::Error::last_os_error()
    }
}

/// The program's full path, searched in PATH like the shell does.
fn find_program(name: &str, path: Option<&str>) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    if name.contains('/') {
        return Some(name.to_string());
    }
    path.unwrap_or("/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| format!("{d}/{name}"))
        .find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// Start the process and return its pid.
pub fn spawn(spec: Spec) -> io::Result<i32> {
    let mut cmd = Command::new(&spec.argv[0]);
    cmd.args(&spec.argv[1..]);
    cmd.env_clear();
    cmd.envs(spec.env.iter().map(|(k, v)| (k, v)));
    cmd.current_dir(&spec.cwd);
    let on_console = spec.console.is_some();
    match &spec.console {
        Some(con) => {
            cmd.stdin(Stdio::from(con.try_clone()?));
            cmd.stdout(Stdio::from(con.try_clone()?));
            cmd.stderr(Stdio::from(con.try_clone()?));
        }
        None => {
            cmd.stdin(Stdio::null());
            cmd.stdout(Stdio::from(dup(spec.output)?));
            cmd.stderr(Stdio::from(dup(spec.output)?));
        }
    }

    let mut exec = if spec.listen_fds.is_empty() { None } else { Some(Exec::new(&spec)?) };
    let cgroup_fd = spec.cgroup_procs.as_ref().map(|f| f.as_raw_fd());
    let ready_fd = spec.ready_fd;
    let creds = spec.creds;
    let (nofile, nproc, nice) = (spec.max_open_files, spec.max_processes, spec.nice);

    unsafe {
        cmd.pre_exec(move || {
            // Start with no blocked signals (the supervisor blocks some).
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigprocmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());

            // Own session and process group, detached from any terminal.
            libc::setsid();
            if on_console {
                // Take the console as controlling terminal so Ctrl-C works
                // and password prompts can read the keyboard.
                libc::ioctl(0, libc::TIOCSCTTY, 1);
            }

            // Join the service's cgroup. Writing "0" means "this process".
            if let Some(fd) = cgroup_fd {
                if libc::write(fd, b"0".as_ptr() as *const libc::c_void, 1) != 1 {
                    return Err(io::Error::last_os_error());
                }
            }

            if let Some((src, target)) = ready_fd {
                if src == target {
                    let flags = libc::fcntl(src, libc::F_GETFD);
                    libc::fcntl(src, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
                } else if libc::dup2(src, target) == -1 {
                    return Err(io::Error::last_os_error());
                }
            }

            let limit = |res, (cur, max): (u64, u64)| {
                let l = libc::rlimit { rlim_cur: cur as libc::rlim_t, rlim_max: max as libc::rlim_t };
                if libc::setrlimit(res, &l) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            };
            if let Some(v) = nofile {
                limit(libc::RLIMIT_NOFILE, v)?;
            }
            if let Some(v) = nproc {
                limit(libc::RLIMIT_NPROC, (v, v))?;
            }
            if let Some(n) = nice {
                libc::setpriority(libc::PRIO_PROCESS, 0, n);
            }
            // The supervisor is shielded from the out-of-memory killer;
            // services shouldn't inherit that.
            common::sys::reset_oom_score();

            if let Some(c) = &creds {
                if libc::setgroups(c.groups.len(), c.groups.as_ptr()) == -1
                    || libc::setgid(c.gid) == -1
                    || libc::setuid(c.uid) == -1
                {
                    return Err(io::Error::last_os_error());
                }
            }
            if let Some(e) = exec.as_mut() {
                return Err(e.exec());
            }
            Ok(())
        });
    }

    let child = cmd.spawn()?;
    Ok(child.id() as i32)
    // `child` is dropped without waiting; the supervisor reaps it itself.
}

fn dup(fd: RawFd) -> io::Result<OwnedFd> {
    use std::os::fd::BorrowedFd;
    unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()
}
