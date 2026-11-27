// SPDX-License-Identifier: GPL-3.0-or-later
//! Help texts, and printing them to fit the terminal.

use common::format::{Color, Paint};
use std::io::Write;

/// Where descriptions start in the help texts.
const COLUMN: usize = 29;

/// Print a help text: headings and names highlighted, descriptions
/// re-wrapped to the terminal (up to 100 columns), and through a pager when
/// it's longer than the screen.
pub fn show(text: &str, paint: Paint) {
    let (cols, rows) = term_size();
    let out = render(text, paint, cols.clamp(60, 100));
    if paint.enabled && rows > 0 && out.lines().count() >= rows && page(&out) {
        return;
    }
    print!("{out}");
}

fn term_size() -> (usize, usize) {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 {
        (ws.ws_col as usize, ws.ws_row as usize)
    } else {
        (80, 0)
    }
}

/// Send it through $PAGER (or less). False if no pager could run.
fn page(text: &str) -> bool {
    let pager = std::env::var("PAGER").ok().filter(|p| !p.trim().is_empty()).unwrap_or_else(|| "less".into());
    let mut words = pager.split_whitespace();
    let Some(program) = words.next() else { return false };
    let mut cmd = std::process::Command::new(program);
    cmd.args(words).stdin(std::process::Stdio::piped());
    if std::env::var_os("LESS").is_none() {
        // Quit if it fits after all, keep colors, leave the text on screen.
        cmd.env("LESS", "FRX");
    }
    let Ok(mut child) = cmd.spawn() else { return false };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    let _ = child.wait();
    true
}

