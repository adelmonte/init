<p align="center"><img src="assets/icon.svg" width="128" alt=""></p>

# init-sv

A small init system for Linux, written in Rust: `init` (process 1), `supervisor` (runs your services) and `svctrl` (controls them).

## Why

Know what's running and why it failed, and run daemons only when they're needed.

- **It knows what's running.** Every service gets its own cgroup, so stopping one stops everything it started, and `svctrl` shows each one's memory. Without cgroups, an init can only follow the process it started and its process group; anything that detaches slips out and keeps running after you stop the service.
- **It tells you why.** A failed start shows the reason and the program's last lines of output:

  ```
  $ svctrl start web
  web: exited with code 1
    last output:
      09:43:24 httpd: bind: Address already in use
  ```

- **Daemons say when they're ready.** Those that use systemd's sd_notify do it here too: no wrappers, no sleep loops.
- **Or they start when they're needed.** The supervisor can hold a daemon's sockets and start it on the first connection. Until then it isn't running at all. Restarts don't drop connections either: they wait at the open socket.

### Why not dinit?

dinit is the closest alternative, and a good init. Here's what it doesn't do, going by its own documentation:

|                                                    | dinit | init-sv        |
|----------------------------------------------------|-------|----------------|
| A cgroup for every service, automatically          | no    | yes            |
| Memory limit for a whole service                   | no    | yes            |
| sd_notify readiness                                | no    | yes            |
| Watchdog for hung daemons                          | no    | yes            |
| Start a service only when something connects to it | no    | yes            |
| Survives a crash of its service manager            | no    | yes            |

### Compared to others

Of these, the only one besides systemd that does all three:

|                    | Cgroup per service | sd_notify readiness | Start on demand  |
|--------------------|--------------------|---------------------|------------------|
| systemd            | yes                | yes                 | yes              |
| OpenRC             | optional           | recent versions     | no               |
| runit              | no                 | no                  | no               |
| s6 + s6-rc         | no                 | no                  | inetd-style only |
| dinit              | no                 | no                  | no               |
| **init-sv**        | yes                | yes                 | yes              |

### Design decisions

- **Three programs.** `init` stays tiny so it can't fail. `svctrl` is a separate client, so the supervisor has no command line to get wrong and you can look without root.
- **TOML, not scripts.** Files can be checked before they're used.
- **Syslog, no journal.** Your usual log tools keep working.
- **Boot and shutdown on record.** `/var/log/boot.log` and `shutdown.log` list what started, failed and stopped, whatever the console showed.

## Installing

```
git clone https://github.com/adelmonte/init-sv && cd init-sv
cargo build --release
sudo ./install.sh
```

This doesn't change how your machine boots. To switch, follow **[the guide](docs/guide.md)**. Arch-based systems can use `packaging/PKGBUILD` instead.

Needs Linux and glibc; cgroup v2 is used when available.

## Using it

```
svctrl                        list services
svctrl status dbus            details, dependencies, recent output
svctrl start sshd             start and wait until it's ready (or say why it failed)
svctrl enable cron            start at boot (or at login for your own services)
svctrl logs -f NetworkManager follow its output
svctrl edit myservice         create or change a service file; checked when you save
svctrl timeline               what started when, and how long it took
svctrl help                   everything else
```

## Service files

`/etc/supervisor/<name>.toml` for the system, `~/.config/supervisor/<name>.toml` for your own:

```toml
description = "Audio server"
run = "/usr/bin/pipewire"
needs = ["dbus"]
```

Or started only when something connects to it, if the program supports socket activation:

```toml
run = "/usr/bin/mydaemon"
listen = ["/run/mydaemon.sock"]
on-demand = true
```

That's usually all it takes. `svctrl help service-file` lists every setting, and `svctrl check` finds mistakes:

```
line 4: unknown setting `nedds` (did you mean `needs`?)
```

`examples/` has a complete boot for an Arch-style system without systemd (disks, udev, dbus, elogind, network, gettys) and user services like pipewire.

## Your own services

Start a user supervisor from your compositor, so your services get its display and session bus and stop when you log out:

```
exec-once = supervisor --user --exit-with-parent                  # Hyprland
exec supervisor --user --exit-with-parent                         # sway
spawn-at-startup "supervisor" "--user" "--exit-with-compositor"   # niri
```

## Left out on purpose

- **A log database.** Output goes to syslog; `svctrl logs` keeps the last 200 lines.
- **Timers.** Use cron.
- **Sandboxing settings.** Put `bwrap` in `run` if you want it.

## Building and testing

```
cargo build --release
cargo test
test/vm/run.sh path/to/vmlinuz     # boots it as PID 1 in QEMU
```

The man pages (`supervisor`, `svctrl`, `supervisor-service`, `supervisor-system`, `init-sv`) cover everything in detail.

## License

Copyright © 2026 adelmonte. GPL-3.0-or-later. See `LICENSE`.
