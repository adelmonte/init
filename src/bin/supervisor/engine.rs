// SPDX-License-Identifier: GPL-3.0-or-later
//! The supervisor's brain: deciding what to start, stop and restart.
//!
//! Every service has a *target* (Up or Down) and a *state*. Requests only
//! change targets. `reconcile` then moves each service's state toward its
//! target, respecting dependencies:
//!
//! - `needs`: start it first and wait until it's ready; if it fails or is
//!   stopped, this service fails or stops too.
//! - `wants`: start it first and wait for it, but carry on if it fails.
//! - `after`: only ordering; if it's starting anyway, wait for it.
//!
//! Stopping runs in reverse: a service stops only after everything that is
//! also stopping and depends on it has stopped.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::fd::AsRawFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::time::{Duration, Instant};

use common::config::{self, Kind, Log, Ready, Restart, Service};
use common::format::{Color, Paint};
use common::paths::{Mode, Paths};
use common::protocol::{Power, ServiceInfo, TimelineEntry};
use common::system_config::Messages;

use crate::cgroup::{self, Cgroups};
use crate::control::{Client, Pending};
use crate::ev::{self, Epoll, Token};
use crate::service::{Deadline, State, Svc, Target};
use crate::spawn;
use crate::syslog::Syslog;

pub struct Supervisor {
    pub mode: Mode,
    pub paths: Paths,
    pub epoll: Epoll,
    pub services: Vec<Svc>,
    pub by_name: HashMap<String, usize>,
    pub enabled: HashSet<String>,
    pub clients: HashMap<u64, Client>,
    pub next_client: u64,
    pub pending: Vec<Pending>,
    /// Environment every service starts with (plus `svctrl set-env`).
    pub base_env: BTreeMap<String, String>,
    pub cgroups: Option<Cgroups>,
    /// Set once we're shutting down.
    pub shutting_down: bool,
    pub boot: Instant,
    pub boot_unix: i64,
    /// Started by our own init as PID 1's child, so power actions work.
    pub under_init: bool,
    /// Print start/stop/fail lines on stderr.
    pub console: bool,
    pub paint: Paint,
    pub syslog: Syslog,
    pub own_uid: u32,
    /// Console status lines, written without blocking.
    pub out: crate::console::Console,
    /// Boot and shutdown, kept as files (the system supervisor only).
    pub record: Option<crate::record::Record>,
    pub listener: Option<std::os::unix::net::UnixListener>,
    pub socket_retry_at: Option<Instant>,
    /// Kept open to free up when out of file descriptors (see accept).
    pub spare_fd: Option<std::fs::File>,
    /// The open-file limit services get unless they set max-open-files.
    pub child_nofile: Option<(u64, u64)>,
    notify_counter: u64,
    /// Where process groups are recorded when there are no cgroups.
    pub pids_file: Option<std::path::PathBuf>,
    /// How much to print on the console (system.toml `messages`).
    pub messages: Messages,
    /// Provided name -> the services that provide it.
    pub providers: HashMap<String, Vec<String>>,
    /// When to next print which services shutdown is waiting for.
    shutdown_note_at: Option<Instant>,
}

impl Supervisor {
    pub fn new(mode: Mode, paths: Paths, epoll: Epoll, under_init: bool, console: bool) -> Supervisor {
        Supervisor {
            mode,
            paths,
            epoll,
            services: Vec::new(),
            by_name: HashMap::new(),
            enabled: HashSet::new(),
            clients: HashMap::new(),
            next_client: 1,
            pending: Vec::new(),
            base_env: BTreeMap::new(),
            cgroups: Cgroups::new(mode),
            shutting_down: false,
            boot: Instant::now(),
            boot_unix: common::sys::unix_now(),
            under_init,
            console,
            paint: Paint { enabled: console && common::sys::is_tty(2) },
            syslog: Syslog::new(mode),
            own_uid: common::sys::euid(),
            out: crate::console::Console::new(),
            record: None,
            listener: None,
            socket_retry_at: None,
            spare_fd: std::fs::File::open("/dev/null").ok(),
            child_nofile: None,
            notify_counter: 0,
            pids_file: None,
            messages: Messages::All,
            providers: HashMap::new(),
            shutdown_note_at: None,
        }
    }

    // ----- loading service files -------------------------------------------

    /// Load every service file. Returns the number of files with errors.
    pub fn load_all(&mut self) -> usize {
        self.enabled = self.paths.enabled().into_iter().collect();
        let loaded: Vec<(String, std::path::PathBuf, Result<Service, String>)> = self
            .paths
            .all_services()
            .into_iter()
            .map(|(name, file)| {
                let def = config::load_with(&name, &file, &self.paths.overrides(&name));
                (name, file, def)
            })
            .collect();
        self.providers.clear();
        for (name, _, def) in &loaded {
            for p in def.as_ref().map(|d| d.provides.clone()).unwrap_or_default() {
                self.providers.entry(p).or_default().push(name.clone());
            }
        }
        for (name, file, mut def) in loaded {
            if let Ok(d) = &mut def {
                self.resolve_provides(d);
            }
            match self.by_name.get(&name) {
                Some(&i) => {
                    self.services[i].file = Some(file);
                    self.services[i].removed = false;
                    self.replace_def(i, def);
                }
                None => self.add(name, Some(file), def),
            }
        }
        // Services whose files disappeared, and template instances.
        for i in 0..self.services.len() {
            let name = self.services[i].name.clone();
            match self.paths.find(&name) {
                Some(file) => {
                    if name.contains('@') {
                        let def = self.load_def(&name, &file);
                        self.replace_def(i, def);
                    }
                }
                None => {
                    // Still enabled: keep showing it, that needs fixing.
                    self.services[i].removed = !self.enabled.contains(&name);
                    self.replace_def(i, Err(format!("the service file for {name} was removed")));
                }
            }
        }
        // Make sure dependencies that are template instances get loaded.
        let deps: Vec<String> = self
            .services
            .iter()
            .flat_map(|s| s.needs().iter().chain(s.wants()).chain(s.after()).cloned().collect::<Vec<_>>())
            .collect();
        for d in deps {
            self.ensure(&d);
        }
        self.mark_loops();
        self.services.iter().filter(|s| s.def.is_err() && !s.gone()).count()
    }

    /// Use new settings, except: a running service whose file became broken
    /// keeps its working settings (stop command, dependencies, restart
    /// policy) and reports the problem instead.
    fn replace_def(&mut self, i: usize, def: Result<Service, String>) {
        let s = &mut self.services[i];
        let running = s.state.active() || s.has_processes();
        match def {
            Err(e) if running && s.def.is_ok() => s.file_problem = Some(e),
            def => {
                s.file_problem = None;
                if s.def != def {
                    s.def = def;
                }
            }
        }
    }

    fn add(&mut self, name: String, file: Option<std::path::PathBuf>, def: Result<Service, String>) {
        let i = self.services.len();
        self.by_name.insert(name.clone(), i);
        self.services.push(Svc::new(name, file, def));
    }

    /// Index of a service, loading its file if needed. None if there is no file.
    pub fn ensure(&mut self, name: &str) -> Option<usize> {
        if let Some(&i) = self.by_name.get(name) {
            return Some(i);
        }
        let Some(file) = self.paths.find(name) else {
            // Maybe another service provides that name ("network").
            let p = self.provider_for(name)?;
            return self.ensure(&p);
        };
        let def = self.load_def(name, &file);
        self.add(name.to_string(), Some(file), def);
        let i = self.services.len() - 1;
        let deps: Vec<String> = {
            let s = &self.services[i];
            s.needs().iter().chain(s.wants()).chain(s.after()).cloned().collect()
        };
        for d in deps {
            self.ensure(&d);
        }
        Some(i)
    }

    /// Load a service file with its overrides, and point dependencies on
    /// provided names at the service that provides them.
    fn load_def(&self, name: &str, file: &std::path::Path) -> Result<Service, String> {
        let mut def = config::load_with(name, file, &self.paths.overrides(name))?;
        self.resolve_provides(&mut def);
        Ok(def)
    }

