#!/bin/sh
# Boot init + supervisor + svctrl as a real PID 1 in a small QEMU VM and run
# the checks in test.sh. Needs: qemu-system-x86_64, a static busybox, the
# x86_64-unknown-linux-musl Rust target, and a kernel image.
#
#   test/vm/run.sh [path/to/vmlinuz]     (default: /boot/vmlinuz-linux)
#
# Uses 256 MB of RAM. Exits 0 if the VM printed VMTEST PASS and powered off.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
kernel=${1:-${KERNEL:-/boot/vmlinuz-linux}}
build=$here/build
[ -f "$kernel" ] || { echo "no kernel at $kernel; pass one as the first argument"; exit 2; }

cd "$root"
cargo build --release --target x86_64-unknown-linux-musl -q
bin=$root/target/x86_64-unknown-linux-musl/release

rm -rf "$build"
fs=$build/fs
mkdir -p "$fs/usr/bin" "$fs/bin" "$fs/etc/supervisor/enabled" "$fs/root" "$fs/tmp" "$fs/var"
cp "$bin/init" "$bin/supervisor" "$bin/svctrl" "$fs/usr/bin/"
ln -s svctrl "$fs/usr/bin/poweroff"
ln -s svctrl "$fs/usr/bin/reboot"
busybox=$(command -v busybox)
cp "$busybox" "$fs/bin/busybox"
for applet in $("$busybox" --list); do
    [ -e "$fs/bin/$applet" ] || [ -e "$fs/usr/bin/$applet" ] || ln -s busybox "$fs/bin/$applet"
done
ln -s bin "$fs/sbin"
cp "$here"/services/*.toml "$fs/etc/supervisor/"
cp "$here/system.toml" "$fs/etc/supervisor/system.toml"
cp "$here/test.sh" "$fs/test.sh"
touch "$fs/etc/supervisor/enabled/test-runner"
echo "root:x:0:0:root:/root:/bin/sh" > "$fs/etc/passwd"
echo "root:x:0:" > "$fs/etc/group"

(cd "$fs" && find . | cpio -o -H newc --quiet | gzip -1) > "$build/initramfs.gz"

kvm=""
[ -w /dev/kvm ] && kvm="-enable-kvm -cpu host"
log=$build/console.log
set +e
# The clock starts in 2000, like a board without a clock battery.
timeout 120 qemu-system-x86_64 $kvm -m 256M -smp 2 -nographic -no-reboot -rtc base=2000-01-01 \
    -kernel "$kernel" -initrd "$build/initramfs.gz" \
    -append "console=ttyS0 rdinit=/usr/bin/init quiet panic=-1" \
    -nic none > "$log" 2>&1
status=$?
set -e
cat "$log"
echo "-----"
if [ $status -ne 0 ]; then
    echo "VM did not power off cleanly (qemu exit $status)"; exit 1
fi
grep -q "VMTEST PASS" "$log" || { echo "VM checks failed"; exit 1; }
grep -q "init: the clock was behind" "$log" || { echo "init didn't set the clock forward"; exit 1; }
grep -q "init: powering off." "$log" || { echo "init never reached power off"; exit 1; }
grep -q "CONSOLE-SERVICE-OK" "$log" || { echo "console service had no terminal"; exit 1; }
grep -q "\[  ok  \]" "$log" && { echo "messages = problems still printed ok lines"; exit 1; }
grep -q "crasher" "$log" || { echo "messages = problems hid a failing service"; exit 1; }
grep -q "handing over to the new one" "$log" || { echo "init didn't hand over to the updated init"; exit 1; }
echo "VM test passed: booted, ran checks, shut down cleanly."
