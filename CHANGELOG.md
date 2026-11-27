# Changelog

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
