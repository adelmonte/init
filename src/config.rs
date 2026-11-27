// SPDX-License-Identifier: GPL-3.0-or-later
//! Service files: one TOML file per service.
//!
//! ```toml
//! description = "Audio server"
//! run = "/usr/bin/pipewire"
//! needs = ["dbus"]
//! ```
//!
//! Every key is optional except `run` (a file without `run` is a service that
//! only pulls in other services through `needs` and `wants`).

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// Runs in the foreground until stopped. The normal case.
    Daemon,
    /// Runs once to completion (mounting filesystems, setting the hostname).
    Oneshot,
    /// An old-style daemon that forks into the background; needs `pidfile`.
    Forking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Restart {
    OnFailure,
    Always,
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ready {
    /// Ready as soon as the program has started.
    Started,
    /// Ready when the program sends READY=1 to $NOTIFY_SOCKET (sd_notify).
    Notify,
    /// Ready when the program writes anything to this file descriptor.
    Fd(i32),
    /// Ready when this path exists (a socket, a pid file...).
    File(PathBuf),
}

/// A socket the supervisor opens and hands to the program (`listen`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listen {
    /// A socket file: "/run/foo.sock".
    Unix(PathBuf),
    /// A Linux abstract socket: "@foo".
    Abstract(String),
    /// "631", "127.0.0.1:631", "[::1]:631", optionally "tcp:..."
    Tcp(std::net::SocketAddr),
    /// "udp:53", "udp:127.0.0.1:53"
    Udp(std::net::SocketAddr),
}

impl Listen {
    pub fn parse(text: &str) -> Option<Listen> {
        if text.starts_with('/') || text.starts_with('~') {
            return Some(Listen::Unix(PathBuf::from(crate::paths::expand_home(text))));
        }
        if let Some(name) = text.strip_prefix('@') {
            return (!name.is_empty() && name.len() < 100).then(|| Listen::Abstract(name.to_string()));
        }
        let (udp, addr) = match text.split_once(':') {
            Some(("udp", rest)) => (true, rest),
            Some(("tcp", rest)) => (false, rest),
            _ => (false, text),
        };
        let addr = match addr.parse::<u16>() {
            Ok(port) => std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port)),
            Err(_) => addr.parse().ok()?,
        };
        if addr.port() == 0 {
            return None;
        }
        Some(if udp { Listen::Udp(addr) } else { Listen::Tcp(addr) })
    }
}

impl std::fmt::Display for Listen {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Listen::Unix(p) => write!(f, "{}", p.display()),
            Listen::Abstract(n) => write!(f, "@{n}"),
            Listen::Tcp(a) if a.ip().is_unspecified() => write!(f, "port {}", a.port()),
            Listen::Tcp(a) => write!(f, "{a}"),
            Listen::Udp(a) if a.ip().is_unspecified() => write!(f, "udp port {}", a.port()),
            Listen::Udp(a) => write!(f, "udp {a}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Log {
    /// Send output to the system log (/dev/log).
    Syslog,
    /// Append output to <log dir>/<name>.log.
    File,
    /// Print output on the console.
    Console,
    /// Keep only the last lines in memory (always done anyway).
    None,
}

/// What happens when the kernel kills one of the service's processes
/// because memory ran out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutOfMemory {
    /// Stop the whole service (then the restart policy applies), so it
    /// isn't left half-working with one process missing.
    Stop,
    /// Leave the rest running.
    Continue,
}

