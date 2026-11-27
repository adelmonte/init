// SPDX-License-Identifier: GPL-3.0-or-later
//! Every setting must be documented in the built-in help, the man pages and
//! the examples, so the documentation can't silently fall behind the code.

use std::process::Command;

fn man(page: &str) -> String {
    std::fs::read_to_string(format!("{}/man/{page}", env!("CARGO_MANIFEST_DIR"))).unwrap().replace("\\-", "-")
}

#[test]
fn every_service_setting_is_documented() {
    let out = Command::new(env!("CARGO_BIN_EXE_svctrl")).args(["help", "service-file"]).output().unwrap();
    let help = String::from_utf8_lossy(&out.stdout);
    let page = man("supervisor-service.5");
    for key in common::config::KEYS {
        let as_key = if *key == "type" { "type =".to_string() } else { format!("{key} =") };
        assert!(help.contains(&as_key), "`svctrl help service-file` doesn't explain `{key}`");
        assert!(page.contains(key), "man/supervisor-service.5 doesn't explain `{key}`");
    }
}

#[test]
fn every_system_setting_is_documented() {
    let page = man("supervisor-system.5");
    let example = std::fs::read_to_string(format!("{}/examples/system/system.toml", env!("CARGO_MANIFEST_DIR"))).unwrap();
    for key in common::system_config::KEYS {
        assert!(page.contains(key), "man/supervisor-system.5 doesn't explain `{key}`");
        assert!(example.contains(key), "examples/system/system.toml doesn't show `{key}`");
    }
}

#[test]
fn every_command_is_in_the_man_page_and_completions() {
    let page = man("svctrl.1");
    let dir = env!("CARGO_MANIFEST_DIR");
    let shells: Vec<String> = ["bash", "zsh", "fish"]
        .iter()
        .map(|s| std::fs::read_to_string(format!("{dir}/contrib/svctrl.{s}")).unwrap())
        .collect();
    for cmd in [
        "list", "status", "logs", "timeline", "start", "stop", "restart", "reload", "enable", "disable", "edit", "check",
        "env", "set-env", "unset-env", "reboot", "poweroff", "halt",
    ] {
        assert!(page.contains(cmd), "man/svctrl.1 doesn't mention `{cmd}`");
        for (s, text) in ["bash", "zsh", "fish"].iter().zip(&shells) {
            assert!(text.contains(cmd), "the {s} completion doesn't offer `{cmd}`");
        }
    }
}
