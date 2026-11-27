#!/bin/sh
# Runs inside the VM as a service. Prints VMTEST PASS or VMTEST FAIL.
# The supervisor restarts during this test and would run it again; only run once.
[ -e /run/test-started ] && exit 0
touch /run/test-started
# Step out of the services cgroup and away from the supervisor's output pipe,
# so killing the supervisor below doesn't take this script with it.
echo $$ > /sys/fs/cgroup/cgroup.procs
exec > /dev/console 2>&1
fail() { echo "VMTEST FAIL: $*"; svctrl list; svctrl poweroff; exit 1; }
wait_for() { i=0; while ! sh -c "$1" >/dev/null 2>&1; do i=$((i+1)); [ $i -gt 100 ] && return 1; sleep 0.1; done; }

[ "$(cat /proc/1/comm)" = init ] || fail "PID 1 is not init"
[ "$(date +%Y)" -ge 2026 ] || fail "the clock is still in $(date +%Y)"
svctrl status console-check | grep -q done || fail "console service didn't finish"
svctrl list
wait_for "svctrl status crasher | grep -q 'gave up'" || fail "crasher never gave up"
svctrl status web | grep -q running || fail "web isn't running"
svctrl status web | grep -q memory || fail "no memory number (cgroups)"
wget -q -O - http://127.0.0.1:8080/ 2>/dev/null | grep -q hi || fail "web server not answering"
svctrl restart web || fail "restart web"
svctrl status nope 2>&1 | grep -q "no service" || fail "unknown service message"

svctrl start sshlike || fail "start sshlike"
wait_for "test -s /run/session" || fail "sshlike session didn't start"
svctrl stop sshlike || fail "stop sshlike"
kill -0 "$(cat /run/session)" || fail "stop-children = false still killed the session"
kill "$(cat /run/session)"

svctrl start hog --no-wait
wait_for "svctrl status hog | grep -q 'out of memory'" || fail "memory-max or the out-of-memory reason didn't work"

# A package update replaces init while it runs; shutdown should hand over.
cp /usr/bin/init /usr/bin/init.new && mv /usr/bin/init.new /usr/bin/init

logger hello-from-test
wait_for "grep -q hello-from-test /var/log/messages" || fail "syslog didn't get the message"

echo "--- killing the supervisor on purpose"
kill -9 $(pidof supervisor)
wait_for "svctrl status web | grep -q running" || fail "services didn't come back after the supervisor crash"
[ "$(pidof httpd | wc -w)" -eq 1 ] || fail "httpd runs more than once after the supervisor crash"

svctrl timeline
echo "VMTEST PASS"
svctrl poweroff