/// One line of a help text, sorted out for re-wrapping.
enum Line<'a> {
    /// `  name ...   description`; the description may continue below.
    Entry(&'a str, String),
    Other(&'a str),
}

fn render(text: &str, paint: Paint, width: usize) -> String {
    let mut lines: Vec<Line> = Vec::new();
    for line in text.lines() {
        let indent = line.len() - line.trim_start().len();
        let continues = indent == COLUMN && !line.trim_start().starts_with('"');
        if continues {
            if let Some(Line::Entry(_, desc)) = lines.last_mut() {
                desc.push(' ');
                desc.push_str(line.trim_start());
                continue;
            }
        }
        let is_entry = indent == 2
            && line.len() > COLUMN
            && line.is_char_boundary(COLUMN)
            && line[COLUMN - 2..COLUMN] == *"  "
            && !line[COLUMN..].starts_with(' ');
        if is_entry {
            lines.push(Line::Entry(line[..COLUMN].trim_end(), line[COLUMN..].to_string()));
        } else {
            lines.push(Line::Other(line));
        }
    }

    let mut out = String::new();
    for (n, line) in lines.iter().enumerate() {
        match line {
            Line::Entry(name, desc) => {
                let name = name.trim_start();
                let shown = match name.split_once(" = ") {
                    Some((key, value)) => format!("{} = {value}", paint.paint(Color::Cyan, key)),
                    None => paint.paint(Color::Cyan, name),
                };
                let pad = " ".repeat(COLUMN - 2 - name.chars().count());
                // Text lined up by hand (two spaces inside) stays as written.
                let parts = if desc.contains("  ") { vec![desc.clone()] } else { wrap(desc, width - COLUMN) };
                for (k, part) in parts.iter().enumerate() {
                    if k == 0 {
                        out.push_str(&format!("  {shown}{pad}{part}\n"));
                    } else {
                        out.push_str(&format!("{}{part}\n", " ".repeat(COLUMN)));
                    }
                }
            }
            Line::Other(text) => {
                out.push_str(&heading(text, paint, n == 0));
                out.push('\n');
            }
        }
    }
    out
}

/// Bold the title, section headings ("Dependencies:") and labels
/// ("Usage:"); leave everything else as it is.
fn heading(line: &str, paint: Paint, first: bool) -> String {
    if first {
        return paint.paint(Color::Bold, line);
    }
    if line.is_empty() || line.starts_with(' ') {
        return line.to_string();
    }
    match line.split_once(':') {
        Some((label, rest)) if label.split_whitespace().count() <= 3 => {
            format!("{}{rest}", paint.paint(Color::Bold, &format!("{label}:")))
        }
        _ => line.to_string(),
    }
}

/// Words, but text in quotes or brackets (`"sh -c '...'"`, `["a", "b"]`)
/// and `name = value` stay one piece, so examples aren't split across lines.
fn pieces(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut open = false;
    for word in text.split_whitespace() {
        match out.last_mut() {
            Some(last) if open || word == "=" => {
                last.push(' ');
                last.push_str(word);
            }
            _ => out.push(word.to_string()),
        }
        let last = out.last().unwrap();
        let quotes = last.matches('"').count() % 2 == 1;
        let brackets = last.matches(['[', '{']).count() > last.matches([']', '}']).count();
        open = quotes || brackets || word == "=";
    }
    out
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in pieces(text) {
        let word = word.as_str();
        let last = lines.last_mut().unwrap();
        if !last.is_empty() && last.chars().count() + 1 + word.chars().count() > width {
            lines.push(word.to_string());
        } else {
            if !last.is_empty() {
                last.push(' ');
            }
            last.push_str(word);
        }
    }
    lines
}

pub const MAIN: &str = "\
svctrl - control services

Usage: svctrl [--user | --system] <command> [names...]

Looking at services:
  svctrl                     list all services (same as `svctrl list`); as a
                             normal user, the system's and then yours
  svctrl status <name>...    details, dependencies and recent output
  svctrl logs <name>         recent output   (-n 100 for more, -f to follow)
  svctrl timeline            when each service started and how long it took

Changing what runs:
  svctrl start <name>...     start (and wait until ready; --no-wait to skip)
  svctrl stop <name>...      stop, along with services that need it
  svctrl restart <name>...   stop and start again
  svctrl enable <name>...    start at boot (or login); --now to start it too
  svctrl disable <name>...   don't start at boot (or login); --now to stop it

Service files:
  svctrl edit <name>         change a service (an override file for packaged
                             ones; --full copies the whole file), then check
  svctrl check [name|file]   check service files for mistakes
  svctrl reload              re-read service files after editing them
  svctrl reload <name>...    ask running services to re-read their own
                             configuration (needs `reload-signal`)

Environment for services:
  svctrl env                 show it
  svctrl set-env KEY=value   add or change variables
  svctrl unset-env KEY       remove variables

Power (system, as root):
  svctrl reboot | poweroff | halt

Used by service files:
  svctrl login-records boot|shutdown   write the records `who` and `last` read

Which supervisor:
  As root, svctrl talks to the system supervisor; as a normal user, to your
  user supervisor. --system and --user pick one explicitly. A normal user can
  look at system services without sudo; changing them needs sudo.

More:
  svctrl help service-file   every setting a service file can have
  /etc/supervisor/system.toml  system-wide settings: console messages at
                             boot (all, problems, none) and shutdown timeouts
";

pub const SERVICE_FILE: &str = r#"Service files

One TOML file per service, named <name>.toml:
  system:  /etc/supervisor/       (yours; wins over packaged files)
           /usr/lib/supervisor/   (shipped by packages)
  user:    ~/.config/supervisor/
           /etc/supervisor/user/, /usr/lib/supervisor/user/

Example:

  description = "Audio server"
  run = "/usr/bin/pipewire"
  needs = ["dbus"]

Settings (all optional except `run`):

  description = "..."        shown in `svctrl list`
  run = "program args"       what to run. Split like a shell would (quotes
                             work) but no shell features; for those use
                             run = "sh -c '...'". Can also be a list:
                             run = ["program", "arg one"]
  type = "daemon"            "daemon"  keeps running (the default)
                             "oneshot" runs to completion (mount, fsck...)
                             "forking" an old daemon that backgrounds itself;
                                       needs `pidfile`
  pidfile = "/run/x.pid"     where a forking daemon writes its pid

Dependencies:
  needs = ["a", "b"]         start these first and wait until they're ready.
                             If one fails or is stopped, this one stops too.
  wants = ["c"]              start these first and wait for them, but start
                             anyway if they fail.
  after = ["d"]              don't start these, but if they're starting
                             anyway, wait for them first.

Readiness (daemons only): when dependents may start.
  ready = "started"          as soon as it's running (the default)
  ready = "notify"           when it sends READY=1 (sd_notify protocol)
  ready = "fd:3"             when it writes anything to file descriptor 3
                             (3 to 15)
  ready = "file:/run/x.sock" when this path exists
  start-timeout = 60         seconds to wait for ready (0 = forever).
                             Oneshots get 300, console services forever.
                             A notify service can ask for more time with
                             EXTEND_TIMEOUT_USEC.
  watchdog = 30              the program must send WATCHDOG=1 (sd_notify)
                             at least this often, or it's considered hung
                             and restarted. It gets $WATCHDOG_USEC.

Sockets (daemons only): the supervisor opens them and passes them to the
program as fds 3, 4, ... (systemd's LISTEN_FDS; the program must support
it). They stay open across restarts, so connections wait instead of failing.
  listen = ["/run/x.sock"]   socket files, "@name" for abstract sockets,
                             TCP ports like "631" or "127.0.0.1:631", and
                             UDP like "udp:53"
  on-demand = true           don't run the program until the first
                             connection; it waits as "listening". If it
                             exits cleanly (idle), it listens again.
  listen-mode = "0666"       permissions of socket files (the default)
  listen-group = "name"      group of socket files

Restarting:
  restart = "on-failure"     restart when it crashes or exits with an error
                             (the default for daemons). "always" also
                             restarts after a clean exit; "never" doesn't.
  restart-delay = 1          seconds to wait before the first restart;
                             it doubles after each crash in a row
  restart-delay-max = 30     ...up to this
  restart-limit = 5          give up after this many restarts in a minute
                             (0 = never give up)
  give-up-codes = [78]       exit codes that mean "don't restart me" (for
                             programs that exit like that on a bad config)

Stopping:
  stop = "program args"      run this to stop it, instead of a signal
  stop-signal = "TERM"       signal to send (TERM, INT, HUP, QUIT...)
  stop-timeout = 10          seconds before it gets killed for good
  stop-children = true       also stop everything it started (the default).
                             false only stops the main process: for sshd,
                             so logged-in sessions survive a restart

Reloading:
  reload-signal = "HUP"      `svctrl reload <name>` sends this, to make
                             the program re-read its configuration

Environment and identity:
  user = "name"              run as this user (system services only)
  group = "name"             run with this group
  working-dir = "/path"      where it starts (default: home, or /)
  env = { KEY = "value" }    extra environment variables
  env-file = "/etc/x.env"    read KEY=value lines from a file

Limits and priority:
  memory-max = "512M"        memory limit for the whole service (K, M, G)
  out-of-memory = "stop"     if the kernel kills one of its processes for
                             lack of memory, stop the rest too, so it's
                             restarted whole (the default). "continue"
                             leaves the rest running.
  cpu-weight = 100           share of the CPU when it's busy, 1 to 10000
                             (100 is normal; 50 gets half as much)
  max-processes = 512        process limit for the whole service
  max-open-files = 4096      file descriptor limit
  nice = 5                   CPU priority, -20 (highest) to 19 (lowest)
  memory-max, cpu-weight and max-processes use the service's cgroup; without
  cgroups (some user setups) only max-processes works, per user.

Console and login:
  console = true             run on the console instead of capturing
                             output, for things that ask questions
                             (disk passwords, repair prompts)
  login-line = "tty1"        for gettys: clear the login record when the
                             session on that terminal ends

Output:
  log = "syslog"             send output to the system log (the default)
  log = "file"               append to /var/log/supervisor/<name>.log
                             (user: ~/.local/state/supervisor/<name>.log)
  log = "console"            print it on the console
  log = "none"               don't send it anywhere
  The last 200 lines are always kept: `svctrl logs <name>`.

Other names:
  provides = ["network"]     other services can need "network" and get this
                             one. If several services provide a name, the
                             enabled one is used.

Changing a packaged service:
  Put just the settings to change in <name>.d/<anything>.toml next to the
  service files; they replace the same settings in the main file.
  `svctrl edit <name>` does this for you (--full copies the whole file).

Templates:
  A file named getty@.toml serves getty@tty1, getty@tty2 and so on.
  Inside it, {arg} is replaced with what comes after the @:
    run = "agetty {arg} 38400 linux"

Groups: a file with no `run` just starts the services it needs and wants,
a handy way to start several things with one name (`early` is one).
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn rewrapping_keeps_every_word_and_fits() {
        let plain = Paint { enabled: false };
        for text in [MAIN, SERVICE_FILE] {
            for width in [60, 80, 100] {
                let out = render(text, plain, width);
                assert_eq!(words(&out), words(text));
                for line in out.lines() {
                    let entry = line.len() > COLUMN && line.starts_with("  ") && !line.starts_with("   ");
                    if entry && !line.contains("  \"") {
                        assert!(line.chars().count() <= width.max(80), "{width}: {line}");
                    }
                }
            }
        }
    }

    #[test]
    fn hand_aligned_text_stays() {
        let out = render(SERVICE_FILE, Paint { enabled: false }, 100);
        assert!(out.contains("\"daemon\"  keeps running"));
        assert!(out.contains("\"oneshot\" runs to completion"));
    }
}
