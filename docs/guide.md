# Getting started

Any Linux without systemd, with glibc. Nothing here is permanent until
step 5.

## 1. Install

```
git clone https://github.com/adelmonte/init && cd init
cargo build --release
sudo ./install.sh
```

`init` and `dbus-ready` go to `/usr/lib/init-supervisor/`; `supervisor` and
`svctrl` to `/usr/local/bin` (`PREFIX=/usr` for `/usr/bin`). Requires
cargo. Arch-based systems can use `packaging/PKGBUILD` instead (install the
`init-supervisor` package only for now).

## 2. Services

```
sudo cp examples/system/*.toml /etc/supervisor/
```

The examples are a complete boot. `early` is a group (a file with no
`run`) holding the boot steps: disks, udev, modules, hostname, clock,
keymap, sysctl, tmpfiles, sysusers, random seed. The rest are common
daemons (syslog, dbus, elogind, NetworkManager, iwd, cron, sshd, getty).
They use Arch paths; step 3 flags any that differ on your system. Delete
what you don't use.

Port the rest of your current services, skipping what `early` covers:

| Init    | Enabled services                            | Command to port                    |
|---------|---------------------------------------------|------------------------------------|
| OpenRC  | `rc-update show -v`                         | `command=`, `command_args=`        |
| runit   | `ls /var/service` (or `/run/runit/service`) | `exec` line of `run`               |
| s6-rc   | `s6-rc -a list`                             | `run`                              |
| dinit   | `dinitctl list`                             | `command =`                        |
| systemd | `systemctl list-unit-files --state=enabled` | `ExecStart=`                       |

```toml
# /etc/supervisor/NetworkManager.toml
description = "Network manager"
run = "NetworkManager --no-daemon"
needs = ["early", "dbus"]
```

- `run` must stay in the foreground.
- D-Bus daemons that others depend on: `run = "/usr/lib/init-supervisor/dbus-ready <bus name> <program>"` with `ready = "fd:4"` (see `elogind.toml`).
- Needs late hardware (sound, backlight, sensors): `wants = ["udev-settle"]`.
- Change a template instance without copying it: `getty@tty1.d/override.toml`.
- Every setting: `svctrl help service-file`. systemd mapping: end of this page.

## 3. Check and enable

```
sudo svctrl --system check
sudo svctrl --system enable early syslog dbus elogind getty@tty1 ...
```

Enable `early`, your services, and at least one getty.

## 4. Test boot

Boot once with `init=/usr/lib/init-supervisor/init` on the kernel command
line (edit it at your boot menu; with no menu, make a second boot entry
and use `efibootmgr --bootnext`). Your normal boot is unchanged.

```
svctrl                  # all running or done?
svctrl status <name>    # why it failed, with its output
svctrl timeline         # what started when
```

After a fix: `sudo svctrl reload && sudo svctrl start <name>`. No login
prompt: boot with `rescue` added for a shell before any service starts.

## 5. Make it permanent

1. Put `init=/usr/lib/init-supervisor/init` in your bootloader's saved
   config.
2. Point the power commands at svctrl. They belong to your old init, so
   note the owning package first (to restore them later), and expect a
   package update to put them back:

   ```
   for c in reboot poweroff halt shutdown; do
       sudo ln -sf "$(command -v svctrl)" "$(command -v $c)"
   done
   ```

Your old init stays installed, unused. Remove it with your package
manager if you want; what that takes is distro-specific.

**Arch-based (Artix):** `packaging/PKGBUILD` builds `init-supervisor-init`,
which does both steps through pacman and replaces the old init's packages.
Remove the old init's per-service packages first (`*-openrc`, `*-runit`,
...), since they depend on it.

To go back: remove `init=` and restore the power commands. If you removed
the old init, you reinstall it first, from your distro's rescue media if
the system won't boot.

## 6. User services (optional)

Your session's background programs, restarted on crash and stopped on
logout. Same format, in `~/.config/supervisor/`; enable with
`svctrl enable <name>` (no sudo). Drop any `-d`/`--daemon` flag. Examples
in `examples/user/`. Start it from your compositor instead of the
individual programs:

```
exec-once = supervisor --user --exit-with-parent                  # Hyprland
exec supervisor --user --exit-with-parent                         # sway
spawn-at-startup "supervisor" "--user" "--exit-with-compositor"   # niri
```

## systemd equivalents

| systemd                          | here                          |
|----------------------------------|-------------------------------|
| `systemctl start/stop/restart x` | `svctrl start/stop/restart x` |
| `systemctl status x`             | `svctrl status x`             |
| `systemctl enable/disable x`     | `svctrl enable/disable x`     |
| `systemctl daemon-reload`        | `svctrl reload`               |
| `systemctl --user ...`           | `svctrl ...` as your user     |
| `journalctl -u x`, `-f`          | `svctrl logs x`, `-f`         |
| `systemd-analyze blame`          | `svctrl timeline`             |
| `systemctl edit x`               | `svctrl edit x`               |

| Unit file                            | Service file                                  |
|--------------------------------------|-----------------------------------------------|
| `ExecStart=`                         | `run =`                                       |
| `Type=simple`, `exec`                | (default)                                     |
| `Type=oneshot`                       | `type = "oneshot"`                            |
| `Type=forking` + `PIDFile=`          | `type = "forking"` + `pidfile =`              |
| `Type=notify`                        | `ready = "notify"`                            |
| `Type=dbus`                          | `dbus-ready` wrapper + `ready = "fd:4"`       |
| `ListenStream=`, `ListenDatagram=`   | `listen =` (in the service file)              |
| `x.socket` enabled, `x.service` not  | `on-demand = true`, and enable it             |
| `SocketMode=`, `SocketGroup=`        | `listen-mode =`, `listen-group =`             |
| `Requires=` + `After=`               | `needs =`                                     |
| `Wants=` + `After=`                  | `wants =`                                     |
| `After=` alone                       | `after =`                                     |
| `Alias=`                             | `provides =`                                  |
| `WantedBy=multi-user.target`         | `svctrl enable`                               |
| `Restart=`                           | `restart =` (`on-failure`, `always`, `never`) |
| `RestartSec=`                        | `restart-delay =`                             |
| `Environment=`                       | `env = { KEY = "value" }`                     |
| `EnvironmentFile=`                   | `env-file =`                                  |
| `User=`, `Group=`                    | `user =`, `group =`                           |
| `WorkingDirectory=`                  | `working-dir =`                               |
| `ExecStop=`                          | `stop =`                                      |
| `KillSignal=`                        | `stop-signal =`                               |
| `TimeoutStartSec=`                   | `start-timeout =`                             |
| `TimeoutStopSec=`                    | `stop-timeout =`                              |
| `KillMode=process`                   | `stop-children = false`                       |
| `ExecReload=/bin/kill -HUP $MAINPID` | `reload-signal = "HUP"`                       |
| `WatchdogSec=`                       | `watchdog =`                                  |
| `MemoryMax=`                         | `memory-max =`                                |
| `CPUWeight=`                         | `cpu-weight =`                                |
| `TasksMax=`                          | `max-processes =`                             |
| `LimitNOFILE=`                       | `max-open-files =`                            |
| `Nice=`                              | `nice =`                                      |

Not supported: timers (use cron), `Accept=yes` sockets, sandboxing (wrap in
`bwrap`), `ExecStartPre=` (`sh -c 'first; exec program'`).