    fn resolve_provides(&self, def: &mut Service) {
        for list in [&mut def.needs, &mut def.wants, &mut def.after] {
            for n in list.iter_mut() {
                if self.by_name.contains_key(n.as_str()) || self.paths.find(n).is_some() {
                    continue;
                }
                if let Some(p) = self.provider_for(n) {
                    *n = p;
                }
            }
        }
    }

    /// Why a name can't be found, in words.
    pub fn missing(&self, name: &str) -> String {
        match self.providers.get(name) {
            Some(all) if all.len() > 1 => {
                format!("several services provide {name} ({}); enable the one to use", all.join(", "))
            }
            _ => format!("there is no service file for {name}"),
        }
    }

    /// The service that provides `name`: the one enabled, or the only one.
    pub fn provider_for(&self, name: &str) -> Option<String> {
        let all = self.providers.get(name)?;
        let enabled: Vec<&String> = all.iter().filter(|n| self.enabled.contains(*n)).collect();
        match (enabled.len(), all.len()) {
            (1, _) => Some(enabled[0].clone()),
            (0, 1) => Some(all[0].clone()),
            _ => None,
        }
    }

    /// Find dependency loops and mark every service in one as broken.
    fn mark_loops(&mut self) {
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            New,
            Open,
            Done,
        }
        let n = self.services.len();
        let mut mark = vec![Mark::New; n];
        let mut loops: Vec<Vec<usize>> = Vec::new();

        fn visit(
            sv: &Supervisor,
            i: usize,
            mark: &mut [Mark],
            stack: &mut Vec<usize>,
            loops: &mut Vec<Vec<usize>>,
        ) {
            mark[i] = Mark::Open;
            stack.push(i);
            let s = &sv.services[i];
            for dep in s.needs().iter().chain(s.wants()).chain(s.after()) {
                let Some(&j) = sv.by_name.get(dep) else { continue };
                match mark[j] {
                    Mark::New => visit(sv, j, mark, stack, loops),
                    Mark::Open => {
                        let start = stack.iter().position(|&x| x == j).unwrap_or(0);
                        loops.push(stack[start..].to_vec());
                    }
                    Mark::Done => {}
                }
            }
            stack.pop();
            mark[i] = Mark::Done;
        }