#[derive(Deserialize, Clone)]
#[serde(untagged)]
enum Size {
    Bytes(u64),
    Text(String),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CommandSpec {
    Line(String),
    Words(Vec<String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawService {
    description: Option<String>,
    #[serde(rename = "type")]
    kind: Option<Kind>,
    run: Option<CommandSpec>,
    stop: Option<CommandSpec>,
    pidfile: Option<String>,
    #[serde(default)]
    needs: Vec<String>,
    #[serde(default)]
    wants: Vec<String>,
    #[serde(default)]
    after: Vec<String>,
    restart: Option<Restart>,
    restart_delay: Option<f64>,
    restart_limit: Option<u32>,
    ready: Option<String>,
    start_timeout: Option<f64>,
    stop_timeout: Option<f64>,
    stop_signal: Option<String>,
    user: Option<String>,
    group: Option<String>,
    working_dir: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    env_file: Option<String>,
    log: Option<Log>,
    max_open_files: Option<u64>,
    max_processes: Option<u64>,
    nice: Option<i32>,
    login_line: Option<String>,
    console: Option<bool>,
    stop_children: Option<bool>,
    #[serde(default)]
    provides: Vec<String>,
    #[serde(default)]
    give_up_codes: Vec<i32>,
    restart_delay_max: Option<f64>,
    watchdog: Option<f64>,
    reload_signal: Option<String>,
    memory_max: Option<Size>,
    cpu_weight: Option<u64>,
    out_of_memory: Option<OutOfMemory>,
    #[serde(default)]
    listen: Vec<String>,
    on_demand: Option<bool>,
    listen_mode: Option<String>,
    listen_group: Option<String>,
}

/// A parsed, checked service file.
#[derive(Debug, Clone, PartialEq)]
pub struct Service {
    pub name: String,
    pub file: PathBuf,
    pub description: String,
    pub kind: Kind,
    /// None for a service that only groups other services.
    pub run: Option<Vec<String>>,
    pub stop: Option<Vec<String>>,
    pub pidfile: Option<PathBuf>,
    pub needs: Vec<String>,
    pub wants: Vec<String>,
    pub after: Vec<String>,
    pub restart: Restart,
    pub restart_delay: Duration,
    /// Give up after this many automatic restarts within one minute.
    pub restart_limit: u32,
    pub ready: Ready,
    /// None means wait forever.
    pub start_timeout: Option<Duration>,
    pub stop_timeout: Duration,
    pub stop_signal: i32,
    pub user: Option<String>,
    pub group: Option<String>,
    pub working_dir: Option<String>,
    pub env: Vec<(String, String)>,
    pub env_file: Option<String>,
    pub log: Log,
    /// Resource limits (RLIMIT_NOFILE, RLIMIT_NPROC) and priority.
    pub max_open_files: Option<u64>,
    pub max_processes: Option<u64>,
    pub nice: Option<i32>,
    /// A terminal line like "tty1": the supervisor clears its login record
    /// when the process ends (for gettys).
    pub login_line: Option<String>,
    /// Run on the console (keyboard and screen) instead of capturing output,
    /// for things that ask questions: passwords, repair prompts.
    pub console: bool,
    /// When stopping, also stop every process the service started (the
    /// default). False for sshd, so logged-in sessions survive a restart.
    pub stop_children: bool,
    /// Other names this service answers to ("network" for NetworkManager).
    pub provides: Vec<String>,
    /// Exit codes that mean "don't restart me" (a broken config file).
    pub give_up_codes: Vec<i32>,
    /// Restart delays double after each crash, up to this.
    pub restart_delay_max: Duration,
    /// The program must send WATCHDOG=1 at least this often, or it's
    /// considered hung and restarted.
    pub watchdog: Option<Duration>,
    /// Signal for `svctrl reload <name>`.
    pub reload_signal: Option<i32>,
    /// Limits for the whole service (cgroup memory.max and cpu.weight).
    pub memory_max: Option<u64>,
    pub cpu_weight: Option<u64>,
    pub out_of_memory: OutOfMemory,
    /// Sockets opened by the supervisor and passed to the program
    /// (LISTEN_FDS, as systemd does). They stay open across restarts.
    pub listen: Vec<Listen>,
    /// Start the program only when the first connection arrives.
    pub on_demand: bool,
    /// Permissions and group of `listen` socket files.
    pub listen_mode: u32,
    pub listen_group: Option<String>,
    /// Override files merged on top of the main file, in order.
    pub overrides: Vec<PathBuf>,
}

/// Read and check the service file for `name`, found at `file`.
/// For instances (`getty@tty1`) every `{arg}` in a template file is replaced
/// with the part after the `@`.
pub fn load(name: &str, file: &Path) -> Result<Service, String> {
    load_with(name, file, &[])
}

/// Like `load`, with override files (`<name>.d/*.toml`) on top: each
/// setting in an override replaces the same setting from the main file.
pub fn load_with(name: &str, file: &Path, overrides: &[PathBuf]) -> Result<Service, String> {
    let read = |f: &Path| std::fs::read_to_string(f).map_err(|e| format!("can't read {}: {e}", f.display()));
    let text = read(file)?;
    if overrides.is_empty() {
        return parse(name, file, &text);
    }
    let is_template = file.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.ends_with('@'));
    let mut table = check_text(name, is_template, &text)?;
    for o in overrides {
        let t = check_text(name, true, &read(o)?).map_err(|e| format!("{}: {e}", o.display()))?;
        table.extend(t);
    }
    let raw: RawService = toml::Value::Table(table).try_into().map_err(|e: toml::de::Error| e.message().to_string())?;
    let mut svc = build(name, file, raw)?;
    svc.overrides = overrides.to_vec();
    Ok(svc)
}

/// Fill in `{arg}` for template instances.
fn fill_arg(name: &str, is_template: bool, text: &str) -> String {
    match name.split_once('@') {
        Some((_, arg)) if is_template => text.replace("{arg}", arg),
        _ => text.to_string(),
    }
}

/// Check one file's text on its own (for line numbers in errors) and
/// return it as a table, for merging.
fn check_text(name: &str, is_template: bool, text: &str) -> Result<toml::Table, String> {
    let text = fill_arg(name, is_template, text);
    toml::from_str::<RawService>(&text).map_err(|e| describe_toml_error(&text, &e, KEYS, "svctrl help service-file"))?;
    toml::from_str::<toml::Table>(&text).map_err(|e| e.message().to_string())
}

pub fn parse(name: &str, file: &Path, text: &str) -> Result<Service, String> {
    let is_template = file
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.ends_with('@'));
    let text = fill_arg(name, is_template, text);
    let raw: RawService = toml::from_str(&text).map_err(|e| describe_toml_error(&text, &e, KEYS, "svctrl help service-file"))?;
    build(name, file, raw)
}

fn build(name: &str, file: &Path, raw: RawService) -> Result<Service, String> {

    let fail = |msg: String| Err(msg);

    let kind = raw.kind.unwrap_or(Kind::Daemon);
    let command = |spec: Option<CommandSpec>, key: &str| -> Result<Option<Vec<String>>, String> {
        let words = match spec {
            None => return Ok(None),
            Some(CommandSpec::Line(l)) => {
                crate::cmdline::split(&l).map_err(|e| format!("in `{key}`: {e}"))?
            }
            Some(CommandSpec::Words(w)) => w,
        };
        if words.is_empty() || words[0].is_empty() {
            return Err(format!("`{key}` is empty"));
        }
        Ok(Some(words.into_iter().map(|w| crate::paths::expand_home(&w)).collect()))
    };
    let run = command(raw.run, "run")?;
    let stop = command(raw.stop, "stop")?;

    if run.is_none() && kind != Kind::Daemon {
        return fail(format!("`type = \"{}\"` needs a `run` command", kind_word(kind)));
    }
    if run.is_none() && stop.is_some() {
        return fail("`stop` is set but there is no `run` command".into());
    }
    if kind == Kind::Forking && raw.pidfile.is_none() {
        return fail("`type = \"forking\"` needs `pidfile` so the supervisor can find the daemon".into());
    }
    if kind != Kind::Forking && raw.pidfile.is_some() {
        return fail("`pidfile` only makes sense with `type = \"forking\"`".into());
    }

    let ready = match raw.ready.as_deref() {
        None | Some("started") => Ready::Started,
        Some("notify") => Ready::Notify,
        Some(r) if r.starts_with("fd:") => match r[3..].parse::<i32>() {
            Ok(n) if (3..=15).contains(&n) => Ready::Fd(n),
            _ => return fail(format!("`ready = \"{r}\"`: the fd number must be from 3 to 15")),
        },
        Some(r) if r.starts_with("file:") && r.len() > 5 => Ready::File(PathBuf::from(crate::paths::expand_home(&r[5..]))),
        Some(r) => {
            return fail(format!(
                "`ready = \"{r}\"` is not understood. Use \"started\", \"notify\", \"fd:3\" or \"file:/some/path\""
            ))
        }
    };
    if ready != Ready::Started && kind != Kind::Daemon {
        return fail("`ready` only applies to `type = \"daemon\"` services".into());
    }
    if ready != Ready::Started && run.is_none() {
        return fail("`ready` is set but there is no `run` command".into());
    }

    let secs = |v: Option<f64>, key: &str, default: f64| -> Result<f64, String> {
        let v = v.unwrap_or(default);
        if !(0.0..=86400.0 * 7.0).contains(&v) || v.is_nan() {
            Err(format!("`{key}` must be a number of seconds, 0 or more"))
        } else {
            Ok(v)
        }
    };
    // Console services may wait on a person typing; no timeout by default.
    let default_start = match (raw.console.unwrap_or(false), kind) {
        (true, _) => 0.0,
        (false, Kind::Oneshot) => 300.0,
        _ => 60.0,
    };
    let start_timeout = secs(raw.start_timeout, "start-timeout", default_start)?;
    let stop_timeout = secs(raw.stop_timeout, "stop-timeout", 10.0)?;
    let restart_delay = secs(raw.restart_delay, "restart-delay", 1.0)?;

    let stop_signal = match raw.stop_signal.as_deref() {
        None => libc::SIGTERM,
        Some(s) => match crate::sys::parse_signal(s) {
            Some(n) => n,
            None => return fail(format!("`stop-signal = \"{s}\"` is not a signal name like \"TERM\" or \"INT\"")),
        },
    };

    for (key, list) in [("needs", &raw.needs), ("wants", &raw.wants), ("after", &raw.after)] {
        for dep in list {
            if !crate::paths::valid_name(dep) {
                return fail(format!("`{key}` has \"{dep}\", which is not a valid service name"));
            }
            if dep == name {
                return fail(format!("`{key}` lists the service itself"));
            }
        }
    }

    if let Some(n) = raw.nice {
        if !(-20..=19).contains(&n) {
            return fail("`nice` must be between -20 (highest priority) and 19 (lowest)".into());
        }
    }
    if raw.login_line.as_deref().is_some_and(|l| l.is_empty() || l.len() > 31) {
        return fail("`login-line` should be a terminal name like \"tty1\"".into());
    }

    for key in raw.env.keys() {
        if key.is_empty() || key.contains('=') || key.contains('\0') {
            return fail(format!("`env` has an invalid variable name \"{key}\""));
        }
    }

    for p in &raw.provides {
        if !crate::paths::valid_name(p) || p.contains('@') {
            return fail(format!("`provides` has \"{p}\", which is not a valid service name"));
        }
        if p == name {
            return fail("`provides` lists the service's own name".into());
        }
    }
    let restart_delay_max = secs(raw.restart_delay_max, "restart-delay-max", 30.0)?.max(restart_delay);
    let watchdog = secs(raw.watchdog, "watchdog", 0.0)?;
    if watchdog > 0.0 && (kind != Kind::Daemon || run.is_none()) {
        return fail("`watchdog` only applies to `type = \"daemon\"` services".into());
    }
    let reload_signal = match raw.reload_signal.as_deref() {
        None => None,
        Some(s) => match crate::sys::parse_signal(s) {
            Some(n) => Some(n),
            None => return fail(format!("`reload-signal = \"{s}\"` is not a signal name like \"HUP\"")),
        },
    };
    let memory_max = match raw.memory_max.clone() {
        None => None,
        Some(Size::Bytes(b)) => Some(b),
        Some(Size::Text(t)) => match parse_size(&t) {
            Some(b) => Some(b),
            None => return fail(format!("`memory-max = \"{t}\"`: use a size like \"512M\" or \"2G\"")),
        },
    };
    if raw.cpu_weight.is_some_and(|w| !(1..=10000).contains(&w)) {
        return fail("`cpu-weight` must be from 1 to 10000 (100 is normal)".into());
    }

    let mut listen = Vec::new();
    for l in dedup(raw.listen) {
        match Listen::parse(&l) {
            Some(a) => listen.push(a),
            None => {
                return fail(format!(
                    "`listen` has \"{l}\": use a socket path (\"/run/x.sock\"), a port (\"631\", \"127.0.0.1:631\") or \"udp:53\""
                ))
            }
        }
    }
    if !listen.is_empty() && (kind != Kind::Daemon || run.is_none()) {
        return fail("`listen` only applies to `type = \"daemon\"` services with a `run` command".into());
    }
    if listen.len() > 16 {
        return fail("`listen` can have at most 16 sockets".into());
    }
    if let Ready::Fd(n) = ready {
        if !listen.is_empty() && n < 3 + listen.len() as i32 {
            return fail(format!(
                "`ready = \"fd:{n}\"` clashes with the `listen` sockets, which take fds 3 to {}",
                2 + listen.len()
            ));
        }
    }
    let on_demand = raw.on_demand.unwrap_or(false);
    if on_demand && listen.is_empty() {
        return fail("`on-demand` needs `listen`: it starts the program when one of those sockets gets a connection".into());
    }
    let listen_mode = match raw.listen_mode.as_deref() {
        None => 0o666,
        Some(m) => match u32::from_str_radix(m, 8) {
            Ok(v) if v <= 0o777 => v,
            _ => return fail(format!("`listen-mode = \"{m}\"`: use octal permissions like \"0660\"")),
        },
    };
    if (raw.listen_mode.is_some() || raw.listen_group.is_some()) && !listen.iter().any(|l| matches!(l, Listen::Unix(_))) {
        return fail("`listen-mode` and `listen-group` only apply to socket files in `listen`".into());
    }

    let default_restart = if kind == Kind::Oneshot || run.is_none() {
        Restart::Never
    } else {
        Restart::OnFailure
    };

    Ok(Service {
        name: name.to_string(),
        file: file.to_path_buf(),
        description: raw.description.unwrap_or_default(),
        kind,
        run,
        stop,
        pidfile: raw.pidfile.map(|p| PathBuf::from(crate::paths::expand_home(&p))),
        needs: dedup(raw.needs),
        wants: dedup(raw.wants),
        after: dedup(raw.after),
        restart: raw.restart.unwrap_or(default_restart),
        restart_delay: Duration::from_secs_f64(restart_delay),
        restart_limit: raw.restart_limit.unwrap_or(5),
        ready,
        start_timeout: (start_timeout > 0.0).then(|| Duration::from_secs_f64(start_timeout)),
        stop_timeout: Duration::from_secs_f64(stop_timeout),
        stop_signal,
        user: raw.user,
        group: raw.group,
        working_dir: raw.working_dir.map(|d| crate::paths::expand_home(&d)),
        env: raw.env.into_iter().collect(),
        env_file: raw.env_file.map(|f| crate::paths::expand_home(&f)),
        log: raw.log.unwrap_or(Log::Syslog),
        max_open_files: raw.max_open_files,
        max_processes: raw.max_processes,
        nice: raw.nice,
        login_line: raw.login_line.map(|l| l.trim_start_matches("/dev/").to_string()),
        console: raw.console.unwrap_or(false),
        stop_children: raw.stop_children.unwrap_or(true),
        provides: dedup(raw.provides),
        give_up_codes: raw.give_up_codes,
        restart_delay_max: Duration::from_secs_f64(restart_delay_max),
        watchdog: (watchdog > 0.0).then(|| Duration::from_secs_f64(watchdog)),
        reload_signal,
        memory_max,
        cpu_weight: raw.cpu_weight,
        out_of_memory: raw.out_of_memory.unwrap_or(OutOfMemory::Stop),
        listen,
        on_demand,
        listen_mode,
        listen_group: raw.listen_group,
        overrides: Vec::new(),
    })
}

/// Every setting a service file can have.
pub const KEYS: &[&str] = &[
    "description", "type", "run", "stop", "pidfile", "needs", "wants", "after", "restart",
    "restart-delay", "restart-limit", "ready", "start-timeout", "stop-timeout", "stop-signal",
    "user", "group", "working-dir", "env", "env-file", "log", "max-open-files", "max-processes",
    "nice", "login-line", "console", "stop-children", "provides", "give-up-codes",
    "restart-delay-max", "watchdog", "reload-signal", "memory-max", "cpu-weight", "out-of-memory",
    "listen", "on-demand", "listen-mode", "listen-group",
];

/// "512M" -> bytes. K, M, G, T are powers of 1024; a plain number is bytes.
fn parse_size(t: &str) -> Option<u64> {
    let t = t.trim();
    let (num, mult) = match t.chars().last()?.to_ascii_uppercase() {
        'K' => (&t[..t.len() - 1], 1u64 << 10),
        'M' => (&t[..t.len() - 1], 1 << 20),
        'G' => (&t[..t.len() - 1], 1 << 30),
        'T' => (&t[..t.len() - 1], 1 << 40),
        _ => (t, 1),
    };
    let n: f64 = num.trim().parse().ok()?;
    (n > 0.0).then_some((n * mult as f64) as u64)
}

/// Turn a TOML error into one short line: "line 2: unknown setting `nedds` (did you mean `needs`?)".
pub(crate) fn describe_toml_error(text: &str, e: &toml::de::Error, keys: &[&str], help: &str) -> String {
    let line = e.span().map(|s| text[..s.start.min(text.len())].matches('\n').count() + 1);
    let msg = e.message().trim();
    let msg = if let Some(rest) = msg.strip_prefix("unknown field `") {
        let key = rest.split('`').next().unwrap_or("");
        let close = keys.iter().min_by_key(|k| distance(k, key)).filter(|k| distance(k, key) <= 2);
        match close {
            Some(k) => format!("unknown setting `{key}` (did you mean `{k}`?)"),
            None => format!("unknown setting `{key}` (see `{help}`)"),
        }
    } else if msg.contains("untagged enum CommandSpec") {
        "a command must be a string like \"prog arg\" or a list like [\"prog\", \"arg\"]".to_string()
    } else if let Some(rest) = msg.strip_prefix("unknown variant `") {
        let (val, expected) = rest.split_once("`, expected ").unwrap_or((rest, ""));
        let val = val.trim_end_matches('`');
        format!("\"{val}\" isn't one of the choices: {}", expected.replace('`', "\""))
    } else {
        msg.lines().next().unwrap_or(msg).to_string()
    };
    match line {
        Some(n) => format!("line {n}: {msg}"),
        None => msg,
    }
}

/// Edit distance, for "did you mean" suggestions.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = if ca == *cb { 0 } else { 1 };
            cur.push((prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

fn dedup(mut v: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    v.retain(|x| seen.insert(x.clone()));
    v
}

pub fn kind_word(kind: Kind) -> &'static str {
    match kind {
        Kind::Daemon => "daemon",
        Kind::Oneshot => "oneshot",
        Kind::Forking => "forking",
    }
}

/// Read a KEY=VALUE file. Blank lines and lines starting with # are skipped,
/// an optional `export ` prefix is allowed, and values may be quoted.
pub fn read_env_file(path: &str) -> Result<Vec<(String, String)>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("can't read env-file {path}: {e}"))?;
    let mut vars = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            return Err(format!("{path} line {}: expected KEY=VALUE", i + 1));
        };
        let v = v.trim();
        let v = if v.len() >= 2 && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\''))) {
            &v[1..v.len() - 1]
        } else {
            v
        };
        vars.push((k.trim().to_string(), v.to_string()));
    }
    Ok(vars)
}

