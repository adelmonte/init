# Changelog

## 0.1.8

- The system supervisor keeps a record of boot and shutdown: `/var/log/boot.log`
  (what started, failed and was retried; the boot before stays as
  `boot.previous.log`) and `/var/log/shutdown.log` for the last shutdown or
  restart. They list every service, whatever the console showed.

## 0.1.7

- `dbus-ready` waits with `bus wait` when bus-daemon's `bus` tool is installed.
  Without it, it uses `dbus-send` as before.

## 0.1.6

- `svctrl status` and `svctrl list` show the right "starts at login/boot"
  right after `svctrl enable` or `disable`. The supervisor read the enabled
  directory only at startup and on `svctrl reload`, so they showed the old
  state until then.

## 0.1.5

Renamed to init-sv (github.com/adelmonte/init-sv). Nothing else changed.

- Packages: `init-sv` and `init-sv-init`; they replace `init-supervisor` and
  `init-supervisor-init`.
- `init` and `dbus-ready` are now in `/usr/lib/init-sv/`: update `init=` on
  the kernel command line and any `dbus-ready` paths in your service files.
- The saved clock moved to `/var/lib/init-sv/clock`.

## 0.1.4

First release.

- `init`, `supervisor` and `svctrl`: boot, run services in dependency order,
  restart them when they crash, shut down in order.
- Socket activation: `listen` opens a service's sockets (files, TCP, UDP)
  and passes them with systemd's LISTEN_FDS; `on-demand` starts the program
  on the first connection.
- The clock is set forward at boot if it's behind the last shutdown (for
  machines without a clock battery).
- A user supervisor for login services, ended with the session
  (`--exit-with-parent`, or `--exit-with-compositor` for niri).
- Example service files for a complete boot on Arch-style systems without
  systemd, and a getting-started guide (`docs/guide.md`).
- Packages for Arch: `init-supervisor`, and `init-supervisor-init` to make it
  the system's init.
