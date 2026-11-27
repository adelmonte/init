// SPDX-License-Identifier: GPL-3.0-or-later
//! Commands that work on files directly: enable, disable, edit, check.

use std::io::Write;
use std::path::{Path, PathBuf};

use common::config::{self, Service};
use common::format::Color;
use common::paths::{Mode, Paths};
use common::protocol::Request;

use crate::Ctx;

fn needs_root_hint(e: &std::io::Error, ctx: &Ctx) -> String {
    if e.kind() == std::io::ErrorKind::PermissionDenied && ctx.mode == Mode::System {
        format!("{e}. System services need root; try again with sudo.")
    } else {
        e.to_string()
    }
}

pub fn enable(ctx: &Ctx, paths: &Paths, names: &[String], on: bool) -> Result<bool, String> {
    let when = if paths.mode == Mode::System { "boot" } else { "login" };
    let mut ok = true;
    for name in names {
        if on && paths.find(name).is_none() {
            eprintln!("{name}: there is no service file for it. Create one with: svctrl edit {name}");
            ok = false;
            continue;
        }
        let link = paths.enabled_dir.join(name);
        let result = if on {
            std::fs::create_dir_all(&paths.enabled_dir).and_then(|_| std::fs::write(&link, b""))
        } else {
            match std::fs::remove_file(&link) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                r => r,
            }
        };
        match result {
            Ok(()) if on => println!("{name} will start at {when}."),
            Ok(()) => println!("{name} won't start at {when} anymore."),
            Err(e) => {
                eprintln!("{name}: {}", needs_root_hint(&e, ctx));
                ok = false;
            }
        }
    }
    Ok(ok)
}

pub fn edit(ctx: &Ctx, name: &str, full: bool) -> Result<bool, String> {
    if name == "system" {
        return Err("\"system\" is reserved for system.toml (system-wide settings); edit that file directly".into());
    }
    if !common::paths::valid_name(name) {
        return Err(format!("\"{name}\" isn't a valid name. Use letters, digits, - _ . and @"));
    }
    let paths = Paths::new(ctx.mode);
    let own = paths.edit_dir().join(format!("{name}.toml"));
    let packaged = paths.find(name).filter(|f| *f != own);
    // A packaged file gets an override file holding only your changes, so
    // package updates still reach the rest. --full copies the whole file.
    let target = match &packaged {
        Some(file) if !full && !own.exists() => {
            let dir = paths.edit_dir().join(format!("{name}.d"));
            let target = dir.join("override.toml");
            if !target.exists() {
                std::fs::create_dir_all(&dir).map_err(|e| needs_root_hint(&e, ctx))?;
                let original = std::fs::read_to_string(file).unwrap_or_default();
                let mut text = format!(
                    "# Changes to {name}. A setting here replaces the same setting in\n\
                     # {} (lists too: give the whole list).\n\
                     # For a full copy instead: svctrl edit --full {name}\n\
                     #\n# The packaged file, for reference:\n#\n",
                    file.display()
                );
                for line in original.lines() {
                    text.push_str(&format!("#   {line}\n"));
                }
                text.push('\n');
                std::fs::write(&target, text).map_err(|e| needs_root_hint(&e, ctx))?;
            }
            target
        }
        _ => own,
    };

    if !target.exists() {
        std::fs::create_dir_all(paths.edit_dir()).map_err(|e| needs_root_hint(&e, ctx))?;
        // Start from the packaged file if there is one, otherwise a template.
        let start = match paths.find(name) {
            Some(existing) if existing != target && !is_template_for(&existing, name) => {
                println!("Copying {} to {} so your changes survive updates.", existing.display(), target.display());
                std::fs::read_to_string(&existing).map_err(|e| e.to_string())?
            }
            _ => config::template(name),
        };
        std::fs::write(&target, start).map_err(|e| needs_root_hint(&e, ctx))?;
    }

    loop {
        let editor = std::env::var("VISUAL")
            .or_else(|_| std::env::var("EDITOR"))
            .unwrap_or_else(|_| if which("nano") { "nano".into() } else { "vi".into() });
        let words = common::cmdline::split(&editor).unwrap_or_else(|_| vec![editor.clone()]);
        let status = std::process::Command::new(&words[0])
            .args(&words[1..])
            .arg(&target)
            .status()
            .map_err(|e| format!("could not run editor {editor}: {e}"))?;
        if !status.success() {
            return Err(format!("the editor ({editor}) exited with an error; file left as is"));
        }
        let main = paths.find(name).unwrap_or_else(|| target.clone());
        match config::load_with(name, &main, &paths.overrides(name)) {
            Ok(svc) => {
                for w in lint(&svc, &paths) {
                    println!("{} {w}", ctx.paint.paint(Color::Yellow, "warning:"));
                }
                break;
            }
            Err(e) => {
                println!("{} {e}", ctx.paint.paint(Color::Red, "problem:"));
                print!("Edit again? [Y/n] ");
                let _ = std::io::stdout().flush();
                let mut answer = String::new();
                let _ = std::io::stdin().read_line(&mut answer);
                if answer.trim().eq_ignore_ascii_case("n") {
                    println!("Saved with the problem; the service won't start until it's fixed.");
                    return Ok(false);
                }
            }
        }
    }

    println!("Saved {}.", target.display());
    if let Ok(resp) = crate::request(ctx.mode, &Request::Reload) {
        let _ = resp;
        let running = matches!(
            crate::request(ctx.mode, &Request::Status { names: vec![name.to_string()] }),
            Ok(common::protocol::Response::Services { services }) if services.iter().any(|s| matches!(s.state.as_str(), "running" | "starting" | "done" | "listening"))
        );
        if running {
            println!("It's running with the old settings. Apply them with: svctrl restart {name}");
        } else {
            println!("Start it with: svctrl start {name}");
        }
    }
    Ok(true)
}

