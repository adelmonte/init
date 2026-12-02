// SPDX-License-Identifier: GPL-3.0-or-later
//! supervisor: starts services, keeps them running, stops them in order.
//!
//! One runs for the whole system (started by `init`) and, optionally, one
//! per logged-in user (`supervisor --user`, started from your login or your
//! desktop's autostart). Control them with `svctrl`.

mod cgroup;
mod console;
mod control;
mod engine;
mod ev;
mod leftovers;
mod record;
mod service;
mod spawn;
mod syslog;

use std::os::fd::AsRawFd;
use std::process::ExitCode;

use common::paths::{Mode, Paths};
use ev::{Epoll, SignalFd, Token};

const HELP: &str = "\
supervisor - starts services, keeps them running, stops them in order

Usage:
  supervisor            system mode if run as root, user mode otherwise
  supervisor --system   manage system services (normally started by init)
  supervisor --user     manage your own services; start it at login
  supervisor --user --exit-with-parent
                        also stop all your services when the program that
                        started it exits (your compositor or login shell)
  supervisor --user --exit-with-compositor
                        also stop all your services when the Wayland
                        compositor exits; for compositors that don't stay the
                        parent of what they start (niri)

You normally don't run this by hand. Use `svctrl` to control it.
";

/// Connect to the Wayland compositor and, in a thread, wait until it closes
/// the connection; then stop everything in order (SIGTERM, as at logout). A
/// client that sends no requests gets no events, so the only thing the read
/// ever returns is the end.
fn watch_compositor() -> Result<(), String> {
    use std::io::Read;
    let display = std::env::var("WAYLAND_DISPLAY").map_err(|_| "WAYLAND_DISPLAY isn't set".to_string())?;
    let path = if display.starts_with('/') {
        std::path::PathBuf::from(&display)
    } else {
        let dir = std::env::var("XDG_RUNTIME_DIR").map_err(|_| "XDG_RUNTIME_DIR isn't set".to_string())?;
        std::path::Path::new(&dir).join(&display)
    };
    let mut conn = std::os::unix::net::UnixStream::connect(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    // The thread must never take a signal meant for the supervisor's signalfd.
    let old = unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        let mut old: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut old);
        old
    };
    let spawned = std::thread::Builder::new().name("compositor".into()).spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match conn.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
    });
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &old, std::ptr::null_mut()) };
    spawned.map(|_| ()).map_err(|e| e.to_string())
}