/// The text `svctrl edit` puts in a brand-new service file.
pub fn template(name: &str) -> String {
    format!(
        r#"# Service file for "{name}". Lines starting with # are comments.
# Full reference: `svctrl help service-file`

description = ""

# The program to run. It should stay in the foreground rather than fork
# into the background (most daemons have a flag for this, like -f or -n).
run = ""

# Services that must be up first. If one of them fails, this one won't start.
# needs = ["dbus"]

# Services to start first, but this one starts even if they fail.
# wants = []

# What to do when the program exits on its own:
# "on-failure" (the default), "always" or "never".
# restart = "on-failure"
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(text: &str) -> Result<Service, String> {
        parse("test", Path::new("/etc/supervisor/test.toml"), text)
    }

    #[test]
    fn minimal() {
        let s = p(r#"run = "/usr/bin/pipewire -v""#).unwrap();
        assert_eq!(s.run.unwrap(), ["/usr/bin/pipewire", "-v"]);
        assert_eq!(s.kind, Kind::Daemon);
        assert_eq!(s.restart, Restart::OnFailure);
        assert_eq!(s.ready, Ready::Started);
        assert_eq!(s.log, Log::Syslog);
    }

    #[test]
    fn full() {
        let s = p(r#"
            description = "x"
            run = ["/bin/x", "a b"]
            needs = ["dbus", "dbus"]
            wants = ["net"]
            after = ["udev"]
            restart = "always"
            ready = "fd:3"
            stop-signal = "INT"
            env = { A = "1" }
        "#)
        .unwrap();
        assert_eq!(s.run.unwrap(), ["/bin/x", "a b"]);
        assert_eq!(s.needs, ["dbus"]);
        assert_eq!(s.ready, Ready::Fd(3));
        assert_eq!(s.stop_signal, libc::SIGINT);
        assert_eq!(s.restart, Restart::Always);
    }

    #[test]
    fn typo_is_reported_with_line() {
        let e = p("run = \"/bin/x\"\nnedds = [\"a\"]\n").unwrap_err();
        assert_eq!(e, "line 2: unknown setting `nedds` (did you mean `needs`?)");
        let e = p("run = \"/bin/x\"\nrestart = \"sometimes\"").unwrap_err();
        assert!(e.starts_with("line 2: \"sometimes\" isn't one of the choices"), "{e}");
    }

    #[test]
    fn group_service() {
        let s = p(r#"needs = ["a", "b"]"#).unwrap();
        assert!(s.run.is_none());
        assert_eq!(s.restart, Restart::Never);
    }

    #[test]
    fn oneshot_defaults() {
        let s = p("type = \"oneshot\"\nrun = \"/bin/true\"").unwrap();
        assert_eq!(s.restart, Restart::Never);
        assert_eq!(s.start_timeout, Some(Duration::from_secs(300)));
        let s = p("type = \"oneshot\"\nconsole = true\nrun = \"/bin/true\"").unwrap();
        assert_eq!(s.start_timeout, None);
    }

    #[test]
    fn rejects() {
        assert!(p("type = \"forking\"\nrun = \"/bin/x\"").is_err());
        assert!(p("run = \"/bin/x\"\nready = \"soon\"").is_err());
        assert!(p("run = \"/bin/x\"\nready = \"fd:1\"").is_err());
        assert!(p("run = \"\"").is_err());
        assert!(p("run = \"/bin/x\"\nneeds = [\"test\"]").is_err());
        assert!(p("run = \"/bin/x\"\nstop-signal = \"NOPE\"").is_err());
    }

    #[test]
    fn listen() {
        let s = p("run = \"/bin/x\"\nlisten = [\"/run/x.sock\", \"@x\", \"631\", \"127.0.0.1:80\", \"udp:53\"]\non-demand = true").unwrap();
        assert_eq!(s.listen.len(), 5);
        assert_eq!(s.listen[0], Listen::Unix("/run/x.sock".into()));
        assert_eq!(s.listen[2].to_string(), "port 631");
        assert!(matches!(s.listen[4], Listen::Udp(a) if a.port() == 53));
        assert!(s.on_demand);
        assert_eq!(s.listen_mode, 0o666);
        assert!(p("run = \"/bin/x\"\nlisten = [\"nope\"]").is_err());
        assert!(p("run = \"/bin/x\"\nlisten = [\"0\"]").is_err());
        assert!(p("run = \"/bin/x\"\non-demand = true").is_err());
        assert!(p("type = \"oneshot\"\nrun = \"/bin/x\"\nlisten = [\"80\"]").is_err());
        assert!(p("run = \"/bin/x\"\nlisten = [\"80\", \"81\"]\nready = \"fd:4\"").is_err());
        assert!(p("run = \"/bin/x\"\nlisten = [\"80\"]\nlisten-mode = \"0600\"").is_err());
        assert_eq!(p("run = \"/bin/x\"\nlisten = [\"/x\"]\nlisten-mode = \"0660\"").unwrap().listen_mode, 0o660);
    }

    #[test]
    fn template_instance() {
        let s = parse("getty@tty3", Path::new("/etc/supervisor/getty@.toml"), r#"run = "agetty {arg} linux""#).unwrap();
        assert_eq!(s.run.unwrap(), ["agetty", "tty3", "linux"]);
    }

    /// Feed thousands of mangled versions of the example files to the
    /// parser. It may reject them, but must never crash: a crash in the
    /// supervisor restarts every service.
    #[test]
    fn mangled_files_never_crash_the_parser() {
        let mut samples = Vec::new();
        for dir in ["examples/system", "examples/user", "test/vm/services"] {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                samples.push(std::fs::read(e.path()).unwrap());
            }
        }
        samples.push(b"run = \"x\"\nmemory-max = \"9999999T\"\nrestart-delay = 1e308\nready = \"fd:\"".to_vec());
        let mut seed: u64 = 0x9E3779B97F4A7C15;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let junk: &[&[u8]] = &[b"=", b"\"", b"'''", b"[", b"]", b"{arg}", b"\n", b"-1", b"1e400", b"\\u0000", b"@", b"\xff"];
        for round in 0..20_000 {
            let mut text = samples[round % samples.len()].clone();
            for _ in 0..(1 + next() % 4) {
                let pos = (next() as usize) % (text.len() + 1);
                match next() % 3 {
                    0 if !text.is_empty() => {
                        let end = (pos + (next() as usize % 8)).min(text.len());
                        text.drain(pos.min(end)..end);
                    }
                    1 => {
                        let j = junk[(next() as usize) % junk.len()];
                        text.splice(pos..pos, j.iter().copied());
                    }
                    _ => {
                        if pos < text.len() {
                            text[pos] = next() as u8;
                        }
                    }
                }
            }
            let text = String::from_utf8_lossy(&text);
            let _ = parse("getty@tty1", Path::new("getty@.toml"), &text);
            let _ = parse("svc", Path::new("svc.toml"), &text);
        }
    }
}