        for i in 0..n {
            if mark[i] == Mark::New {
                visit(self, i, &mut mark, &mut Vec::new(), &mut loops);
            }
        }
        for lp in loops {
            let mut names: Vec<&str> = lp.iter().map(|&i| self.services[i].name.as_str()).collect();
            names.push(names[0]);
            let msg = format!("dependency loop: {}", names.join(" → "));
            for &i in &lp {
                self.replace_def(i, Err(msg.clone()));
            }
        }
    }

    // ----- requests ---------------------------------------------------------

    /// Ask for a service (and what it needs and wants) to be up.
    pub fn request_start(&mut self, i: usize) {
        let mut seen = HashSet::new();
        self.want_up(i, &mut seen);
    }

    fn want_up(&mut self, i: usize, seen: &mut HashSet<usize>) {
        if !seen.insert(i) {
            return;
        }
        let s = &mut self.services[i];
        // A pending restart is now just a start.
        s.restart_after_stop = false;
        if s.target == Target::Down {
            s.target = Target::Up;
            if !s.state.active() {
                s.restart_times.clear();
                s.crash_streak = 0;
                s.restart_at = None;
            }
        }
        let deps: Vec<String> = s.needs().iter().chain(s.wants()).cloned().collect();
        for d in deps {
            if let Some(j) = self.ensure(&d) {
                self.want_up(j, seen);
            }
        }
    }

    pub fn request_stop(&mut self, i: usize) {
        let s = &mut self.services[i];
        s.target = Target::Down;
        s.restart_after_stop = false;
        s.restart_at = None;
        if s.reason.is_some() && s.state.active() {
            s.reason = None;
        }
    }

    /// Stop and start again. Services that need this one restart with it.
    pub fn request_restart(&mut self, i: usize) {
        let s = &self.services[i];
        if !(s.state.active() || s.state == State::Waiting) {
            self.request_start(i);
            return;
        }
        // Everything that (transitively) needs i and is up comes back too.
        let mut todo = vec![i];
        let mut seen = HashSet::new();
        while let Some(k) = todo.pop() {
            if !seen.insert(k) {
                continue;
            }
            let sk = &mut self.services[k];
            sk.restart_after_stop = true;
            sk.target = Target::Down;
            sk.restart_at = None;
            sk.reason = None;
            let name = sk.name.clone();
            for (j, other) in self.services.iter().enumerate() {
                // Finished oneshots and groups aren't redone (see reconcile),
                // and neither is what sits behind them.
                if other.target == Target::Up && other.state != State::Done && other.needs().contains(&name) {
                    todo.push(j);
                }
            }
        }
    }

    pub fn begin_shutdown(&mut self) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        self.shutdown_note_at = Some(Instant::now() + SHUTDOWN_NOTE_EVERY);
        if let Some(record) = &mut self.record {
            record.shutdown_begins();
            record.line("supervisor: stopping all services");
        }
        if self.chatty() {
            self.say("stopping all services");
        }
        for s in &mut self.services {
            s.target = Target::Down;
            s.restart_after_stop = false;
            s.restart_at = None;
        }
    }

    /// True once shutting down and nothing is left running.
    pub fn finished(&self) -> bool {
        self.shutting_down && self.services.iter().all(|s| !s.state.active() && !s.has_processes())
    }

    pub fn power(&mut self, action: Power) -> Result<String, String> {
        if self.mode != Mode::System || !self.under_init {
            return Err("power actions only work for the system supervisor started by init".into());
        }
        // A second request (the power button pressed twice) would make init
        // stop waiting and skip the services' stop commands. Ctrl-Alt-Del
        // twice still does that on purpose; it goes to init directly.
        if self.shutting_down {
            return Ok("Already shutting down.".into());
        }
        let (sig, word) = match action {
            Power::Reboot => (libc::SIGTERM, "Rebooting"),
            Power::Poweroff => (libc::SIGUSR2, "Powering off"),
            Power::Halt => (libc::SIGUSR1, "Halting"),
        };
        if unsafe { libc::kill(1, sig) } == -1 {
            return Err(format!("could not signal init: {}", std::io::Error::last_os_error()));
        }
        self.begin_shutdown();
        Ok(format!("{word}."))
    }

    // ----- moving states toward targets ------------------------------------

    pub fn reconcile(&mut self) {
        for _ in 0..10_000 {
            let mut changed = false;
            for i in 0..self.services.len() {
                changed |= self.step(i);
            }
            if !changed {
                break;
            }
        }
        // Sockets close once a service is stopped for good.
        for i in 0..self.services.len() {
            let s = &self.services[i];
            if !s.listeners.is_empty() && s.target == Target::Down && !s.state.active() && !s.restart_after_stop {
                self.close_listeners(i);
            }
        }
    }

    fn lookup(&self, name: &str) -> Option<usize> {
        self.by_name.get(name).copied()
    }

    /// Advance one service. Returns true if anything changed.
    fn step(&mut self, i: usize) -> bool {
        let s = &self.services[i];
        match (s.target, s.state) {
            (Target::Up, State::Stopped | State::Failed) => {
                if s.restart_after_stop {
                    return false;
                }
                let s = &mut self.services[i];
                s.reason = None;
                s.set_state(State::Waiting);
                true
            }

            (Target::Up, State::Waiting) => {
                if s.restart_at.is_some() {
                    return false;
                }
                if let Err(e) = &s.def {
                    let msg = e.clone();
                    self.fail(i, msg);
                    return true;
                }
                match self.blocked_on(i) {
                    Blocked::No => {
                        self.start(i);
                        true
                    }
                    Blocked::Wait => false,
                    Blocked::Fail(msg) => {
                        self.fail(i, msg);
                        true
                    }
                }
            }

            // A finished oneshot (or a group with no `run`) stays done when
            // something it needed stops or restarts: its work is finished,
            // and undoing it would cascade (udevd crashing would take every
            // service down, all the way to the login session).
            (Target::Up, State::Done) => false,

            (Target::Up, State::Starting | State::Running | State::Listening) => {
                // Stop if something we need went away for good.
                for need in s.needs() {
                    let Some(j) = self.lookup(need) else { continue };
                    let d = &self.services[j];
                    if d.target == Target::Down && d.restart_after_stop {
                        // It's restarting: step down and come back with it.
                        let s = &mut self.services[i];
                        s.target = Target::Down;
                        s.restart_after_stop = true;
                        return true;
                    }
                    if d.target == Target::Down {
                        let why = if d.state == State::Failed { "failed" } else { "was stopped" };
                        let msg = format!("stopped because {need} {why}");
                        let s = &mut self.services[i];
                        s.target = Target::Down;
                        s.reason = Some(msg);
                        return true;
                    }
                }
                false
            }

            (Target::Down, State::Waiting) => {
                let s = &mut self.services[i];
                s.restart_at = None;
                s.set_state(State::Stopped);
                true
            }

            (Target::Down, State::Starting | State::Running | State::Done | State::Listening) => {
                // Wait for everything that depends on us and is stopping, and
                // for running services that need us: they are about to be
                // stopped too, and must go first. Finished oneshots and
                // groups stay up (see above), so they aren't waited for.
                let name = &s.name;
                let waiting_on_dependent = self.services.iter().any(|o| {
                    let active = o.state.active() || o.has_processes();
                    active
                        && ((o.target == Target::Down && o.refers_to(name))
                            || (o.target == Target::Up && o.state != State::Done && o.needs().contains(name)))
                });
                if waiting_on_dependent {
                    return false;
                }
                self.begin_stop(i);
                true
            }

            (Target::Down, State::Stopped | State::Failed) => {
                if !s.restart_after_stop {
                    return false;
                }
                // Restarting: come back once everything we need is coming back.
                let mut ready_to_return = true;
                for need in s.needs() {
                    let Some(j) = self.lookup(need) else { continue };
                    let d = &self.services[j];
                    if d.target == Target::Down {
                        if d.restart_after_stop {
                            ready_to_return = false;
                        } else if !d.state.active() {
                            // It won't come back; give up on restarting.
                            self.services[i].restart_after_stop = false;
                            return true;
                        }
                    }
                }
                if !ready_to_return {
                    return false;
                }
                let s = &mut self.services[i];
                s.restart_after_stop = false;
                s.target = Target::Up;
                s.restart_times.clear();
                s.crash_streak = 0;
                true
            }

            (_, State::Stopping) => false,
        }
    }

    fn blocked_on(&self, i: usize) -> Blocked {
        let s = &self.services[i];
        // One console service at a time, so two prompts never fight over
        // the keyboard.
        if s.def.as_ref().is_ok_and(|d| d.console) && self.console_in_use(Some(i)) {
            return Blocked::Wait;
        }
        for need in s.needs() {
            let Some(j) = self.lookup(need) else {
                return Blocked::Fail(format!("needs {need}: {}", self.missing(need)));
            };
            let d = &self.services[j];
            if let Err(e) = &d.def {
                return Blocked::Fail(format!("needs {need}, which has a problem: {e}"));
            }
            if d.target == Target::Down && !d.restart_after_stop && !d.state.active() {
                return Blocked::Fail(match (&d.state, &d.reason) {
                    (State::Failed, Some(r)) => format!("needs {need}, which failed: {r}"),
                    (State::Failed, None) => format!("needs {need}, which failed"),
                    _ => format!("needs {need}, which is stopped"),
                });
            }
            if !d.state.ready() || d.target == Target::Down {
                return Blocked::Wait;
            }
        }
        for want in s.wants() {
            let Some(j) = self.lookup(want) else { continue };
            let d = &self.services[j];
            if d.target == Target::Up && !d.state.ready() && d.def.is_ok() {
                return Blocked::Wait;
            }
        }
        for after in s.after() {
            let Some(j) = self.lookup(after) else { continue };
            let d = &self.services[j];
            if d.target == Target::Up && matches!(d.state, State::Waiting | State::Starting) && d.restart_at.is_none() {
                return Blocked::Wait;
            }
        }
        Blocked::No
    }

    // ----- starting ---------------------------------------------------------

    fn start(&mut self, i: usize) {
        let def = match &self.services[i].def {
            Ok(d) => d.clone(),
            Err(e) => {
                let e = e.clone();
                return self.fail(i, e);
            }
        };
        if let Some((cg, pg)) = self.services[i].stuck.clone() {
            let alive = cg.as_ref().is_some_and(|c| !cgroup::pids(c).is_empty())
                || pg.is_some_and(|g| unsafe { libc::killpg(g, 0) } == 0);
            if alive {
                // Try once more; they may have come unstuck.
                if let Some(c) = &cg {
                    cgroup::kill_all(c);
                } else if let Some(g) = pg {
                    unsafe { libc::killpg(g, libc::SIGKILL) };
                }
                return self.fail(
                    i,
                    "processes from its last run won't die (stuck, often on a disk or network share), \
                     so it can't start again without running twice"
                        .into(),
                );
            }
            if let Some(c) = &cg {
                cgroup::remove(c);
            }
            self.services[i].stuck = None;
        }
        let now = Instant::now();
        {
            let s = &mut self.services[i];
            s.no_restart = false;
            s.watchdog_kill = false;
            s.reason = None;
            s.status_text = None;
            s.pending_failure = None;
            s.started_at = Some(now);
            s.first_started_at.get_or_insert(now);
            s.ready_at = None;
        }
        let Some(argv) = def.run.clone() else {
            // Nothing to run: up as soon as its dependencies are.
            let s = &mut self.services[i];
            s.set_state(State::Done);
            s.ready_at = Some(now);
            s.first_ready_at.get_or_insert(now);
            return;
        };
        if !def.listen.is_empty() {
            if let Err(e) = self.open_listeners(i, &def) {
                return self.fail(i, e);
            }
            if def.on_demand {
                let s = &mut self.services[i];
                s.ready_at = Some(now);
                s.first_ready_at.get_or_insert(now);
                self.listen_again(i);
                return self.announce_up(i);
            }
        }
        self.run_now(i, &def, &argv);
    }

    /// Start the program of a service whose dependencies are up.
    fn run_now(&mut self, i: usize, def: &Service, argv: &[String]) {
        let now = Instant::now();
        self.services[i].started_at = Some(now);
        if let common::config::Ready::File(path) = &def.ready {
            // A socket left by an earlier run (or by the initramfs, in /run)
            // would make it look ready before it listens.
            use std::os::unix::fs::FileTypeExt;
            if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
                let _ = std::fs::remove_file(path);
            }
        }
        if let Some(pf) = &def.pidfile {
            // A pidfile left from an earlier run could name an unrelated process.
            let _ = std::fs::remove_file(pf);
        }
        let pid = match self.launch(i, def, argv, false) {
            Ok(pid) => pid,
            Err(msg) => return self.fail(i, msg),
        };

        let s = &mut self.services[i];
        s.pgid = Some(pid);
        s.pgid_start = crate::leftovers::start_time(pid).unwrap_or(0);
        self.save_pgids();
        let s = &mut self.services[i];
        s.set_state(State::Starting);
        s.deadline = def.start_timeout.map(|t| (now + t, Deadline::StartTimeout));
        match def.kind {
            Kind::Forking => s.launcher_pid = Some(pid),
            _ => s.pid = Some(pid),
        }
        if def.kind == Kind::Daemon {
            match &def.ready {
                Ready::Started => self.mark_ready(i),
                Ready::File(_) => self.services[i].poll_at = Some(now),
                Ready::Notify | Ready::Fd(_) => {}
            }
        }
    }

    /// Start a process for service `i`: its `run` command, or its `stop`
    /// command when `is_stop` is set.
    fn launch(&mut self, i: usize, def: &Service, argv: &[String], is_stop: bool) -> Result<i32, String> {
        // Output pipe, shared by every process of this service.
        if self.services[i].output.write.is_none() {
            let (r, w) = ev::pipe().map_err(|e| format!("could not create output pipe: {e}"))?;
            let _ = self.epoll.add(r.as_raw_fd(), Token::Output(i), ev::READ);
            let out = &mut self.services[i].output;
            out.read = Some(r);
            out.write = Some(w);
        }

        let mut env = self.base_env.clone();
        let mut creds = None;
        let mut home = None;
        if let Some(user) = &def.user {
            let u = common::sys::lookup_user(user).ok_or_else(|| format!("user \"{user}\" does not exist"))?;
            let gid = match &def.group {
                Some(g) => common::sys::lookup_group(g).ok_or_else(|| format!("group \"{g}\" does not exist"))?,
                None => u.gid,
            };
            env.insert("HOME".into(), u.home.clone());
            env.insert("USER".into(), u.name.clone());
            env.insert("LOGNAME".into(), u.name.clone());
            if !u.shell.is_empty() {
                env.insert("SHELL".into(), u.shell.clone());
            }
            home = Some(u.home.clone());
            if u.uid != self.own_uid || gid != unsafe { libc::getegid() } {
                creds = Some(spawn::Creds { uid: u.uid, gid, groups: common::sys::user_groups(&u.name, gid) });
            }
        } else if let Some(g) = &def.group {
            let gid = common::sys::lookup_group(g).ok_or_else(|| format!("group \"{g}\" does not exist"))?;
            creds = Some(spawn::Creds { uid: self.own_uid, gid, groups: vec![gid] });
        }
        if let Some(file) = &def.env_file {
            for (k, v) in config::read_env_file(file)? {
                env.insert(k, v);
            }
        }
        for (k, v) in &def.env {
            env.insert(k.clone(), v.clone());
        }

        let cwd = def
            .working_dir
            .clone()
            .or(home)
            .or_else(|| (self.mode == Mode::User).then(|| self.base_env.get("HOME").cloned()).flatten())
            .unwrap_or_else(|| "/".into());

        let mut cgroup_procs = None;
        let mut ready_fd = None;
        let mut ready_write = None;
        if is_stop {
            if let Some(pid) = self.services[i].pid {
                env.insert("MAINPID".into(), pid.to_string());
            }
        } else {
            if let Some(cg) = &self.cgroups {
                if let Some(dir) = cg.create(&def.name) {
                    cgroup_procs = cgroup::open_procs(&dir);
                    for p in cgroup::set_limits(&dir, def) {
                        self.services[i].output.push(format!("[supervisor] {p}"));
                    }
                    self.services[i].oom_kills = cgroup::oom_kills(&dir);
                    self.services[i].cgroup = Some(dir);
                }
            }
            if let Some(w) = def.watchdog {
                env.insert("WATCHDOG_USEC".into(), w.as_micros().to_string());
            }
            match def.ready {
                _ if def.ready == Ready::Notify || def.watchdog.is_some() => {
                    self.notify_counter += 1;
                    // Random part so other users can't guess it and fake READY=1.
                    let name = format!("supervisor/{}/{}/{}/{}", std::process::id(), def.name, self.notify_counter, random_hex());
                    let addr = SocketAddr::from_abstract_name(name.as_bytes())
                        .map_err(|e| format!("could not create notify socket: {e}"))?;
                    let sock = UnixDatagram::bind_addr(&addr).map_err(|e| format!("could not create notify socket: {e}"))?;
                    let _ = sock.set_nonblocking(true);
                    let _ = self.epoll.add(sock.as_raw_fd(), Token::Notify(i), ev::READ);
                    self.drop_notify(i);
                    self.services[i].notify = Some(sock);
                    env.insert("NOTIFY_SOCKET".into(), format!("@{name}"));
                }
                Ready::Fd(n) => {
                    let (r, w) = ev::pipe().map_err(|e| format!("could not create ready pipe: {e}"))?;
                    let _ = self.epoll.add(r.as_raw_fd(), Token::ReadyFd(i), ev::READ);
                    self.drop_ready_pipe(i);
                    self.services[i].ready_pipe = Some(r);
                    ready_fd = Some((w.as_raw_fd(), n));
                    ready_write = Some(w);
                }
                _ => {}
            }
        }

        let output = self.services[i].output.write.as_ref().map(|w| w.as_raw_fd()).unwrap_or(2);
        let console = if def.console {
            Some(
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open("/dev/console")
                    .map_err(|e| format!("could not open the console: {e}"))?,
            )
        } else {
            None
        };
        let result = spawn::spawn(spawn::Spec {
            argv,
            env: env.into_iter().collect(),
            cwd,
            creds,
            output,
            cgroup_procs,
            ready_fd,
            max_open_files: def.max_open_files.map(|v| (v, v)).or(self.child_nofile),
            // With a cgroup, max-processes is set there, for the whole service.
            max_processes: if self.services[i].cgroup.is_some() { None } else { def.max_processes },
            nice: def.nice,
            console,
            listen_fds: if is_stop { Vec::new() } else { self.services[i].listeners.iter().map(|(fd, _)| fd.as_raw_fd()).collect() },
            listen_name: def.name.clone(),
        });
        drop(ready_write);
        result.map_err(|e| {
            let msg = e.to_string();
            let msg = msg.split(" (os error").next().unwrap_or(&msg).to_string();
            format!("could not run {}: {msg}", argv[0])
        })
    }

    /// The pid in a forking service's pidfile, if it is really that
    /// service's daemon: alive and either in its cgroup or re-parented to us.
    fn read_pidfile(&self, i: usize) -> Option<i32> {
        let s = &self.services[i];
        let path = s.def.as_ref().ok()?.pidfile.as_ref()?;
        let pid: i32 = std::fs::read_to_string(path).ok()?.trim().parse().ok()?;
        self.is_ours(i, pid).then_some(pid)
    }

    /// Is `pid` a live process of service `i`: in its cgroup, or
    /// re-parented to us?
    fn is_ours(&self, i: usize, pid: i32) -> bool {
        if pid <= 1 || unsafe { libc::kill(pid, 0) } != 0 {
            return false;
        }
        match &self.services[i].cgroup {
            Some(cg) => cgroup::pids(cg).contains(&pid),
            None => parent_of(pid) == Some(std::process::id() as i32),
        }
    }

    /// The service reported it is ready (or is ready by definition).
    pub fn mark_ready(&mut self, i: usize) {
        let s = &mut self.services[i];
        if s.state != State::Starting {
            return;
        }
        s.set_state(State::Running);
        s.ready_at = Some(Instant::now());
        s.first_ready_at = s.first_ready_at.or(s.ready_at);
        s.watchdog_at = s.def.as_ref().ok().and_then(|d| d.watchdog).map(|w| Instant::now() + w);
        s.poll_at = None;
        if matches!(s.deadline, Some((_, Deadline::StartTimeout))) {
            s.deadline = None;
        }
        // A plain daemon is "ready" the moment it starts, so wait a moment
        // before saying ok: one that crashes right away shouldn't get an ok.
        let plain = s.def.as_ref().is_ok_and(|d| d.ready == Ready::Started && d.kind == Kind::Daemon);
        if plain {
            s.announce_at = Some(Instant::now() + GRACE);
        } else {
            self.announce_up(i);
        }
    }

    fn fail(&mut self, i: usize, reason: String) {
        let s = &mut self.services[i];
        s.reason = Some(reason);
        s.target = Target::Down;
        s.restart_at = None;
        s.restart_after_stop = false;
        s.set_state(State::Failed);
        self.announce_fail(i);
    }

    // ----- stopping ---------------------------------------------------------

    fn begin_stop(&mut self, i: usize) {
        let def = self.services[i].def.clone().ok();
        let now = Instant::now();
        let stop_timeout = def.as_ref().map(|d| d.stop_timeout).unwrap_or(Duration::from_secs(10));
        let stop_cmd = def.as_ref().and_then(|d| d.stop.clone());

        let s = &mut self.services[i];
        s.restart_at = None;
        s.poll_at = None;
        if s.state == State::Done && s.pid.is_none() {
            // A finished oneshot or a group: run its stop command, if any.
            if let (Some(def), Some(argv)) = (&def, &stop_cmd) {
                match self.launch(i, def, argv, true) {
                    Ok(pid) => {
                        let s = &mut self.services[i];
                        s.stop_pid = Some(pid);
                        s.set_state(State::Stopping);
                        s.deadline = Some((now + stop_timeout, Deadline::StopKill));
                        return;
                    }
                    Err(e) => self.services[i].output.push(format!("[supervisor] {e}")),
                }
            }
            return self.finish_stop(i);
        }

        let main = s.pid.or(s.launcher_pid);
        let Some(main) = main else {
            return self.finish_stop(i);
        };
        let mut signalled = false;
        if let (Some(def), Some(argv)) = (&def, &stop_cmd) {
            match self.launch(i, def, argv, true) {
                Ok(pid) => {
                    self.services[i].stop_pid = Some(pid);
                    signalled = true;
                }
                Err(e) => self.services[i].output.push(format!("[supervisor] {e}")),
            }
        }
        if !signalled {
            let sig = def.as_ref().map(|d| d.stop_signal).unwrap_or(libc::SIGTERM);
            unsafe {
                libc::kill(main, sig);
                libc::kill(main, libc::SIGCONT);
            }
        }
        let s = &mut self.services[i];
        s.set_state(State::Stopping);
        s.deadline = Some((now + stop_timeout, Deadline::StopKill));
    }

    fn finish_stop(&mut self, i: usize) {
        self.unwatch_listeners(i);
        self.kill_leftovers(i);
        self.drop_notify(i);
        self.drop_ready_pipe(i);
        let s = &mut self.services[i];
        s.deadline = None;
        s.poll_at = None;
        s.watchdog_at = None;
        s.pid = None;
        s.launcher_pid = None;
        s.stop_pid = None;
        if let Some(cg) = s.cgroup.take() {
            cgroup::remove(&cg);
        }
        s.set_state(State::Stopped);
        self.announce_stopped(i);
    }

    /// Kill whatever is left of the service's processes.
    fn kill_leftovers(&mut self, i: usize) {
        let s = &mut self.services[i];
        let keep = s.def.as_ref().is_ok_and(|d| !d.stop_children);
        if keep {
            // stop-children = false: leave them (ssh sessions under sshd).
        } else if let Some(cg) = &s.cgroup {
            cgroup::kill_all(cg);
        } else if let Some(pg) = s.pgid {
            unsafe { libc::killpg(pg, libc::SIGKILL) };
        }
        if s.pgid.take().is_some() {
            self.save_pgids();
        }
    }

    fn save_pgids(&self) {
        if let Some(file) = &self.pids_file {
            let groups: Vec<(i32, u64, String)> =
                self.services.iter().filter_map(|s| Some((s.pgid?, s.pgid_start, s.name.clone()))).collect();
            crate::leftovers::save(file, &groups);
        }
    }

    fn drop_notify(&mut self, i: usize) {
        if let Some(sock) = self.services[i].notify.take() {
            self.epoll.remove(sock.as_raw_fd());
        }
    }

    fn drop_ready_pipe(&mut self, i: usize) {
        if let Some(fd) = self.services[i].ready_pipe.take() {
            self.epoll.remove(fd.as_raw_fd());
        }
    }

    // ----- sockets ------------------------------------------------------------

    /// Open the service's `listen` sockets, unless they already are.
    fn open_listeners(&mut self, i: usize, def: &Service) -> Result<(), String> {
        if !self.services[i].listeners.is_empty() {
            return Ok(());
        }
        let gid = match &def.listen_group {
            Some(g) => Some(common::sys::lookup_group(g).ok_or_else(|| format!("group \"{g}\" does not exist"))?),
            None => None,
        };
        let mut opened = Vec::new();
        for l in &def.listen {
            let fd = open_socket(l, def.listen_mode, gid).map_err(|e| {
                let e = e.to_string();
                format!("could not listen on {l}: {}", e.split(" (os error").next().unwrap_or(&e))
            });
            let file = match l {
                config::Listen::Unix(p) => Some(p.clone()),
                _ => None,
            };
            match fd {
                Ok(fd) => opened.push((fd, file)),
                Err(e) => {
                    for (_, f) in opened.into_iter() {
                        if let Some(f) = f {
                            let _ = std::fs::remove_file(f);
                        }
                    }
                    return Err(e);
                }
            }
        }
        self.services[i].listeners = opened;
        Ok(())
    }

    /// Wait for a connection to start the program.
    fn listen_again(&mut self, i: usize) {
        let s = &mut self.services[i];
        s.set_state(State::Listening);
        s.pid = None;
        s.deadline = None;
        if !s.listen_watched {
            for (fd, _) in &s.listeners {
                let _ = self.epoll.add(fd.as_raw_fd(), Token::Listen(i), ev::READ);
            }
            s.listen_watched = true;
        }
    }

    fn unwatch_listeners(&mut self, i: usize) {
        let s = &mut self.services[i];
        if std::mem::take(&mut s.listen_watched) {
            for (fd, _) in &s.listeners {
                self.epoll.remove(fd.as_raw_fd());
            }
        }
    }

    fn close_listeners(&mut self, i: usize) {
        self.unwatch_listeners(i);
        for (fd, file) in std::mem::take(&mut self.services[i].listeners) {
            drop(fd);
            if let Some(f) = file {
                let _ = std::fs::remove_file(f);
            }
        }
    }

    /// A connection (or datagram) arrived for an on-demand service.
    pub fn on_connection(&mut self, i: usize) {
        self.unwatch_listeners(i);
        if self.services[i].state != State::Listening || self.services[i].target != Target::Up {
            return;
        }
        let Ok(def) = self.services[i].def.clone() else { return };
        let Some(argv) = def.run.clone() else { return };
        self.run_now(i, &def, &argv);
    }

    // ----- process exits ------------------------------------------------------

    /// Reap every exited child and react to it.
    pub fn reap(&mut self) {
        loop {
            let mut status = 0;
            let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if pid <= 0 {
                return;
            }
            self.on_exit(pid, status);
        }
    }

    fn on_exit(&mut self, pid: i32, status: i32) {
        let Some(i) = self
            .services
            .iter()
            .position(|s| s.pid == Some(pid) || s.launcher_pid == Some(pid) || s.stop_pid == Some(pid))
        else {
            return; // an orphan that ended up with us
        };
        let (success, desc) = common::sys::describe_exit(status);
        let def = self.services[i].def.clone().ok();

        if self.services[i].stop_pid == Some(pid) {
            let s = &mut self.services[i];
            s.stop_pid = None;
            if !success {
                s.output.push(format!("[supervisor] stop command {desc}"));
            }
            if s.state == State::Stopping && s.pid.is_none() && s.launcher_pid.is_none() {
                self.finish_stop(i);
            }
            return;
        }

        if self.services[i].launcher_pid == Some(pid) {
            self.services[i].launcher_pid = None;
            let state = self.services[i].state;
            if state == State::Stopping {
                if self.services[i].pid.is_none() && self.services[i].stop_pid.is_none() {
                    self.finish_stop(i);
                }
                return;
            }
            if state != State::Starting {
                return;
            }
            if !success {
                let reason = self.services[i].pending_failure.take().unwrap_or(desc);
                self.kill_leftovers(i);
                return self.crashed(i, reason, false);
            }
            // The launcher forked the real daemon and exited. Find it; the
            // daemon may write its pidfile a moment later, so keep looking
            // until the start timeout.
            match self.read_pidfile(i) {
                Some(main) => {
                    self.services[i].pid = Some(main);
                    self.mark_ready(i);
                }
                None => self.services[i].poll_at = Some(Instant::now() + Duration::from_millis(50)),
            }
            return;
        }

        // The main process ended.
        self.services[i].pid = None;
        self.services[i].watchdog_at = None;
        let mut desc = desc;
        if let Some(cg) = &self.services[i].cgroup {
            if cgroup::oom_kills(cg) > self.services[i].oom_kills {
                desc.push_str(" (out of memory)");
            }
        }
        if libc::WIFEXITED(status) {
            let code = libc::WEXITSTATUS(status);
            if def.as_ref().is_some_and(|d| d.give_up_codes.contains(&code)) {
                self.services[i].no_restart = true;
            }
        }
        if let Some(line) = def.as_ref().and_then(|d| d.login_line.as_deref()) {
            if self.mode == Mode::System {
                common::utmp::line_ended(line, pid);
            }
        }
        let state = self.services[i].state;
        if state == State::Stopping {
            if self.services[i].stop_pid.is_none() {
                self.finish_stop(i);
            } else {
                self.kill_leftovers(i);
            }
            return;
        }
        self.kill_leftovers(i);
        let oneshot = def.as_ref().is_some_and(|d| d.kind == Kind::Oneshot);
        if oneshot && state == State::Starting && success {
            let s = &mut self.services[i];
            s.deadline = None;
            s.set_state(State::Done);
            s.ready_at = Some(Instant::now());
            s.first_ready_at = s.first_ready_at.or(s.ready_at);
            if let Some(cg) = s.cgroup.take() {
                cgroup::remove(&cg);
            }
            self.announce_up(i);
            return;
        }
        let reason = self.services[i].pending_failure.take().unwrap_or(desc);
        self.crashed(i, reason, success);
    }

    /// The service ended on its own. Restart it or mark it stopped/failed.
    fn crashed(&mut self, i: usize, mut reason: String, mut success: bool) {
        self.drop_notify(i);
        self.drop_ready_pipe(i);
        let policy =
            self.services[i].def.as_ref().map(|d| (d.restart, d.restart_delay, d.restart_limit, d.restart_delay_max)).ok();
        let shutting_down = self.shutting_down;
        let s = &mut self.services[i];
        s.deadline = None;
        s.poll_at = None;
        s.launcher_pid = None;
        s.watchdog_at = None;
        if let Some(cg) = s.cgroup.take() {
            cgroup::remove(&cg);
        }

        if s.target == Target::Down {
            s.set_state(State::Stopped);
            return self.announce_stopped(i);
        }
        // An on-demand program that exits cleanly (idle) waits for the
        // next connection again.
        let on_demand = s.def.as_ref().is_ok_and(|d| d.on_demand) && !s.listeners.is_empty();
        if on_demand && success && !shutting_down {
            // Leaving it unanswered would start it again and again.
            if !connection_waiting(&s.listeners) {
                s.reason = None;
                s.crash_streak = 0;
                return self.listen_again(i);
            }
            reason = "exited without taking the waiting connection".into();
            success = false;
        }

        let Some((restart, delay, limit, delay_max)) = policy else {
            return self.fail(i, reason);
        };
        let no_restart = std::mem::take(&mut s.no_restart);
        let wants_restart = !shutting_down
            && !no_restart
            && match restart {
                Restart::Always => true,
                Restart::OnFailure => !success,
                Restart::Never => false,
            };
        if !wants_restart {
            if no_restart {
                return self.fail(i, format!("{reason}, which means it shouldn't be restarted (give-up-codes)"));
            }
            if success {
                s.reason = Some(reason);
                s.target = Target::Down;
                s.set_state(State::Stopped);
                return self.announce_stopped(i);
            }
            return self.fail(i, reason);
        }

        let now = Instant::now();
        while s.restart_times.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60)) {
            s.restart_times.pop_front();
        }
        if limit > 0 && s.restart_times.len() >= limit as usize {
            let n = s.restart_times.len();
            return self.fail(i, format!("{reason} (gave up after {n} restarts in a minute)"));
        }
        // Wait longer after each crash in a row, up to restart-delay-max. A
        // run that lasted longer than that counts as healthy and starts over.
        if s.ready_at.is_some_and(|t| now.duration_since(t) > delay_max.max(Duration::from_secs(10))) {
            s.crash_streak = 0;
        }
        let delay = delay.mul_f64(2f64.powi(s.crash_streak.min(20) as i32)).min(delay_max);
        s.crash_streak += 1;
        s.restart_times.push_back(now);
        s.restarts += 1;
        s.restart_at = Some(now + delay);
        s.reason = Some(reason);
        s.set_state(State::Waiting);
        self.announce_restart(i, delay);
    }

    // ----- timers and readiness ---------------------------------------------

    /// Milliseconds until the next timer, or -1 for none.
    pub fn next_timeout(&self) -> i32 {
        let now = Instant::now();
        let next = self
            .services
            .iter()
            .flat_map(|s| [s.restart_at, s.deadline.map(|d| d.0), s.poll_at, s.announce_at, s.watchdog_at])
            .flatten()
            .chain(self.shutdown_note_at)
            .min();
        let housekeeping = !self.clients.is_empty() || self.listener.is_none();
        let next = if housekeeping {
            Some(next.map_or(now + Duration::from_secs(1), |t| t.min(now + Duration::from_secs(1))))
        } else {
            next
        };
        let next = if self.out.pending() {
            Some(next.map_or(now + Duration::from_millis(100), |t| t.min(now + Duration::from_millis(100))))
        } else {
            next
        };
        let next = if self.pending.is_empty() {
            next
        } else {
            Some(next.map_or(now + GRACE / 4, |t| t.min(now + GRACE / 4)))
        };
        match next {
            None => -1,
            Some(t) if t <= now => 0,
            Some(t) => (t - now).as_millis().min(i32::MAX as u128) as i32 + 1,
        }
    }

    pub fn on_timers(&mut self) {
        let now = Instant::now();
        if self.shutdown_note_at.is_some_and(|t| t <= now) {
            self.shutdown_note_at = Some(now + SHUTDOWN_NOTE_EVERY);
            let waiting: Vec<String> = self
                .services
                .iter()
                .filter(|s| s.state == State::Stopping)
                .map(|s| format!("{} ({})", s.name, common::format::duration(s.since.elapsed().as_secs_f64())))
                .collect();
            if !waiting.is_empty() && self.report_problems() {
                self.say(&format!("still waiting for: {}", waiting.join(", ")));
            }
        }
        for i in 0..self.services.len() {
            let s = &mut self.services[i];
            if s.watchdog_at.is_some_and(|t| t <= now) {
                s.watchdog_at = None;
                if let Some(pid) = s.pid {
                    if s.watchdog_kill {
                        unsafe { libc::kill(pid, libc::SIGKILL) };
                    } else {
                        let secs = s.def.as_ref().ok().and_then(|d| d.watchdog).map_or(0.0, |w| w.as_secs_f64());
                        s.pending_failure =
                            Some(format!("stopped responding (no watchdog ping for {})", common::format::duration(secs)));
                        s.output.push("[supervisor] watchdog ping missed, sending SIGABRT".into());
                        unsafe { libc::kill(pid, libc::SIGABRT) };
                        s.watchdog_kill = true;
                        s.watchdog_at = Some(now + Duration::from_secs(5));
                    }
                }
            }
            let s = &mut self.services[i];
            if s.restart_at.is_some_and(|t| t <= now) {
                s.restart_at = None;
            }
            if s.announce_at.is_some_and(|t| t <= now) {
                s.announce_at = None;
                if s.state == State::Running {
                    self.announce_up(i);
                }
            }
            let s = &mut self.services[i];
            let forking = s.def.as_ref().is_ok_and(|d| d.kind == Kind::Forking);
            if forking && s.poll_at.is_some_and(|t| t <= now) {
                s.poll_at = None;
                if s.state == State::Starting && s.pid.is_none() && s.launcher_pid.is_none() {
                    match self.read_pidfile(i) {
                        Some(main) => {
                            self.services[i].pid = Some(main);
                            self.mark_ready(i);
                        }
                        None => self.services[i].poll_at = Some(now + Duration::from_millis(100)),
                    }
                }
            }
            let s = &mut self.services[i];
            if s.poll_at.is_some_and(|t| t <= now) {
                let path = match &s.def {
                    Ok(Service { ready: Ready::File(p), .. }) => Some(p.clone()),
                    _ => None,
                };
                match path {
                    Some(p) if p.exists() => {
                        s.poll_at = None;
                        self.mark_ready(i);
                    }
                    Some(_) => s.poll_at = Some(now + Duration::from_millis(100)),
                    None => s.poll_at = None,
                }
            }
            let s = &mut self.services[i];
            let Some((when, what)) = s.deadline else { continue };
            if when > now {
                continue;
            }
            s.deadline = None;
            match what {
                Deadline::StartTimeout => {
                    let secs = s.def.as_ref().ok().and_then(|d| d.start_timeout).map(|t| t.as_secs_f64()).unwrap_or(0.0);
                    s.pending_failure = Some(format!("was not ready after {}", common::format::duration(secs)));
                    s.output.push("[supervisor] start timed out, killing it".into());
                    let alive = s.pid.is_some() || s.launcher_pid.is_some();
                    for pid in [s.pid, s.launcher_pid].into_iter().flatten() {
                        unsafe { libc::kill(pid, libc::SIGKILL) };
                    }
                    self.kill_leftovers(i);
                    if !alive {
                        // Nothing to wait for (a forking daemon that never wrote its pidfile).
                        let reason = self.services[i].pending_failure.take().unwrap_or_default();
                        let pidfile = self.services[i].def.as_ref().ok().and_then(|d| d.pidfile.clone());
                        let reason = match pidfile {
                            Some(p) => format!("{reason}: no running daemon in {}", p.display()),
                            None => reason,
                        };
                        self.crashed(i, reason, false);
                    }
                }
                Deadline::StopKill => {
                    s.output.push("[supervisor] did not stop in time, killing it".into());
                    for pid in [s.pid, s.launcher_pid, s.stop_pid].into_iter().flatten() {
                        unsafe { libc::kill(pid, libc::SIGKILL) };
                    }
                    if s.def.as_ref().is_ok_and(|d| d.stop_children) {
                        if let Some(cg) = &s.cgroup {
                            cgroup::kill_all(cg);
                        } else if let Some(pg) = s.pgid {
                            unsafe { libc::killpg(pg, libc::SIGKILL) };
                        }
                    }
                    s.deadline = Some((now + Duration::from_secs(5), Deadline::Abandon));
                }
                Deadline::Abandon => {
                    s.output.push("[supervisor] processes would not die; giving up on them".into());
                    let stuck = (s.cgroup.take(), s.pgid);
                    self.finish_stop(i);
                    let s = &mut self.services[i];
                    s.stuck = Some(stuck);
                    s.reason = Some("some of its processes won't die (stuck in the kernel)".into());
                }
            }
        }
    }

    /// Messages arrived on a service's NOTIFY_SOCKET.
    pub fn on_notify(&mut self, i: usize) {
        let mut buf = [0u8; 4096];
        loop {
            let Some(sock) = self.services[i].notify.as_ref() else { return };
            let n = match sock.recv(&mut buf) {
                Ok(n) => n,
                Err(_) => return,
            };
            let text = String::from_utf8_lossy(&buf[..n]).into_owned();
            for line in text.lines() {
                let (key, value) = line.split_once('=').unwrap_or((line, ""));
                let s = &mut self.services[i];
                match key {
                    "READY" if value == "1" => {
                        if s.status_text.as_deref() == Some(RELOADING) {
                            s.status_text = None;
                        }
                        self.mark_ready(i);
                    }
                    "STATUS" => s.status_text = Some(value.to_string()),
                    "RELOADING" if value == "1" => s.status_text = Some(RELOADING.into()),
                    "STOPPING" if value == "1" => s.status_text = Some("stopping".into()),
                    "ERRNO" => {
                        if let Ok(n) = value.parse::<i32>() {
                            let e = std::io::Error::from_raw_os_error(n).to_string();
                            s.pending_failure = Some(format!("reported: {}", e.split(" (os error").next().unwrap_or(&e)));
                        }
                    }
                    "WATCHDOG" if value == "1" => {
                        if s.watchdog_at.is_some() && !s.watchdog_kill {
                            s.watchdog_at = s.def.as_ref().ok().and_then(|d| d.watchdog).map(|w| Instant::now() + w);
                        }
                    }
                    "WATCHDOG" if value == "trigger" => {
                        if s.watchdog_at.is_some() {
                            s.watchdog_at = Some(Instant::now());
                        }
                    }
                    "EXTEND_TIMEOUT_USEC" => {
                        // A slow start (or stop) asking for more time.
                        if let (Ok(us), Some((when, what))) = (value.parse::<u64>(), s.deadline) {
                            if matches!(what, Deadline::StartTimeout | Deadline::StopKill) {
                                let asked = Instant::now() + Duration::from_micros(us);
                                s.deadline = Some((when.max(asked), what));
                            }
                        }
                    }
                    "MAINPID" => {
                        if let Ok(pid) = value.parse::<i32>() {
                            if self.is_ours(i, pid) {
                                self.services[i].pid = Some(pid);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Something was written to the `ready = "fd:N"` pipe.
    pub fn on_ready_fd(&mut self, i: usize) {
        let Some(fd) = self.services[i].ready_pipe.as_ref() else { return };
        let mut buf = [0u8; 256];
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n > 0 {
            self.mark_ready(i);
        }
        if n == 0 && self.services[i].state == State::Starting && self.services[i].pending_failure.is_none() {
            // Closed without a word: it will never say it's ready.
            let fd_no = match self.services[i].def.as_ref().map(|d| &d.ready) {
                Ok(Ready::Fd(n)) => *n,
                _ => 0,
            };
            let s = &mut self.services[i];
            s.pending_failure = Some(format!("closed fd {fd_no} without saying it was ready"));
            if let Some(pid) = s.pid {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            self.kill_leftovers(i);
        }
        // Keep reading until it closes the pipe: closing our end first would
        // kill it with SIGPIPE if it says it's ready again.
        if n == 0 {
            self.drop_ready_pipe(i);
        }
    }

    /// New output from a service.
    pub fn on_output(&mut self, i: usize) {
        let lines = self.services[i].output.read_lines();
        if lines.is_empty() {
            return;
        }
        let log = self.services[i].def.as_ref().map(|d| d.log).unwrap_or(Log::Syslog);
        let pid = self.services[i].pid.unwrap_or(0);
        for line in &lines {
            match log {
                Log::Syslog => self.syslog.send(&self.services[i].name, pid, line),
                Log::File => self.append_log_file(i, line),
                Log::Console => {
                    let name = self.services[i].name.clone();
                    self.note(&format!("{name}: {line}"));
                    let text = format!("{}: {line}", self.paint.paint(Color::Dim, &name));
                    self.out.line(&text);
                }
                Log::None => {}
            }
            self.services[i].output.push(line.clone());
        }
        self.send_to_followers(i, &lines);
    }

    fn append_log_file(&mut self, i: usize, line: &str) {
        use std::io::Write;
        let s = &mut self.services[i];
        if s.output.file.is_none() {
            let _ = std::fs::create_dir_all(&self.paths.log_dir);
            let path = self.paths.log_dir.join(format!("{}.log", s.name));
            s.output.file = std::fs::OpenOptions::new().create(true).append(true).open(path).ok();
        }
        if let Some(f) = &mut s.output.file {
            let when = common::sys::date_time(common::sys::unix_now());
            if writeln!(f, "{when} {line}").is_err() {
                s.output.file = None;
            } else if f.metadata().map(|m| m.len() > LOG_FILE_LIMIT).unwrap_or(false) {
                // Keep one old file and start a new one.
                let path = self.paths.log_dir.join(format!("{}.log", s.name));
                let _ = std::fs::rename(&path, path.with_extension("log.old"));
                s.output.file = None;
            }
        }
    }

    /// Is a service other than `except` using the console right now?
    pub fn console_in_use(&self, except: Option<usize>) -> bool {
        self.services.iter().enumerate().any(|(j, o)| {
            Some(j) != except && o.def.as_ref().is_ok_and(|d| d.console) && o.has_processes()
        })
    }

    // ----- console messages ---------------------------------------------------

    fn say(&mut self, msg: &str) {
        let line = self.paint.paint(Color::Dim, &format!("supervisor: {msg}"));
        self.out.line(&line);
    }

    /// Print routine lines (started, stopped)?
    pub fn chatty(&self) -> bool {
        self.console && self.messages == Messages::All
    }

    /// Print problems (failed, restarting)?
    pub fn report_problems(&self) -> bool {
        self.console && self.messages != Messages::None
    }

    /// For the boot and shutdown records, whatever the console shows.
    fn note(&mut self, text: &str) {
        if let Some(record) = &mut self.record {
            record.line(text);
        }
    }

    /// Writes the boot record once nothing is on its way up any more.
    pub fn boot_progress(&mut self) {
        if self.record.is_some() {
            let settled = !self.services.iter().any(|s| matches!(s.state, State::Waiting | State::Starting));
            if let Some(record) = &mut self.record {
                record.boot_progress(settled);
            }
        }
    }

    fn announce_up(&mut self, i: usize) {
        self.note(&format!("[  ok  ] {}", self.services[i].name));
        if self.chatty() {
            let tag = self.paint.paint(Color::Green, "  ok  ");
            let line = format!("[{tag}] {}", self.services[i].name);
            self.out.line(&line);
        }
    }

    fn announce_fail(&mut self, i: usize) {
        let s = &self.services[i];
        self.note(&format!("[ fail ] {}: {}", s.name, s.reason.as_deref().unwrap_or("failed")));
        if self.report_problems() {
            let s = &self.services[i];
            let tag = self.paint.paint(Color::Red, " fail ");
            let line = format!("[{tag}] {}: {}", s.name, s.reason.as_deref().unwrap_or("failed"));
            self.out.line(&line);
        }
    }

    fn announce_restart(&mut self, i: usize, delay: Duration) {
        let s = &self.services[i];
        self.note(&format!(
            "[retry ] {}: {}, restarting in {}",
            s.name,
            s.reason.as_deref().unwrap_or("ended"),
            common::format::duration(delay.as_secs_f64())
        ));
        if self.report_problems() {
            let s = &self.services[i];
            let tag = self.paint.paint(Color::Yellow, "retry ");
            let line = format!(
                "[{tag}] {}: {}, restarting in {}",
                s.name,
                s.reason.as_deref().unwrap_or("ended"),
                common::format::duration(delay.as_secs_f64())
            );
            self.out.line(&line);
        }
    }

    fn announce_stopped(&mut self, i: usize) {
        self.note(&format!("[ stop ] {}", self.services[i].name));
        if self.chatty() {
            let tag = self.paint.paint(Color::Dim, " stop ");
            let line = format!("[{tag}] {}", self.services[i].name);
            self.out.line(&line);
        }
    }

    // ----- reporting ----------------------------------------------------------

    pub fn info(&self, i: usize, lines: usize) -> ServiceInfo {
        let s = &self.services[i];
        let dep_states = |names: &[String]| -> Vec<(String, String)> {
            names
                .iter()
                .map(|n| {
                    let st = match self.lookup(n) {
                        Some(j) => self.services[j].state_word().to_string(),
                        None => "missing".to_string(),
                    };
                    (n.clone(), st)
                })
                .collect()
        };
        let memory = s.cgroup.as_ref().and_then(|cg| cgroup::memory(cg)).or_else(|| s.pid.and_then(rss));
        let mut reason = s.reason.clone();
        if s.state == State::Waiting && s.restart_at.is_none() && reason.is_none() {
            reason = self.waiting_for(i);
        }
        if let Some(p) = &s.file_problem {
            reason = Some(format!("its file has a problem, so it keeps the old settings: {p}"));
        }
        ServiceInfo {
            name: s.name.clone(),
            description: s.def.as_ref().map(|d| d.description.clone()).unwrap_or_default(),
            group: s.def.as_ref().map(|d| d.run.is_none()).unwrap_or(false),
            state: s.state_word().to_string(),
            enabled: self.enabled.contains(&s.name),
            pid: s.pid,
            since_secs: s.since.elapsed().as_secs_f64(),
            restarts: s.restarts,
            memory,
            reason: match (&s.def, reason) {
                (Err(e), None) => Some(e.clone()),
                (_, r) => r,
            },
            status_text: s.status_text.clone(),
            file: s.file.as_ref().map(|f| f.display().to_string()),
            overrides: s.def.as_ref().map(|d| d.overrides.iter().map(|o| o.display().to_string()).collect()).unwrap_or_default(),
            provides: s.def.as_ref().map(|d| d.provides.clone()).unwrap_or_default(),
            listen: s.def.as_ref().map(|d| d.listen.iter().map(|l| l.to_string()).collect()).unwrap_or_default(),
            on_demand: s.def.as_ref().is_ok_and(|d| d.on_demand),
            needs: dep_states(s.needs()),
            wants: dep_states(s.wants()),
            after: dep_states(s.after()),
            last_lines: s.output.last(lines),
        }
    }

    fn waiting_for(&self, i: usize) -> Option<String> {
        let s = &self.services[i];
        let pending: Vec<&str> = s
            .needs()
            .iter()
            .chain(s.wants())
            .filter(|n| self.lookup(n).is_some_and(|j| !self.services[j].state.ready()))
            .map(|n| n.as_str())
            .collect();
        (!pending.is_empty()).then(|| format!("waiting for {}", pending.join(", ")))
    }

    pub fn timeline(&self) -> Vec<TimelineEntry> {
        let mut entries: Vec<TimelineEntry> = self
            .services
            .iter()
            .filter_map(|s| {
                let started = s.first_started_at?;
                Some(TimelineEntry {
                    name: s.name.clone(),
                    started: started.saturating_duration_since(self.boot).as_secs_f64(),
                    ready: s.first_ready_at.map(|r| r.saturating_duration_since(self.boot).as_secs_f64()),
                    state: s.state_word().to_string(),
                })
            })
            .collect();
        entries.sort_by(|a, b| a.started.total_cmp(&b.started));
        entries
    }
}

/// Log files are rotated at this size; one older file (.log.old) is kept.
const LOG_FILE_LIMIT: u64 = 10 * 1024 * 1024;

/// How long a plain daemon must stay up before `svctrl start` calls it started.
/// Catches programs that crash right away (bad flags, missing config).
pub const GRACE: Duration = Duration::from_millis(300);

/// How often shutdown says which services it is still waiting for.
const SHUTDOWN_NOTE_EVERY: Duration = Duration::from_secs(5);

/// Status text while a notify service reloads (RELOADING=1 until READY=1).
const RELOADING: &str = "reloading its configuration";

enum Blocked {
    No,
    Wait,
    Fail(String),
}

fn random_hex() -> String {
    let mut buf = [0u8; 12];
    unsafe { libc::getrandom(buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// Is a connection or datagram waiting on any of these sockets?
fn connection_waiting(listeners: &[(std::os::fd::OwnedFd, Option<std::path::PathBuf>)]) -> bool {
    let mut fds: Vec<libc::pollfd> =
        listeners.iter().map(|(fd, _)| libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 0) > 0 }
}

/// Create a listening socket for `listen`.
fn open_socket(l: &config::Listen, mode: u32, gid: Option<u32>) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::net::{Ipv4Addr, SocketAddr as NetAddr, TcpListener, UdpSocket};
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use std::os::unix::net::UnixListener;
    // "631" means every address; fall back to IPv4 only if IPv6 is off.
    let v4 = |a: &NetAddr| a.is_ipv6() && a.ip().is_unspecified();
    let v4_addr = |a: &NetAddr| NetAddr::from((Ipv4Addr::UNSPECIFIED, a.port()));
    Ok(match l {
        config::Listen::Unix(path) => {
            // A socket file left by an earlier run.
            if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
                std::fs::remove_file(path)?;
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let sock = UnixListener::bind(path)?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
            if gid.is_some() {
                std::os::unix::fs::chown(path, None, gid)?;
            }
            sock.into()
        }
        config::Listen::Abstract(name) => UnixListener::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes())?)?.into(),
        config::Listen::Tcp(a) => match TcpListener::bind(a) {
            Err(e) if v4(a) && e.raw_os_error() == Some(libc::EAFNOSUPPORT) => TcpListener::bind(v4_addr(a))?.into(),
            r => r?.into(),
        },
        config::Listen::Udp(a) => match UdpSocket::bind(a) {
            Err(e) if v4(a) && e.raw_os_error() == Some(libc::EAFNOSUPPORT) => UdpSocket::bind(v4_addr(a))?.into(),
            r => r?.into(),
        },
    })
}

fn parent_of(pid: i32) -> Option<i32> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    text.lines().find_map(|l| l.strip_prefix("PPid:")).and_then(|v| v.trim().parse().ok())
}

/// Resident memory of one process, for when there is no cgroup.
fn rss(pid: i32) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = text.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}
