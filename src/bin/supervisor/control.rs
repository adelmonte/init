// SPDX-License-Identifier: GPL-3.0-or-later
//! The control socket: requests from svctrl and their answers.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant};

use common::paths::{Mode, Paths};

use common::protocol::{encode, ActionResult, LogLine, Request, Response};

use crate::engine::Supervisor;
use crate::ev::{self, Token};
use crate::service::{State, Target};

pub struct Client {
    stream: UnixStream,
    inbuf: Vec<u8>,
    outbuf: Vec<u8>,
    uid: u32,
    /// Streaming new output lines of this service (`logs --follow`).
    pub follow: Option<usize>,
    close_when_flushed: bool,
    want_write: bool,
    got_request: bool,
    connected: Instant,
}

/// Connection limits, so one user can't crowd out everyone else (root and
/// the supervisor's own user always get in up to the total).
const MAX_CLIENTS: usize = 512;
const MAX_CLIENTS_PER_USER: usize = 16;
/// A connection that hasn't sent its request by then is closed.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Start,
    Stop,
    Restart,
}

/// A client waiting for services to finish starting or stopping.
pub struct Pending {
    pub client: u64,
    pub op: Op,
    /// (service, was it already in the wanted state when asked)
    pub items: Vec<(usize, bool)>,
    /// Results for names that didn't exist, sent along with the rest.
    pub early: Vec<ActionResult>,
}

impl Supervisor {
    pub fn accept(&mut self) {
        let Some(listener) = self.listener.take() else { return };
        loop {
            let stream = match listener.accept() {
                Ok((s, _)) => s,
                Err(e) if matches!(e.raw_os_error(), Some(libc::EMFILE) | Some(libc::ENFILE)) => {
                    // Out of file descriptors: free the spare one, accept and
                    // close the connection, so it doesn't stay pending and
                    // wake us up in a busy loop.
                    self.spare_fd = None;
                    if let Ok((s, _)) = listener.accept() {
                        drop(s);
                    }
                    self.spare_fd = std::fs::File::open("/dev/null").ok();
                    continue;
                }
                Err(_) => break,
            };
            let uid = peer_uid(&stream).unwrap_or(u32::MAX);
            let theirs = self.clients.values().filter(|c| c.uid == uid).count();
            // The supervisor's own user (the owner of a user supervisor) is
            // exempt like root, or it could crowd itself out of its own.
            let capped = uid != 0 && uid != common::sys::euid();
            if self.clients.len() >= MAX_CLIENTS || (capped && theirs >= MAX_CLIENTS_PER_USER) {
                continue; // dropped: too many connections already
            }
            let _ = stream.set_nonblocking(true);
            let id = self.next_client;
            self.next_client += 1;
            if self.epoll.add(stream.as_raw_fd(), Token::Client(id), ev::READ).is_err() {
                continue;
            }
            self.clients.insert(
                id,
                Client {
                    stream,
                    inbuf: Vec::new(),
                    outbuf: Vec::new(),
                    uid,
                    follow: None,
                    close_when_flushed: false,
                    want_write: false,
                    got_request: false,
                    connected: Instant::now(),
                },
            );
        }
        self.listener = Some(listener);
    }

    /// Close connections that never sent a request.
    pub fn drop_idle_clients(&mut self) {
        let idle: Vec<u64> = self
            .clients
            .iter()
            .filter(|(_, c)| !c.got_request && c.connected.elapsed() > REQUEST_TIMEOUT)
            .map(|(&id, _)| id)
            .collect();
        for id in idle {
            self.drop_client(id);
        }
    }

    /// Re-create the control socket if it couldn't be made or was deleted.
    pub fn ensure_socket(&mut self) {
        let healthy = self.listener.is_some() && self.paths.socket.exists();
        if healthy || self.shutting_down {
            return;
        }
        if self.socket_retry_at.is_some_and(|t| t > Instant::now()) {
            return;
        }
        self.socket_retry_at = Some(Instant::now() + Duration::from_secs(5));
        if let Some(old) = self.listener.take() {
            self.epoll.remove(old.as_raw_fd());
        }
        if let Ok(l) = open_socket(&self.paths) {
            if self.epoll.add(l.as_raw_fd(), Token::Listener, ev::READ).is_ok() {
                self.listener = Some(l);
                self.out.line("supervisor: control socket is back");
            }
        }
    }

