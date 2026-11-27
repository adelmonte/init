#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Build and install init, supervisor and svctrl.
#
#   ./install.sh                  supervisor and svctrl to /usr/local/bin;
#                                 init and dbus-ready always go to
#                                 /usr/lib/init-supervisor/
#   PREFIX=/usr ./install.sh      install to /usr/bin
#   ./install.sh --power-links    also make reboot/poweroff/halt/shutdown in
#                                 that bin directory point at svctrl
#   DESTDIR=/tmp/pkg ./install.sh for packaging
#
# Installing does not change how your machine boots. See docs/guide.md
# for trying it and making it permanent.
set -eu

prefix=${PREFIX:-/usr/local}
dest=${DESTDIR:-}
links=no
for arg in "$@"; do
    case $arg in
        --power-links) links=yes ;;
        -h|--help) sed -n '3,14p' "$0"; exit 0 ;;
        *) echo "unknown option: $arg"; exit 2 ;;
    esac
done

cd "$(dirname "$0")"
# Build first as yourself (cargo build --release); as root this only builds
# if that hasn't been done.
if [ "$(id -u)" -ne 0 ] || [ ! -x target/release/init ]; then
    cargo build --release
fi

bin=$dest$prefix/bin
install -d "$bin"
install -m 755 target/release/supervisor target/release/svctrl "$bin/"
install -Dm755 target/release/init "$dest/usr/lib/init-supervisor/init"
install -Dm755 contrib/dbus-ready "$dest/usr/lib/init-supervisor/dbus-ready"
install -d "$dest/etc/supervisor/enabled" "$dest/etc/supervisor/user"

share=$dest$prefix/share
install -Dm644 man/svctrl.1 "$share/man/man1/svctrl.1"
for page in supervisor.8 init-supervisor.8; do install -Dm644 "man/$page" "$share/man/man8/$page"; done
for page in supervisor-service.5 supervisor-system.5; do install -Dm644 "man/$page" "$share/man/man5/$page"; done
install -Dm644 contrib/svctrl.bash "$share/bash-completion/completions/svctrl"
install -Dm644 contrib/svctrl.zsh "$share/zsh/site-functions/_svctrl"
install -Dm644 contrib/svctrl.fish "$share/fish/vendor_completions.d/svctrl.fish"

if [ $links = yes ]; then
    for name in reboot poweroff halt shutdown; do
        ln -sf "$prefix/bin/svctrl" "$bin/$name"
    done
fi

echo "Installed to $bin."
echo "Service files go in /etc/supervisor (examples in examples/)."
