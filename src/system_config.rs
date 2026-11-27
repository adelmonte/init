// SPDX-License-Identifier: GPL-3.0-or-later
//! /etc/supervisor/system.toml: settings for the whole system, read by
//! `init` and the system supervisor. Everything in it is optional.
//!
//!   messages = "all"          what's printed on the console at boot and
//!                             shutdown: "all", "problems" or "none"
//!   shutdown-timeout = 180    seconds services get to stop at shutdown
//!   kill-timeout = 5          then seconds between SIGTERM and SIGKILL
//!   disk-timeout = 30         seconds for each disk step (sync, unmount...)
//!   hardware-watchdog = 0     seconds; ping /dev/watchdog so a hung system
//!                             reboots by itself (0 = off)
//!
//! The kernel command line can override `messages` with
//! `supervisor.messages=problems`. A plain `quiet` there means "problems",
//! unless system.toml sets `messages` itself.

use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Messages {
    /// A line for every service that starts or stops.
    All,
    /// Only failures and restarts.
    Problems,
    /// Nothing.
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SystemConfig {
    pub messages: Messages,
    pub shutdown_timeout: Duration,
    pub kill_timeout: Duration,
    pub disk_timeout: Duration,
    pub hardware_watchdog: Option<Duration>,
}

impl Default for SystemConfig {
    fn default() -> Self {
        SystemConfig {
            messages: Messages::All,
            shutdown_timeout: Duration::from_secs(180),
            kill_timeout: Duration::from_secs(5),
            disk_timeout: Duration::from_secs(30),
            hardware_watchdog: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Raw {
    messages: Option<Messages>,
    shutdown_timeout: Option<u64>,
    kill_timeout: Option<u64>,
    disk_timeout: Option<u64>,
    hardware_watchdog: Option<u64>,
}

/// Every setting system.toml can have.
pub const KEYS: &[&str] = &["messages", "shutdown-timeout", "kill-timeout", "disk-timeout", "hardware-watchdog"];

pub fn path() -> PathBuf {
    match std::env::var("SUPERVISOR_ROOT") {
        Ok(root) if !root.is_empty() => PathBuf::from(root).join("etc/supervisor/system.toml"),
        _ => PathBuf::from("/etc/supervisor/system.toml"),
    }
}

/// Parse the file's text. Used by `load` and by `svctrl check`.
pub fn parse(text: &str) -> Result<(SystemConfig, bool), String> {
    let raw: Raw = toml::from_str(text)
        .map_err(|e| crate::config::describe_toml_error(text, &e, KEYS, "the comments in system.toml"))?;
    let d = SystemConfig::default();
    let secs = |v: Option<u64>, default: Duration, key: &str| -> Result<Duration, String> {
        match v {
            Some(0) => Err(format!("`{key}` can't be 0")),
            Some(n) => Ok(Duration::from_secs(n)),
            None => Ok(default),
        }
    };
    Ok((
        SystemConfig {
            messages: raw.messages.unwrap_or(d.messages),
            shutdown_timeout: secs(raw.shutdown_timeout, d.shutdown_timeout, "shutdown-timeout")?,
            kill_timeout: secs(raw.kill_timeout, d.kill_timeout, "kill-timeout")?,
            disk_timeout: secs(raw.disk_timeout, d.disk_timeout, "disk-timeout")?,
            hardware_watchdog: match raw.hardware_watchdog {
                None | Some(0) => None,
                Some(n) if n < 2 => return Err("`hardware-watchdog` must be 2 seconds or more (0 turns it off)".into()),
                Some(n) => Some(Duration::from_secs(n)),
            },
        },
        raw.messages.is_some(),
    ))
}

/// Read system.toml and the kernel command line. A missing file gives the
/// defaults; a broken one gives the defaults plus the problem, to report.
pub fn load() -> (SystemConfig, Option<String>) {
    let (mut cfg, mut explicit, problem) = match std::fs::read_to_string(path()) {
        Err(_) => (SystemConfig::default(), false, None),
        Ok(text) => match parse(&text) {
            Ok((c, e)) => (c, e, None),
            Err(e) => (SystemConfig::default(), false, Some(format!("{}: {e}", path().display()))),
        },
    };
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    for word in cmdline.split_whitespace() {
        if let Some(v) = word.strip_prefix("supervisor.messages=") {
            if let Ok(m) = toml::from_str::<Wrap>(&format!("m = \"{v}\"")) {
                cfg.messages = m.m;
                explicit = true;
            }
        }
    }
    if !explicit && cmdline.split_whitespace().any(|w| w == "quiet") {
        cfg.messages = Messages::Problems;
    }
    (cfg, problem)
}

#[derive(Deserialize)]
struct Wrap {
    m: Messages,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_explains() {
        let (c, explicit) = parse("messages = \"problems\"\nshutdown-timeout = 30").unwrap();
        assert_eq!(c.messages, Messages::Problems);
        assert!(explicit);
        assert_eq!(c.shutdown_timeout, Duration::from_secs(30));
        assert_eq!(c.kill_timeout, Duration::from_secs(5));
        assert!(parse("mesages = \"all\"").unwrap_err().contains("did you mean `messages`"));
        assert!(parse("messages = \"some\"").unwrap_err().contains("isn't one of the choices"));
        assert!(parse("kill-timeout = 0").is_err());
    }
}