fn main() -> ExitCode {
    let mut mode = None;
    let mut from_init = false;
    let mut with_parent = false;
    let mut with_compositor = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--system" => mode = Some(Mode::System),
            "--user" => mode = Some(Mode::User),
            "--from-init" => from_init = true,
            "--exit-with-parent" => with_parent = true,
            "--exit-with-compositor" => with_compositor = true,
            "-h" | "--help" => {
                print!("{HELP}");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("supervisor: unknown option {other}\n\n{HELP}");
                return ExitCode::from(2);
            }
        }
    }
    let mode = mode.unwrap_or_else(Mode::default_for_me);
    if mode == Mode::System && common::sys::euid() != 0 {
        eprintln!("supervisor: system mode needs root. For your own services use: supervisor --user");
        return ExitCode::FAILURE;
    }
    let under_init = from_init && unsafe { libc::getppid() } == 1;
    if with_parent {
        // Get SIGTERM (which stops everything in order) when the parent exits.
        let parent = unsafe { libc::getppid() };
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0) };
        if unsafe { libc::getppid() } != parent {
            eprintln!("supervisor: the parent already exited");
            return ExitCode::SUCCESS;
        }
    }

    if with_compositor {
        if let Err(e) = watch_compositor() {
            eprintln!("supervisor: --exit-with-compositor: {e}");
            return ExitCode::FAILURE;
        }
    }

    match run(mode, under_init) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("supervisor: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(mode: Mode, under_init: bool) -> Result<(), String> {
    // Orphaned processes of our services get re-parented to us, not to
    // PID 1, so we can reap them and track daemons that fork.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };

    let paths = Paths::new(mode);
    let epoll = Epoll::new().map_err(|e| format!("epoll: {e}"))?;
    let signals = SignalFd::new(&[libc::SIGCHLD, libc::SIGTERM, libc::SIGINT, libc::SIGHUP])
        .map_err(|e| format!("signalfd: {e}"))?;
    epoll.add(signals.fd.as_raw_fd(), Token::Signal, ev::READ).map_err(|e| e.to_string())?;

    // The control socket. Under init we keep going without it rather than
    // leave the machine with no services; it's retried every few seconds.
    let listener = match control::open_socket(&paths) {
        Ok(l) => Some(l),
        Err(e) if under_init => {
            eprintln!("supervisor: {e}; will keep trying");
            None
        }
        Err(e) => return Err(e),
    };
    if let Some(l) = &listener {
        epoll.add(l.as_raw_fd(), Token::Listener, ev::READ).map_err(|e| e.to_string())?;
    }
    let reserved = reserve_low_fds();
    let nofile = raise_open_file_limit();

    let console = mode == Mode::System || common::sys::is_tty(2);
    let mut sv = engine::Supervisor::new(mode, paths, epoll, under_init, console);
    sv.base_env = base_env(mode);
    sv.listener = listener;
    sv.child_nofile = nofile;
    if mode == Mode::System && under_init {
        sv.record = Some(record::Record::new(std::path::Path::new("/var/log")));
    }
    if mode == Mode::System {
        let (cfg, problem) = common::system_config::load();
        sv.messages = cfg.messages;
        if let Some(p) = problem {
            sv.out.line(&format!("supervisor: {p}; using the defaults"));
        }
    }
    if sv.cgroups.is_none() && sv.listener.is_some() {
        // No cgroups to find an earlier supervisor's leftovers by.
        let file = leftovers::file_for(&sv.paths.socket);
        let names = leftovers::clean(&file);
        if !names.is_empty() {
            sv.out.line(&format!("supervisor: stopped processes left by an earlier supervisor: {}", names.join(", ")));
        }
        sv.pids_file = Some(file);
    }

    let errors = sv.load_all();
    if sv.chatty() || (errors > 0 && sv.report_problems()) {
        let n = sv.services.len();
        let line = format!("supervisor: {} mode, {n} services found{}", mode.word(), if errors > 0 { format!(", {errors} with problems") } else { String::new() });
        sv.out.line(&line);
    }
    let enabled: Vec<String> = sv.enabled.iter().cloned().collect();
    for name in enabled {
        match sv.ensure(&name) {
            Some(i) => sv.request_start(i),
            None => sv.out.line(&format!("supervisor: {name} is enabled but has no service file")),
        }
    }
    sv.reconcile();

    loop {
        let timeout = sv.next_timeout();
        let events = sv.epoll.wait(timeout).map_err(|e| format!("epoll_wait: {e}"))?;
        for (token, flags) in events {
            match token {
                Token::Signal => {
                    for sig in signals.read() {
                        match sig {
                            libc::SIGCHLD => sv.reap(),
                            libc::SIGTERM | libc::SIGINT => sv.begin_shutdown(),
                            libc::SIGHUP => {
                                sv.load_all();
                            }
                            _ => {}
                        }
                    }
                }
                Token::Listener => sv.accept(),
                Token::Client(id) => sv.on_client(id, flags),
                Token::Output(i) => sv.on_output(i),
                Token::Notify(i) => sv.on_notify(i),
                Token::ReadyFd(i) => sv.on_ready_fd(i),
                Token::Listen(i) => sv.on_connection(i),
            }
        }
        sv.on_timers();
        sv.drop_idle_clients();
        sv.ensure_socket();
        sv.reconcile();
        sv.check_pending();
        sv.boot_progress();
        sv.out.held = sv.console_in_use(None);
        sv.out.flush();
        if sv.finished() {
            break;
        }
    }

    // Final output still in pipes.
    for i in 0..sv.services.len() {
        sv.on_output(i);
    }
    if sv.listener.take().is_some() {
        let _ = std::fs::remove_file(&sv.paths.socket);
    }
    drop(reserved);
    if let Some(cg) = &sv.cgroups {
        cgroup::remove(&cg.base);
    }
    if let Some(f) = &sv.pids_file {
        let _ = std::fs::remove_file(f);
    }
    if let Some(record) = &mut sv.record {
        record.shutdown_over();
    }
    if console {
        sv.out.held = false;
        if sv.chatty() {
            sv.out.line("supervisor: all services stopped");
        }
        // Give a slow console a moment, but never hang on it.
        for _ in 0..20 {
            if !sv.out.pending() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            sv.out.flush();
        }
    }
    Ok(())
}

/// The environment services start with.
fn base_env(mode: Mode) -> std::collections::BTreeMap<String, String> {
    let mut env = std::collections::BTreeMap::new();
    match mode {
        Mode::System => {
            env.insert("PATH".into(), "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into());
            if let Ok(text) = std::fs::read_to_string("/etc/locale.conf") {
                for (k, v) in parse_assignments(&text) {
                    if k == "LANG" || k.starts_with("LC_") {
                        env.insert(k, v);
                    }
                }
            }
        }
        Mode::User => {
            // A user supervisor started from the desktop inherits DISPLAY,
            // WAYLAND_DISPLAY, DBUS_SESSION_BUS_ADDRESS and the rest.
            for (k, v) in std::env::vars() {
                if k == "NOTIFY_SOCKET" || k.starts_with("LISTEN_") {
                    continue;
                }
                env.insert(k, v);
            }
            env.entry("PATH".into())
                .or_insert_with(|| "/usr/local/bin:/usr/bin:/bin".into());
        }
    }
    env
}

/// Keep file descriptors 0-15 occupied so a service's `ready = "fd:N"`
/// (3 to 15) can never land on a descriptor the process spawner uses.
fn reserve_low_fds() -> Vec<std::fs::File> {
    let mut held = Vec::new();
    while let Ok(f) = std::fs::File::open("/dev/null") {
        if f.as_raw_fd() > 15 {
            break;
        }
        held.push(f);
    }
    held
}

/// Allow the supervisor many open files (each service and client uses a
/// few). Services still get the usual limit. Returns that usual limit.
fn raise_open_file_limit() -> Option<(u64, u64)> {
    let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) } != 0 {
        return None;
    }
    let original = (l.rlim_cur, l.rlim_max);
    let raised = libc::rlimit { rlim_cur: l.rlim_max.min(65536), rlim_max: l.rlim_max };
    unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raised) };
    Some(original)
}

fn parse_assignments(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            if l.starts_with('#') {
                return None;
            }
            let (k, v) = l.split_once('=')?;
            Some((k.trim().to_string(), v.trim().trim_matches('"').to_string()))
        })
        .collect()
}
