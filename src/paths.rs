// SPDX-License-Identifier: GPL-3.0-or-later
//! Where service files, the enabled list, the control socket and log files live.
//!
//! System mode (run as root, started by init):
//!   /etc/supervisor/*.toml           your service files (win over packaged ones)
//!   /usr/lib/supervisor/*.toml       service files shipped by packages
//!   /etc/supervisor/enabled/<name>   services started at boot
//!   /run/supervisor.sock             control socket for svctrl
//!   /var/log/supervisor/<name>.log   logs for services with log = "file"
//!
//! User mode (one per logged-in user):
//!   ~/.config/supervisor/*.toml
//!   /etc/supervisor/user/*.toml
//!   /usr/lib/supervisor/user/*.toml
//!   ~/.config/supervisor/enabled/<name>   services started at login
//!   $XDG_RUNTIME_DIR/supervisor.sock
//!   ~/.local/state/supervisor/<name>.log

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    System,
    User,
}

impl Mode {
    /// The default for the current process: system for root, user otherwise.
    pub fn default_for_me() -> Mode {
        if crate::sys::euid() == 0 {
            Mode::System
        } else {
            Mode::User
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Mode::System => "system",
            Mode::User => "user",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Paths {
    pub mode: Mode,
    /// Directories searched for service files, highest priority first.
    pub service_dirs: Vec<PathBuf>,
    pub enabled_dir: PathBuf,
    pub socket: PathBuf,
    pub log_dir: PathBuf,
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn home() -> PathBuf {
    if let Some(h) = env_dir("HOME") {
        return h;
    }
    crate::sys::lookup_user(&crate::sys::euid().to_string())
        .map(|u| PathBuf::from(u.home))
        .unwrap_or_else(|| PathBuf::from("/"))
}

impl Paths {
    pub fn new(mode: Mode) -> Paths {
        // SUPERVISOR_ROOT moves every system path under another directory.
        // It exists for tests; normal installs never set it.
        let root = env_dir("SUPERVISOR_ROOT").unwrap_or_else(|| PathBuf::from("/"));
        let r = |p: &str| root.join(p.trim_start_matches('/'));
        match mode {
            Mode::System => Paths {
                mode,
                service_dirs: vec![r("/etc/supervisor"), r("/usr/lib/supervisor")],
                enabled_dir: r("/etc/supervisor/enabled"),
                socket: r("/run/supervisor.sock"),
                log_dir: r("/var/log/supervisor"),
            },
            Mode::User => {
                let config = env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"));
                let state = env_dir("XDG_STATE_HOME").unwrap_or_else(|| home().join(".local/state"));
                let runtime = env_dir("XDG_RUNTIME_DIR").unwrap_or_else(|| {
                    let uid = crate::sys::euid();
                    let run_user = PathBuf::from(format!("/run/user/{uid}"));
                    if run_user.is_dir() {
                        run_user
                    } else {
                        PathBuf::from(format!("/tmp/supervisor-{uid}"))
                    }
                });
                let user_dir = config.join("supervisor");
                Paths {
                    mode,
                    service_dirs: vec![
                        user_dir.clone(),
                        r("/etc/supervisor/user"),
                        r("/usr/lib/supervisor/user"),
                    ],
                    enabled_dir: user_dir.join("enabled"),
                    socket: runtime.join("supervisor.sock"),
                    log_dir: state.join("supervisor"),
                }
            }
        }
    }

    /// The directory where the user's own edits go.
    pub fn edit_dir(&self) -> &Path {
        &self.service_dirs[0]
    }

    /// Override files for a service: `<name>.d/*.toml` in any service
    /// folder (and `<base>@.d/` for template instances), sorted by file
    /// name. A file in a higher-priority folder hides one with the same name
    /// in a lower one, so /etc can replace a packaged override.
    pub fn overrides(&self, name: &str) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some((base, _)) = name.split_once('@') {
            dirs.push(format!("{base}@.d"));
        }
        dirs.push(format!("{name}.d"));
        let mut out = Vec::new();
        for d in &dirs {
            let mut found: std::collections::BTreeMap<std::ffi::OsString, PathBuf> = Default::default();
            for dir in &self.service_dirs {
                let Ok(entries) = std::fs::read_dir(dir.join(d)) else { continue };
                for e in entries.flatten() {
                    let p = e.path();
                    if p.extension().and_then(|x| x.to_str()) == Some("toml") && p.is_file() {
                        found.entry(e.file_name()).or_insert(p);
                    }
                }
            }
            out.extend(found.into_values());
        }
        out
    }

    /// Find the file for a service name. Instance names like `getty@tty1`
    /// use `getty@tty1.toml` if it exists, otherwise the template `getty@.toml`.
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        if !valid_name(name) {
            return None;
        }
        for dir in &self.service_dirs {
            let p = dir.join(format!("{name}.toml"));
            if p.is_file() {
                return Some(p);
            }
        }
        if let Some((base, arg)) = name.split_once('@') {
            if !arg.is_empty() {
                for dir in &self.service_dirs {
                    let p = dir.join(format!("{base}@.toml"));
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
        None
    }

    /// Every service name that has a file (templates excluded), each with the
    /// file that wins. Sorted by name.
    pub fn all_services(&self) -> Vec<(String, PathBuf)> {
        let mut found: std::collections::BTreeMap<String, PathBuf> = Default::default();
        for dir in &self.service_dirs {
            let Ok(entries) = std::fs::read_dir(dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("toml") || !path.is_file() {
                    continue;
                }
                let Some(name) = path.file_stem().and_then(|s| s.to_str()) else { continue };
                if name.ends_with('@') || !valid_name(name) {
                    continue;
                }
                found.entry(name.to_string()).or_insert(path);
            }
        }
        found.into_iter().collect()
    }

    /// Names listed in the enabled directory, sorted.
    pub fn enabled(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.enabled_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| valid_name(n))
            .collect();
        names.sort();
        names
    }

    pub fn is_enabled(&self, name: &str) -> bool {
        self.enabled_dir.join(name).exists()
    }
}

/// Service names: letters, digits and `- _ . @`, not starting with a dot.
pub fn valid_name(name: &str) -> bool {
    // system.toml holds system-wide settings, not a service.
    name != "system"
        && !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@'))
        && name.matches('@').count() <= 1
}

/// Expand a leading `~/` to the home directory.
pub fn expand_home(s: &str) -> String {
    match s.strip_prefix("~/") {
        Some(rest) => home().join(rest).to_string_lossy().into_owned(),
        None if s == "~" => home().to_string_lossy().into_owned(),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::valid_name;

    #[test]
    fn names() {
        assert!(valid_name("pipewire"));
        assert!(valid_name("getty@tty1"));
        assert!(valid_name("network-manager.v2"));
        assert!(!valid_name(""));
        assert!(!valid_name(".hidden"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name("a@b@c"));
    }
}