    pub fn on_client(&mut self, id: u64, events: u32) {
        if events & ev::WRITE != 0 {
            self.flush(id);
        }
        if events & (ev::READ | libc::EPOLLHUP as u32 | libc::EPOLLERR as u32) == 0 {
            return;
        }
        let mut closed = false;
        let mut request = None;
        if let Some(c) = self.clients.get_mut(&id) {
            let mut buf = [0u8; 4096];
            loop {
                match c.stream.read(&mut buf) {
                    Ok(0) => {
                        closed = true;
                        break;
                    }
                    Ok(n) => c.inbuf.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => {
                        closed = true;
                        break;
                    }
                }
                if c.inbuf.len() > 1 << 20 {
                    closed = true;
                    break;
                }
            }
            if !c.got_request {
                if let Some(pos) = c.inbuf.iter().position(|&b| b == b'\n') {
                    c.got_request = true;
                    let line: Vec<u8> = c.inbuf.drain(..=pos).collect();
                    request = Some((serde_json::from_slice::<Request>(&line), c.uid));
                }
            }
        }
        if let Some((req, uid)) = request {
            match req {
                Ok(req) => self.handle(id, uid, req),
                Err(e) => self.reply(id, Response::Error { message: format!("bad request: {e}") }, true),
            }
        }
        if closed {
            self.drop_client(id);
        }
    }

    fn drop_client(&mut self, id: u64) {
        if let Some(c) = self.clients.remove(&id) {
            self.epoll.remove(c.stream.as_raw_fd());
        }
        self.pending.retain(|p| p.client != id);
    }

    /// Queue a response. `last` closes the connection once it is sent.
    pub fn reply(&mut self, id: u64, resp: Response, last: bool) {
        let Some(c) = self.clients.get_mut(&id) else { return };
        c.outbuf.extend_from_slice(&encode(&resp));
        if last {
            c.close_when_flushed = true;
        }
        self.flush(id);
    }

    fn flush(&mut self, id: u64) {
        let Some(c) = self.clients.get_mut(&id) else { return };
        while !c.outbuf.is_empty() {
            match c.stream.write(&c.outbuf) {
                Ok(n) => {
                    c.outbuf.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.drop_client(id);
                    return;
                }
            }
        }
        if c.outbuf.is_empty() && c.close_when_flushed {
            self.drop_client(id);
            return;
        }
        // A slow `logs --follow` reader shouldn't eat memory forever.
        if c.outbuf.len() > 4 << 20 {
            self.drop_client(id);
            return;
        }
        let want = !c.outbuf.is_empty();
        if want != c.want_write {
            c.want_write = want;
            let events = if want { ev::READ | ev::WRITE } else { ev::READ };
            let _ = self.epoll.modify(c.stream.as_raw_fd(), Token::Client(id), events);
        }
    }

