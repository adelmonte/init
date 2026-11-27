// SPDX-License-Identifier: GPL-3.0-or-later
//! svctrl: the command you type to control services.

mod files;
mod help;
mod show;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use common::format::Paint;
use common::paths::{Mode, Paths};
use common::protocol::{encode, Power, Request, Response};

pub struct Ctx {
    pub mode: Mode,
    /// Mode was given with --user/--system rather than guessed.
    pub explicit: bool,
    pub paint: Paint,
}

fn main() -> ExitCode {
    // Behave like other command-line tools when piped into `head`: exit
    // quietly instead of panicking on a closed pipe.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let argv0 = std::env::args().next().unwrap_or_default();
    let called_as = std::path::Path::new(&argv0)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("svctrl")
        .to_string();

    let mut mode = None;
    let mut args: Vec<String> = Vec::new();
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "--user" => mode = Some(Mode::User),
            "--system" => mode = Some(Mode::System),
            _ => args.push(a),
        }
    }
    let ctx = Ctx {
        mode: mode.unwrap_or_else(Mode::default_for_me),
        explicit: mode.is_some(),
        paint: Paint::for_fd(1),
    };

    // Installed as `reboot`, `poweroff` or `halt`: act like those commands.
    let power = match called_as.as_str() {
        "reboot" => Some(Power::Reboot),
        "poweroff" => Some(Power::Poweroff),
        "halt" => Some(Power::Halt),
        "shutdown" => Some(Power::Poweroff),
        _ => None,
    };
    if let Some(p) = power {
        return finish(power_args(&called_as, p, &args).and_then(power_cmd));
    }

    let cmd = args.first().cloned().unwrap_or_else(|| "list".into());
    let rest = if args.is_empty() { Vec::new() } else { args[1..].to_vec() };
    finish(run(&ctx, &cmd, rest))
}

