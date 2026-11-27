# Parked ideas

Things considered and deliberately not built yet, with why, so they can be
revisited with the reasoning intact. Rule of thumb used so far: build it only
if only the supervisor can do it, or nearly everyone needs it.

## Keeping services running when the supervisor itself crashes

Right now init restarts the supervisor and services start fresh, including
login sessions: like being logged out, but the machine recovers by itself.
(For comparison: a dinit crash is a kernel panic; a systemd crash freezes
its manager until reboot.) Keeping services would need the new supervisor
to adopt them (cgroups make finding them easy; output pipes and readiness
state are the hard part). Not worth it unless the supervisor actually turns
out to crash.

## Small polish

- `svctrl status` could say "N processes left running" for services with
  `stop-children = false`.
- `svctrl reload <name>` only sends a signal; a `reload = "command"` setting
  could be added if a daemon needs one.