    fn handle(&mut self, id: u64, uid: u32, req: Request) {
        if !req.read_only() && uid != 0 && uid != self.own_uid {
            let msg = match self.mode {
                common::paths::Mode::System => "permission denied: system services need root. Try again with sudo.",
                common::paths::Mode::User => "permission denied: this is another user's supervisor",
            };
            return self.reply(id, Response::Error { message: msg.into() }, true);
        }
        if self.shutting_down && matches!(req, Request::Start { .. } | Request::Restart { .. } | Request::Reload) {
            return self.reply(id, Response::Error { message: "shutting down".into() }, true);
        }
        // `svctrl enable/disable` only touch the enabled directory.
        self.enabled = self.paths.enabled().into_iter().collect();

        match req {
            Request::List => {
                let mut idx: Vec<usize> = (0..self.services.len()).filter(|&i| !self.services[i].gone()).collect();
                idx.sort_by(|&a, &b| self.services[a].name.cmp(&self.services[b].name));
                let services = idx.into_iter().map(|i| self.info(i, 0)).collect();
                self.reply(id, Response::Services { services }, true);
            }
            Request::Status { names } => {
                let mut services = Vec::new();
                for name in &names {
                    match self.ensure(name) {
                        Some(i) => services.push(self.info(i, 10)),
                        None => {
                            let message = format!("there is no service called {name}");
                            return self.reply(id, Response::Error { message }, true);
                        }
                    }
                }
                self.reply(id, Response::Services { services }, true);
            }
            Request::Start { names, wait } => self.act(id, Op::Start, names, wait),
            Request::Stop { names, wait } => self.act(id, Op::Stop, names, wait),
            Request::Restart { names, wait } => self.act(id, Op::Restart, names, wait),
            Request::Reload => {
                let errors = self.load_all();
                let n = self.services.iter().filter(|s| !s.gone()).count();
                let message = if errors == 0 {
                    format!("Reloaded {n} services.")
                } else {
                    format!(
                        "Reloaded {n} services; {errors} {} problems (see `svctrl list`).",
                        if errors == 1 { "has" } else { "have" }
                    )
                };
                self.reply(id, Response::Done { message }, true);
            }
            Request::ReloadServices { names } => {
                let results = names.into_iter().map(|n| self.reload_service(&n)).collect();
                self.reply(id, Response::Results { results }, true);
            }
            Request::Logs { name, lines, follow } => {
                let Some(i) = self.ensure(&name) else {
                    let message = format!("there is no service called {name}");
                    return self.reply(id, Response::Error { message }, true);
                };
                let lines = self.services[i].output.last(lines);
                self.reply(id, Response::Log { lines }, !follow);
                if follow {
                    if let Some(c) = self.clients.get_mut(&id) {
                        c.follow = Some(i);
                    }
                }
            }
            Request::Timeline => {
                let entries = self.timeline();
                self.reply(id, Response::Timeline { boot_unix: self.boot_unix, entries }, true);
            }
            Request::Env => {
                let vars = self.base_env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                self.reply(id, Response::Env { vars }, true);
            }
            Request::SetEnv { vars } => {
                for (k, v) in vars {
                    self.base_env.insert(k, v);
                }
                let message = "Set. Services pick it up the next time they start.".into();
                self.reply(id, Response::Done { message }, true);
            }
            Request::UnsetEnv { names } => {
                for k in names {
                    self.base_env.remove(&k);
                }
                let message = "Removed. Services pick it up the next time they start.".into();
                self.reply(id, Response::Done { message }, true);
            }
            Request::Power { action } => match self.power(action) {
                Ok(message) => self.reply(id, Response::Done { message }, true),
                Err(message) => self.reply(id, Response::Error { message }, true),
            },
        }
    }

    /// `svctrl reload <name>`: send the service its reload-signal.
    fn reload_service(&mut self, name: &str) -> ActionResult {
        let result = |ok: bool, message: String| ActionResult { name: name.to_string(), ok, message, last_lines: Vec::new() };
        let Some(i) = self.ensure(name) else { return result(false, self.missing(name)) };
        let s = &self.services[i];
        let Some(sig) = s.def.as_ref().ok().and_then(|d| d.reload_signal) else {
            return result(false, format!("it has no `reload-signal` setting; use: svctrl restart {name}"));
        };
        let Some(pid) = s.pid.filter(|_| s.state == State::Running) else {
            return result(false, "it isn't running".into());
        };
        if unsafe { libc::kill(pid, sig) } != 0 {
            return result(false, format!("couldn't signal it: {}", std::io::Error::last_os_error()));
        }
        self.services[i].output.push(format!("[supervisor] sent {} to reload", common::sys::signal_name(sig)));
        result(true, format!("asked to reload ({})", common::sys::signal_name(sig)))
    }

    fn act(&mut self, id: u64, op: Op, names: Vec<String>, wait: bool) {
        let mut items = Vec::new();
        let mut early = Vec::new();
        for name in names {
            let Some(i) = self.ensure(&name) else {
                early.push(ActionResult {
                    name: name.clone(),
                    ok: false,
                    message: self.missing(&name),
                    last_lines: Vec::new(),
                });
                continue;
            };
            let s = &self.services[i];
            let already = match op {
                Op::Start => s.state.ready() && s.target == Target::Up,
                Op::Stop => !s.state.active() && !s.has_processes(),
                Op::Restart => false,
            };
            match op {
                Op::Start => self.request_start(i),
                Op::Stop => self.request_stop(i),
                Op::Restart => self.request_restart(i),
            }
            items.push((i, already));
        }
        if !wait {
            let mut results = early;
            for (i, _) in items {
                results.push(ActionResult {
                    name: self.services[i].name.clone(),
                    ok: true,
                    message: "requested".into(),
                    last_lines: Vec::new(),
                });
            }
            return self.reply(id, Response::Results { results }, true);
        }
        self.pending.push(Pending { client: id, op, items, early });
    }