fn is_template_for(path: &Path, name: &str) -> bool {
    path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.ends_with('@')) && name.contains('@')
}

pub fn check(ctx: &Ctx, args: &[String]) -> Result<bool, String> {
    let paths = Paths::new(ctx.mode);
    let targets: Vec<(String, PathBuf)> = if args.is_empty() {
        paths.all_services()
    } else {
        let mut v = Vec::new();
        for a in args {
            let as_path = Path::new(a);
            if a.contains('/') || a.ends_with(".toml") {
                if !as_path.is_file() {
                    return Err(format!("no such file: {a}"));
                }
                let name = as_path.file_stem().and_then(|s| s.to_str()).unwrap_or("service").to_string();
                v.push((name, as_path.to_path_buf()));
            } else {
                match paths.find(a) {
                    Some(f) => v.push((a.clone(), f)),
                    None => return Err(format!("there is no service file for {a}")),
                }
            }
        }
        v
    };
    if targets.is_empty() {
        println!("No service files found in {}.", paths.service_dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(", "));
        return Ok(true);
    }
    let p = ctx.paint;
    let mut ok = true;
    let system_file = common::system_config::path();
    if args.is_empty() && ctx.mode == Mode::System && system_file.is_file() {
        match std::fs::read_to_string(&system_file).map_err(|e| e.to_string()).and_then(|t| common::system_config::parse(&t)) {
            Ok(_) => println!("{} system.toml", p.paint(Color::Green, "ok     ")),
            Err(e) => {
                ok = false;
                println!("{} system.toml", p.paint(Color::Red, "problem"));
                println!("        {e}");
            }
        }
    }
    for (name, file) in targets {
        // Check templates as if for an instance, so `{arg}` gets filled in.
        let as_name = if name.ends_with('@') { format!("{name}tty1") } else { name.clone() };
        match config::load_with(&as_name, &file, &paths.overrides(&as_name)) {
            Ok(svc) => {
                let warnings = lint(&svc, &paths);
                if warnings.is_empty() {
                    println!("{} {name}", p.paint(Color::Green, "ok     "));
                } else {
                    println!("{} {name}", p.paint(Color::Yellow, "warning"));
                    for w in warnings {
                        println!("        {w}");
                    }
                }
            }
            Err(e) => {
                ok = false;
                println!("{} {name}", p.paint(Color::Red, "problem"));
                for line in e.lines() {
                    println!("        {line}");
                }
            }
        }
    }
    Ok(ok)
}

/// Things that parse fine but probably won't work.
fn lint(svc: &Service, paths: &Paths) -> Vec<String> {
    let mut w = Vec::new();
    for (label, cmd) in [("run", &svc.run), ("stop", &svc.stop)] {
        let Some(argv) = cmd else { continue };
        let prog = &argv[0];
        if prog.contains('/') {
            if !is_executable(Path::new(prog)) {
                w.push(format!("`{label}`: {prog} doesn't exist or isn't executable"));
            }
        } else if !which(prog) {
            w.push(format!("`{label}`: {prog} isn't in PATH"));
        }
    }
    let providers = providers(paths);
    for (label, list) in [("needs", &svc.needs), ("wants", &svc.wants), ("after", &svc.after)] {
        for dep in list {
            if paths.find(dep).is_some() {
                continue;
            }
            match providers.get(dep.as_str()).map(|v| v.as_slice()) {
                None | Some([]) => w.push(format!("`{label}`: there is no service file for {dep}")),
                Some([_]) => {}
                Some(several) => {
                    let enabled: Vec<String> = paths.enabled();
                    if several.iter().filter(|n| enabled.contains(n)).count() != 1 {
                        w.push(format!(
                            "`{label}`: several services provide {dep} ({}); enable exactly one",
                            several.join(", ")
                        ));
                    }
                }
            }
        }
    }
    for p in &svc.provides {
        if paths.find(p).is_some() {
            w.push(format!("`provides`: there is also a service file named {p}, which wins"));
        }
    }
    if let Some(u) = &svc.user {
        if paths.mode == Mode::User {
            w.push("`user` only works for system services".into());
        } else if common::sys::lookup_user(u).is_none() {
            w.push(format!("`user`: no user named {u}"));
        }
    }
    if let Some(g) = &svc.group {
        if common::sys::lookup_group(g).is_none() {
            w.push(format!("`group`: no group named {g}"));
        }
    }
    if let Some(f) = &svc.env_file {
        if !Path::new(f).is_file() {
            w.push(format!("`env-file`: {f} doesn't exist"));
        }
    }
    if let Some(d) = &svc.working_dir {
        if !Path::new(d).is_dir() {
            w.push(format!("`working-dir`: {d} doesn't exist"));
        }
    }
    w
}

/// Provided name -> services providing it.
fn providers(paths: &Paths) -> std::collections::HashMap<String, Vec<String>> {
    let mut map: std::collections::HashMap<String, Vec<String>> = Default::default();
    for (name, file) in paths.all_services() {
        if let Ok(svc) = config::load_with(&name, &file, &paths.overrides(&name)) {
            for p in svc.provides {
                map.entry(p).or_default().push(name.clone());
            }
        }
    }
    map
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata().map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

fn which(prog: &str) -> bool {
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".into());
    path.split(':').any(|d| is_executable(&Path::new(d).join(prog)))
}