fn finish(r: Result<bool, String>) -> ExitCode {
    match r {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("svctrl: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Run a command. Ok(false) means it ran but something failed.
fn run(ctx: &Ctx, cmd: &str, args: Vec<String>) -> Result<bool, String> {
    let (flags, names): (Vec<String>, Vec<String>) = args.into_iter().partition(|a| a.starts_with('-'));
    let has = |f: &[&str]| flags.iter().any(|x| f.contains(&x.as_str()));

    match cmd {
        "help" | "-h" | "--help" => {
            match names.first().map(|s| s.as_str()) {
                Some("service-file") | Some("service-files") => help::show(help::SERVICE_FILE, ctx.paint),
                _ => help::show(help::MAIN, ctx.paint),
            }
            Ok(true)
        }
        "list" | "ls" => {
            no_flags(&flags, &[])?;
            let (mode, note) = match (ctx.explicit, ctx.mode) {
                (false, Mode::User) if !running(Mode::User) => (
                    Mode::System,
                    Some("Your user supervisor isn't running, so these are the system services."),
                ),
                (false, Mode::User) if running(Mode::System) => {
                    // Neither picked: a user sees the system's services and their own.
                    let system = request(Mode::System, &Request::List)?;
                    let ok = show::list(ctx, Mode::System, system, Some("System (svctrl --system)"))?;
                    println!();
                    let user = request(Mode::User, &Request::List)?;
                    return Ok(show::list(ctx, Mode::User, user, Some("Yours (svctrl --user)"))? && ok);
                }
                _ => (ctx.mode, None),
            };
            let resp = request(mode, &Request::List)?;
            show::list(ctx, mode, resp, note)
        }
        "status" => {
            no_flags(&flags, &[])?;
            if names.is_empty() {
                return run(ctx, "list", Vec::new());
            }
            let mut ok = true;
            for (mode, group) in group_by_mode(ctx, &names, true)? {
                let resp = request(mode, &Request::Status { names: group })?;
                ok &= show::status(ctx, mode, resp)?;
            }
            Ok(ok)
        }
        "start" | "stop" | "restart" => {
            no_flags(&flags, &["--no-wait"])?;
            need_names(cmd, &names)?;
            let wait = !has(&["--no-wait"]);
            let mut ok = true;
            for (mode, group) in group_by_mode(ctx, &names, false)? {
                let req = match cmd {
                    "start" => Request::Start { names: group, wait },
                    "stop" => Request::Stop { names: group, wait },
                    _ => Request::Restart { names: group, wait },
                };
                ok &= show::results(ctx, request(mode, &req)?)?;
            }
            Ok(ok)
        }
        "enable" | "disable" => {
            no_flags(&flags, &["--now"])?;
            need_names(cmd, &names)?;
            let paths = Paths::new(ctx.mode);
            refuse_other_mode(ctx, &paths, &names, cmd)?;
            let ok = files::enable(ctx, &paths, &names, cmd == "enable")?;
            if !ok || !has(&["--now"]) {
                return Ok(ok);
            }
            run(ctx, if cmd == "enable" { "start" } else { "stop" }, names)
        }
        "edit" => {
            no_flags(&flags, &["--full"])?;
            let [name] = names.as_slice() else {
                return Err("edit takes one service name, like: svctrl edit pipewire".into());
            };
            files::edit(ctx, name, has(&["--full"]))
        }
        "check" => {
            no_flags(&flags, &[])?;
            files::check(ctx, &names)
        }
        "logs" | "log" => {
            let mut lines = 50usize;
            let mut follow = false;
            let mut name = None;
            let mut it = std::env::args().skip_while(|a| a != cmd).skip(1);
            while let Some(a) = it.next() {
                match a.as_str() {
                    "-f" | "--follow" => follow = true,
                    "-n" | "--lines" => {
                        lines = it
                            .next()
                            .and_then(|n| n.parse().ok())
                            .ok_or("-n needs a number, like: svctrl logs -n 100 dbus")?
                    }
                    "--user" | "--system" => {}
                    a if a.starts_with('-') => return Err(format!("logs doesn't know {a}")),
                    a => name = Some(a.to_string()),
                }
            }
            let name = name.ok_or("logs needs a service name, like: svctrl logs dbus")?;
            let (mode, _) = group_by_mode(ctx, std::slice::from_ref(&name), true)?.remove(0);
            show::logs(ctx, mode, &name, lines, follow)
        }
        "_names" => {
            // For shell completion: service names from the files, without
            // asking the supervisor (fast, and works when it isn't running).
            let paths = Paths::new(ctx.mode);
            for (name, _) in paths.all_services() {
                println!("{name}");
            }
            Ok(true)
        }
        "timeline" => {
            no_flags(&flags, &[])?;
            // Like `list`: without a user supervisor, show the boot.
            let mode = match (ctx.explicit, ctx.mode) {
                (false, Mode::User) if !running(Mode::User) => Mode::System,
                _ => ctx.mode,
            };
            show::timeline(ctx, request(mode, &Request::Timeline)?)
        }
        "reload" => {
            no_flags(&flags, &[])?;
            if names.is_empty() {
                return show::done(request(ctx.mode, &Request::Reload)?);
            }
            let mut ok = true;
            for (mode, group) in group_by_mode(ctx, &names, false)? {
                ok &= show::results(ctx, request(mode, &Request::ReloadServices { names: group })?)?;
            }
            Ok(ok)
        }
        "env" => {
            no_flags(&flags, &[])?;
            show::env(request(ctx.mode, &Request::Env)?)
        }
        "set-env" => {
            need_names(cmd, &names)?;
            let mut vars = Vec::new();
            for n in &names {
                let (k, v) = n
                    .split_once('=')
                    .ok_or_else(|| format!("\"{n}\" should look like KEY=value"))?;
                vars.push((k.to_string(), v.to_string()));
            }
            show::done(request(ctx.mode, &Request::SetEnv { vars })?)
        }
        "unset-env" => {
            need_names(cmd, &names)?;
            show::done(request(ctx.mode, &Request::UnsetEnv { names })?)
        }
        "login-records" => {
            // Used by the login-records service at boot and shutdown.
            if common::sys::euid() != 0 {
                return Err("writing login records needs root".into());
            }
            match names.first().map(|s| s.as_str()) {
                Some("boot") => common::utmp::boot(),
                Some("shutdown") => common::utmp::shutdown(),
                _ => return Err("use: svctrl login-records boot|shutdown".into()),
            }
            Ok(true)
        }
        "reboot" => power_cmd(Power::Reboot),
        "poweroff" | "shutdown" => power_cmd(Power::Poweroff),
        "halt" => power_cmd(Power::Halt),
        other => Err(format!("unknown command \"{other}\". See: svctrl help")),
    }
}

fn no_flags(flags: &[String], allowed: &[&str]) -> Result<(), String> {
    match flags.iter().find(|f| !allowed.contains(&f.as_str())) {
        Some(f) => Err(format!("unknown option {f}. See: svctrl help")),
        None => Ok(()),
    }
}

fn need_names(cmd: &str, names: &[String]) -> Result<(), String> {
    if names.is_empty() {
        Err(format!("{cmd} needs at least one service name, like: svctrl {cmd} dbus"))
    } else {
        Ok(())
    }
}

/// Is that supervisor reachable?
fn running(mode: Mode) -> bool {
    UnixStream::connect(&Paths::new(mode).socket).is_ok()
}

/// Decide which supervisor each name belongs to. A normal user naming a
/// system service gets sent there for read-only commands, or told to use
/// sudo for changes.
fn group_by_mode(ctx: &Ctx, names: &[String], read_only: bool) -> Result<Vec<(Mode, Vec<String>)>, String> {
    if ctx.explicit || ctx.mode == Mode::System {
        return Ok(vec![(ctx.mode, names.to_vec())]);
    }
    let user = Paths::new(Mode::User);
    let system = Paths::new(Mode::System);
    let mut mine = Vec::new();
    let mut theirs = Vec::new();
    for n in names {
        if user.find(n).is_none() && system.find(n).is_some() {
            theirs.push(n.clone());
        } else {
            mine.push(n.clone());
        }
    }
    if !theirs.is_empty() && !read_only {
        let cmd: Vec<String> = std::env::args().skip(1).collect();
        return Err(format!(
            "{} {} system service{}. Run: sudo svctrl {}",
            theirs.join(", "),
            if theirs.len() == 1 { "is a" } else { "are" },
            if theirs.len() == 1 { "" } else { "s" },
            cmd.join(" ")
        ));
    }
    let mut out = Vec::new();
    if !mine.is_empty() {
        out.push((Mode::User, mine));
    }
    if !theirs.is_empty() {
        out.push((Mode::System, theirs));
    }
    Ok(out)
}

fn refuse_other_mode(ctx: &Ctx, paths: &Paths, names: &[String], cmd: &str) -> Result<(), String> {
    if ctx.explicit || ctx.mode == Mode::System {
        return Ok(());
    }
    let system = Paths::new(Mode::System);
    for n in names {
        if paths.find(n).is_none() && system.find(n).is_some() {
            return Err(format!("{n} is a system service. Run: sudo svctrl {cmd} {n}"));
        }
    }
    Ok(())
}

/// Arguments of reboot/poweroff/halt/shutdown. Flags that only change how
/// the classic tools go about it (-f, --no-wall, -p...) are accepted and
/// ignored; anything that means "not now" or "not really" is refused rather
/// than turned into an immediate power-off.
fn power_args(called_as: &str, default: Power, args: &[String]) -> Result<Power, String> {
    let mut action = default;
    let mut time_seen = false;
    for a in args {
        match a.as_str() {
            "--help" => {
                return Err(format!(
                    "usage: {called_as}{}\n  this system's init does it right away; \
                     scheduled or cancelled shutdowns aren't supported",
                    if called_as == "shutdown" { " [-r|-H|-P] [now]" } else { "" }
                ))
            }
            "-r" | "--reboot" if called_as == "shutdown" || called_as == "halt" || called_as == "poweroff" => {
                action = Power::Reboot
            }
            "-H" | "--halt" => action = Power::Halt,
            "-P" | "--poweroff" | "-p" => action = Power::Poweroff,
            "-h" if called_as == "shutdown" => action = Power::Poweroff,
            "-c" | "-k" | "-w" | "--wtmp-only" | "--show" => {
                return Err(format!("{called_as} {a} isn't supported; nothing was done"))
            }
            "now" | "+0" => time_seen = true,
            s if s.starts_with("--") => {}
            s if s.starts_with('-') && s.len() > 1 => {
                // Combined short flags like -rf.
                if called_as == "shutdown" && s.contains('r') {
                    action = Power::Reboot;
                } else if s.contains('H') {
                    action = Power::Halt;
                }
            }
            _ if called_as == "shutdown" && !time_seen => {
                return Err(format!(
                    "scheduled shutdowns aren't supported ({a}); use `now`. Nothing was done."
                ))
            }
            _ => {} // shutdown's wall message
        }
    }
    Ok(action)
}

fn power_cmd(action: Power) -> Result<bool, String> {
    if common::sys::euid() != 0 {
        return Err("powering off or rebooting needs root. Try again with sudo.".into());
    }
    match request(Mode::System, &Request::Power { action }) {
        Ok(resp) => show::done(resp),
        Err(e) => {
            // The supervisor is unreachable. If PID 1 is our init, signal it directly.
            let comm = std::fs::read_to_string("/proc/1/comm").unwrap_or_default();
            if comm.trim() != "init" {
                return Err(e);
            }
            let sig = match action {
                Power::Reboot => libc::SIGTERM,
                Power::Poweroff => libc::SIGUSR2,
                Power::Halt => libc::SIGUSR1,
            };
            eprintln!("svctrl: {e}; asking init directly");
            if unsafe { libc::kill(1, sig) } == -1 {
                return Err(format!("could not signal init: {}", std::io::Error::last_os_error()));
            }
            Ok(true)
        }
    }
}

/// Connect to a supervisor and send one request.
pub fn connect(mode: Mode, req: &Request) -> Result<BufReader<UnixStream>, String> {
    let paths = Paths::new(mode);
    let mut stream = UnixStream::connect(&paths.socket).map_err(|e| match (mode, e.kind()) {
        (Mode::User, std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused) => {
            "your user supervisor isn't running. Start it with `supervisor --user` \
             (usually from your desktop's autostart or your shell profile)."
                .to_string()
        }
        (Mode::System, std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused) => {
            format!("the system supervisor isn't running (no {})", paths.socket.display())
        }
        (_, std::io::ErrorKind::PermissionDenied) => {
            format!("permission denied on {}", paths.socket.display())
        }
        _ => format!("can't reach the supervisor at {}: {e}", paths.socket.display()),
    })?;
    stream.write_all(&encode(req)).map_err(|e| format!("sending request: {e}"))?;
    Ok(BufReader::new(stream))
}

/// Read the next response; None at end of stream.
pub fn read_response(reader: &mut BufReader<UnixStream>) -> Result<Option<Response>, String> {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => Ok(None),
        Ok(_) => serde_json::from_str(&line).map(Some).map_err(|e| format!("bad answer from supervisor: {e}")),
        Err(e) => Err(format!("reading answer: {e}")),
    }
}

/// Send a request and return the single response. Errors become Err.
pub fn request(mode: Mode, req: &Request) -> Result<Response, String> {
    let mut reader = connect(mode, req)?;
    match read_response(&mut reader)? {
        Some(Response::Error { message }) => Err(message),
        Some(r) => Ok(r),
        None => Err("the supervisor closed the connection without answering".into()),
    }
}