    /// Answer clients whose services have settled.
    pub fn check_pending(&mut self) {
        let mut done = Vec::new();
        for (n, p) in self.pending.iter().enumerate() {
            if p.items.iter().all(|&(i, _)| self.settled(p.op, i).is_some()) {
                done.push(n);
            }
        }
        for n in done.into_iter().rev() {
            let p = self.pending.remove(n);
            let mut results = p.early;
            for (i, already) in p.items {
                let (ok, mut message) = self.settled(p.op, i).unwrap_or((false, String::new()));
                if already && ok {
                    message = match p.op {
                        Op::Start => "already running".into(),
                        _ => "already stopped".into(),
                    };
                }
                let last_lines = if ok { Vec::new() } else { self.services[i].output.last(10) };
                results.push(ActionResult { name: self.services[i].name.clone(), ok, message, last_lines });
            }
            self.reply(p.client, Response::Results { results }, true);
        }
    }

    /// Some((ok, message)) once service i is done with the operation.
    fn settled(&self, op: Op, i: usize) -> Option<(bool, String)> {
        let s = &self.services[i];
        let reason = || s.reason.clone().unwrap_or_else(|| "failed".into());
        match op {
            Op::Start | Op::Restart => {
                if op == Op::Restart && s.restart_after_stop {
                    return None;
                }
                if s.state.ready() && s.target == Target::Up {
                    let plain = s.def.as_ref().is_ok_and(|d| d.ready == common::config::Ready::Started && d.run.is_some());
                    if plain && s.state == State::Running && s.since.elapsed() < crate::engine::GRACE {
                        return None;
                    }
                    let word = match s.state {
                        State::Done => "done",
                        State::Listening => "listening; starts on the first connection",
                        _ => "started",
                    };
                    return Some((true, word.into()));
                }
                if s.state == State::Waiting && s.restart_at.is_some() {
                    return Some((false, format!("{}; restarting", reason())));
                }
                if s.target == Target::Down && !s.state.active() && !s.has_processes() {
                    return Some((false, reason()));
                }
                None
            }
            Op::Stop => {
                if !s.state.active() && !s.has_processes() && s.state != State::Waiting {
                    Some((true, "stopped".into()))
                } else {
                    None
                }
            }
        }
    }

    pub fn send_to_followers(&mut self, i: usize, lines: &[String]) {
        let ids: Vec<u64> = self.clients.iter().filter(|(_, c)| c.follow == Some(i)).map(|(&id, _)| id).collect();
        if ids.is_empty() {
            return;
        }
        let now = common::sys::unix_now();
        let lines: Vec<LogLine> = lines.iter().map(|t| LogLine { time: now, text: t.clone() }).collect();
        for id in ids {
            self.reply(id, Response::Log { lines: lines.clone() }, false);
        }
    }
}

fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    (rc == 0).then_some(cred.uid)
}

pub fn open_socket(paths: &Paths) -> Result<UnixListener, String> {
    let sock = &paths.socket;
    if let Some(dir) = sock.parent() {
        if !dir.exists() {
            std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
            if paths.mode == Mode::User {
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            }
        }
    }
    if UnixStream::connect(sock).is_ok() {
        return Err(format!("another supervisor is already running ({})", sock.display()));
    }
    let _ = std::fs::remove_file(sock);
    let listener = UnixListener::bind(sock).map_err(|e| format!("can't listen on {}: {e}", sock.display()))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    // System: anyone may ask for status; changes are checked per request.
    let perms = if paths.mode == Mode::System { 0o666 } else { 0o600 };
    let _ = std::fs::set_permissions(sock, std::fs::Permissions::from_mode(perms));
    Ok(listener)
}
