// SPDX-License-Identifier: GPL-3.0-or-later
//! Messages between `svctrl` and `supervisor` over the control socket.
//! Each message is one line of JSON. svctrl sends one request; the supervisor
//! answers with one response (or, for `logs --follow`, a stream of them).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum Request {
    List,
    Status { names: Vec<String> },
    Start { names: Vec<String>, wait: bool },
    Stop { names: Vec<String>, wait: bool },
    Restart { names: Vec<String>, wait: bool },
    /// Re-read the service files.
    Reload,
    /// Tell running services to re-read their own configuration.
    ReloadServices { names: Vec<String> },
    Logs { name: String, lines: usize, follow: bool },
    Timeline,
    Env,
    SetEnv { vars: Vec<(String, String)> },
    UnsetEnv { names: Vec<String> },
    Power { action: Power },
}

impl Request {
    /// Requests anyone may make; the rest need root (system) or the owner (user).
    pub fn read_only(&self) -> bool {
        matches!(
            self,
            Request::List | Request::Status { .. } | Request::Logs { .. } | Request::Timeline | Request::Env
        )
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Power {
    Reboot,
    Poweroff,
    Halt,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Response {
    Error { message: String },
    Done { message: String },
    Services { services: Vec<ServiceInfo> },
    Results { results: Vec<ActionResult> },
    Log { lines: Vec<LogLine> },
    Timeline { boot_unix: i64, entries: Vec<TimelineEntry> },
    Env { vars: Vec<(String, String)> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceInfo {
    pub name: String,
    pub description: String,
    /// It has no `run`: it only starts the services it needs and wants.
    #[serde(default)]
    pub group: bool,
    /// stopped, waiting, starting, running, listening, done, stopping,
    /// failed, restarting
    pub state: String,
    pub enabled: bool,
    pub pid: Option<i32>,
    /// Seconds since the service entered its current state.
    pub since_secs: f64,
    pub restarts: u32,
    pub memory: Option<u64>,
    /// Why it failed or stopped, or what it is waiting for.
    pub reason: Option<String>,
    /// The latest STATUS= message from a notify service.
    pub status_text: Option<String>,
    pub file: Option<String>,
    /// Override files on top of `file`.
    #[serde(default)]
    pub overrides: Vec<String>,
    /// Other names it answers to.
    #[serde(default)]
    pub provides: Vec<String>,
    /// Sockets it listens on (`listen`), and whether it starts on demand.
    #[serde(default)]
    pub listen: Vec<String>,
    #[serde(default)]
    pub on_demand: bool,
    /// Dependencies with their current states.
    pub needs: Vec<(String, String)>,
    pub wants: Vec<(String, String)>,
    pub after: Vec<(String, String)>,
    /// Only filled in for `status`.
    pub last_lines: Vec<LogLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionResult {
    pub name: String,
    pub ok: bool,
    pub message: String,
    pub last_lines: Vec<LogLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogLine {
    pub time: i64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimelineEntry {
    pub name: String,
    /// Seconds after the supervisor started.
    pub started: f64,
    pub ready: Option<f64>,
    pub state: String,
}

pub fn encode<T: Serialize>(msg: &T) -> Vec<u8> {
    let mut v = serde_json::to_vec(msg).expect("message serializes");
    v.push(b'\n');
    v
}
