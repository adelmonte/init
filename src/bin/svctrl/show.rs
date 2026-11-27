// SPDX-License-Identifier: GPL-3.0-or-later
//! Printing answers for people.

use common::format::{bytes, duration, Color};
use common::paths::Mode;
use common::protocol::{LogLine, Request, Response, ServiceInfo};
use common::sys::clock_time;

use crate::Ctx;

fn unexpected(r: Response) -> Result<bool, String> {
    match r {
        Response::Error { message } => Err(message),
        _ => Err("unexpected answer from the supervisor".into()),
    }
}

fn term_width() -> usize {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 {
        ws.ws_col as usize
    } else {
        usize::MAX
    }
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn list(ctx: &Ctx, mode: Mode, resp: Response, note: Option<&str>) -> Result<bool, String> {
    let Response::Services { services } = resp else { return unexpected(resp) };
    let p = ctx.paint;
    if let Some(n) = note {
        println!("{}", p.paint(Color::Dim, n));
    }
    if services.is_empty() {
        let paths = common::paths::Paths::new(mode);
        println!(
            "No {} services yet. Service files go in {}. Try: svctrl edit <name>",
            mode.word(),
            paths.edit_dir().display()
        );
        return Ok(true);
    }
    let auto = if mode == Mode::System { "boot" } else { "login" };
    let rows: Vec<[String; 5]> = services
        .iter()
        .map(|s| {
            let up = match s.state.as_str() {
                "running" | "listening" | "done" | "failed" | "stopped" if s.since_secs > 0.0 => duration(s.since_secs),
                _ => String::new(),
            };
            let up = if s.state == "stopped" && s.reason.is_none() { String::new() } else { up };
            [
                s.name.clone(),
                s.state.clone(),
                if s.enabled { auto.to_string() } else { String::new() },
                s.pid.map(|p| p.to_string()).unwrap_or_default(),
                up,
            ]
        })
        .collect();
    let headers = ["NAME", "STATE", "STARTS AT", "PID", "FOR"];
    let mut w = headers.map(|h| h.len());
    for r in &rows {
        for (k, cell) in r.iter().enumerate() {
            w[k] = w[k].max(cell.chars().count());
        }
    }
    let used: usize = w.iter().sum::<usize>() + 2 * 5;
    let room = term_width().saturating_sub(used).max(20);

    let header = format!(
        "{:<w0$}  {:<w1$}  {:<w2$}  {:>w3$}  {:<w4$}  {}",
        headers[0], headers[1], headers[2], headers[3], headers[4], "ABOUT",
        w0 = w[0], w1 = w[1], w2 = w[2], w3 = w[3], w4 = w[4]
    );
    println!("{}", p.paint(Color::Bold, header.trim_end()));
    for (r, s) in rows.iter().zip(&services) {
        let about = match (&s.reason, s.state.as_str()) {
            (Some(reason), "failed" | "waiting" | "restarting" | "stopped") => {
                p.paint(if s.state == "failed" { Color::Red } else { Color::Yellow }, &cut(reason, room))
            }
            _ if s.group => {
                let label = format!("group of {}", s.needs.len() + s.wants.len());
                let rest = if s.description.is_empty() { String::new() } else { format!(": {}", s.description) };
                let shown = cut(&format!("{label}{rest}"), room);
                match shown.strip_prefix(&label) {
                    Some(tail) => format!("{}{tail}", p.paint(Color::Dim, &label)),
                    None => shown,
                }
            }
            _ => cut(&s.description, room),
        };
        let state = format!("{:<w$}", r[1], w = w[1]);
        let line = format!(
            "{:<w0$}  {}  {:<w2$}  {:>w3$}  {:<w4$}  {}",
            r[0], p.state(&state), r[2], r[3], r[4], about,
            w0 = w[0], w2 = w[2], w3 = w[3], w4 = w[4]
        );
        println!("{}", line.trim_end());
    }
    Ok(true)
}

pub fn status(ctx: &Ctx, mode: Mode, resp: Response) -> Result<bool, String> {
    let Response::Services { services } = resp else { return unexpected(resp) };
    let p = ctx.paint;
    let mut first = true;
    let mut all_ok = true;
    for s in services {
        if !first {
            println!();
        }
        first = false;
        all_ok &= s.state != "failed";
        print_status(ctx, mode, &s);
    }
    let _ = p;
    Ok(all_ok)
}

fn print_status(ctx: &Ctx, mode: Mode, s: &ServiceInfo) {
    let p = ctx.paint;
    let mut head = format!("{}  {}", p.paint(Color::Bold, &s.name), p.state(&s.state));
    if s.since_secs > 0.0 && s.state != "stopped" {
        head.push_str(&format!(" for {}", duration(s.since_secs)));
    }
    println!("{head}");
    if !s.description.is_empty() {
        println!("  {}", s.description);
    }
    if s.group {
        println!("  {}", p.paint(Color::Dim, "a group: runs nothing itself, it starts the services below"));
    }
    if let Some(r) = &s.reason {
        let color = if s.state == "failed" { Color::Red } else { Color::Yellow };
        println!("  {}", p.paint(color, r));
    }
    if let Some(t) = &s.status_text {
        println!("  says: {t}");
    }

    let mut facts = Vec::new();
    if let Some(pid) = s.pid {
        facts.push(format!("pid {pid}"));
    }
    if let Some(m) = s.memory {
        facts.push(format!("memory {}", bytes(m)));
    }
    if s.restarts > 0 {
        facts.push(format!("restarted {} time{}", s.restarts, if s.restarts == 1 { "" } else { "s" }));
    }
    let when = if mode == Mode::System { "boot" } else { "login" };
    facts.push(if s.enabled { format!("starts at {when}") } else { format!("not started at {when}") });
    println!("  {}", facts.join(" · "));

    let deps = |label: &str, list: &[(String, String)]| {
        if list.is_empty() {
            return;
        }
        let items: Vec<String> = list.iter().map(|(n, st)| format!("{n} ({})", p.state(st))).collect();
        println!("  {label}: {}", items.join(", "));
    };
    deps("needs", &s.needs);
    deps("wants", &s.wants);
    deps("after", &s.after);
    if !s.provides.is_empty() {
        println!("  provides: {}", s.provides.join(", "));
    }
    if !s.listen.is_empty() {
        let note = if s.on_demand { p.paint(Color::Dim, " (starts on the first connection)") } else { String::new() };
        println!("  listens on: {}{note}", s.listen.join(", "));
    }
    if let Some(f) = &s.file {
        println!("  {}", p.paint(Color::Dim, &format!("file: {f}")));
        for o in &s.overrides {
            println!("  {}", p.paint(Color::Dim, &format!("  + {o}")));
        }
    }
    if !s.last_lines.is_empty() {
        println!("  last output:");
        print_lines(ctx, &s.last_lines, "    ");
    }
}

fn print_lines(ctx: &Ctx, lines: &[LogLine], indent: &str) {
    for l in lines {
        println!("{indent}{} {}", ctx.paint.paint(Color::Dim, &clock_time(l.time)), l.text);
    }
}

pub fn results(ctx: &Ctx, resp: Response) -> Result<bool, String> {
    let Response::Results { results } = resp else { return unexpected(resp) };
    let p = ctx.paint;
    let mut all_ok = true;
    for r in results {
        all_ok &= r.ok;
        if r.ok {
            println!("{}: {}", r.name, p.paint(Color::Green, &r.message));
        } else {
            println!("{}: {}", r.name, p.paint(Color::Red, &r.message));
            if !r.last_lines.is_empty() {
                println!("  last output:");
                print_lines(ctx, &r.last_lines, "    ");
            }
        }
    }
    Ok(all_ok)
}

pub fn logs(ctx: &Ctx, mode: Mode, name: &str, lines: usize, follow: bool) -> Result<bool, String> {
    let req = Request::Logs { name: name.to_string(), lines, follow };
    let mut reader = crate::connect(mode, &req)?;
    let mut any = false;
    while let Some(resp) = crate::read_response(&mut reader)? {
        match resp {
            Response::Log { lines } => {
                any |= !lines.is_empty();
                print_lines(ctx, &lines, "");
            }
            other => return unexpected(other),
        }
        if !follow {
            break;
        }
    }
    if !any && !follow {
        println!("{}", ctx.paint.paint(Color::Dim, &format!("{name} hasn't printed anything yet.")));
    }
    Ok(true)
}

pub fn timeline(ctx: &Ctx, resp: Response) -> Result<bool, String> {
    let Response::Timeline { boot_unix, entries } = resp else { return unexpected(resp) };
    let p = ctx.paint;
    if entries.is_empty() {
        println!("Nothing has started yet.");
        return Ok(true);
    }
    println!("Supervisor started at {}.", common::sys::date_time(boot_unix));
    let end = entries.iter().map(|e| e.ready.unwrap_or(e.started)).fold(0.0f64, f64::max).max(0.1);
    let name_w = entries.iter().map(|e| e.name.len()).max().unwrap_or(4);
    const W: usize = 30;
    for e in &entries {
        let took = e.ready.map(|r| (r - e.started).max(0.0));
        let from = (((e.started / end) * W as f64) as usize).min(W - 1);
        let len = match took {
            Some(t) => (((t / end) * W as f64).ceil() as usize).clamp(1, W - from),
            None => W - from,
        };
        let bar = format!("{}{}", " ".repeat(from), if took.is_some() { "█" } else { "░" }.repeat(len));
        let how = match took {
            Some(t) => format!("ready after {}", secs(t)),
            None => format!("not ready ({})", e.state),
        };
        println!(
            "{:>8}  {:<name_w$}  {:<W$}  {}",
            format!("+{}", secs(e.started)),
            e.name,
            p.paint(Color::Blue, &bar),
            how,
            W = if p.enabled { W + 9 } else { W }
        );
    }
    Ok(true)
}

fn secs(s: f64) -> String {
    if s < 10.0 {
        format!("{s:.2}s")
    } else {
        duration(s)
    }
}

pub fn done(resp: Response) -> Result<bool, String> {
    match resp {
        Response::Done { message } => {
            println!("{message}");
            Ok(true)
        }
        other => unexpected(other),
    }
}

pub fn env(resp: Response) -> Result<bool, String> {
    let Response::Env { vars } = resp else { return unexpected(resp) };
    for (k, v) in vars {
        println!("{k}={v}");
    }
    Ok(true)
}
