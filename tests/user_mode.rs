// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end tests: run a real `supervisor --user` against throwaway
//! service files and drive it with `svctrl`, like a person would.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Env {
    dir: PathBuf,
    child: Option<Child>,
}

impl Env {
    fn new(test: &str) -> Env {
        let dir = std::env::temp_dir().join(format!("svtest-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("cfg/supervisor/enabled")).unwrap();
        std::fs::create_dir_all(dir.join("run")).unwrap();
        Env { dir, child: None }
    }

    fn service(&self, name: &str, text: &str) -> &Env {
        std::fs::write(self.dir.join(format!("cfg/supervisor/{name}.toml")), text).unwrap();
        self
    }

    fn enable(&self, name: &str) -> &Env {
        std::fs::write(self.dir.join(format!("cfg/supervisor/enabled/{name}")), "").unwrap();
        self
    }

    fn cmd(&self, bin: &str) -> Command {
        let mut c = Command::new(bin);
        c.env("XDG_CONFIG_HOME", self.dir.join("cfg"))
            .env("XDG_RUNTIME_DIR", self.dir.join("run"))
            .env("XDG_STATE_HOME", self.dir.join("state"))
            .env("SUPERVISOR_ROOT", self.dir.join("root"))
            .env("SUPERVISOR_NO_CGROUPS", "1")
            .env("NO_COLOR", "1")
            .env("TESTDIR", &self.dir);
        c
    }

    fn start(&mut self) {
        let child = self
            .cmd(env!("CARGO_BIN_EXE_supervisor"))
            .arg("--user")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.child = Some(child);
        let sock = self.dir.join("run/supervisor.sock");
        let t = Instant::now();
        while !sock.exists() {
            assert!(t.elapsed() < Duration::from_secs(5), "supervisor didn't start");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Run svctrl; returns (success, stdout + stderr).
    fn ctl(&self, args: &[&str]) -> (bool, String) {
        let out = self.cmd(env!("CARGO_BIN_EXE_svctrl")).arg("--user").args(args).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), text)
    }

    fn state(&self, name: &str) -> String {
        let (_, out) = self.ctl(&["status", name]);
        out.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("").to_string()
    }

    fn wait_state(&self, name: &str, want: &str) {
        let t = Instant::now();
        loop {
            let st = self.state(name);
            if st == want {
                return;
            }
            assert!(t.elapsed() < Duration::from_secs(10), "{name} is {st}, expected {want}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join(name)).unwrap_or_default()
    }

    /// SIGTERM the supervisor and wait for it to exit.
    fn shutdown(&mut self) {
        if let Some(mut c) = self.child.take() {
            unsafe { libc::kill(c.id() as i32, libc::SIGTERM) };
            let t = Instant::now();
            loop {
                if c.try_wait().unwrap().is_some() {
                    return;
                }
                assert!(t.elapsed() < Duration::from_secs(10), "supervisor didn't exit");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn needs_waits_for_ready_and_stops_in_reverse() {
    let mut e = Env::new("order");
    e.service(
        "db",
        r#"run = ["sh", "-c", "trap 'echo db-stop >> $TESTDIR/order; exit 0' TERM; sleep 0.3; echo db-ready >> $TESTDIR/order; echo x >&3; while :; do sleep 0.05; done"]
ready = "fd:3""#,
    )
    .service(
        "app",
        r#"run = ["sh", "-c", "echo app-start >> $TESTDIR/order; trap 'echo app-stop >> $TESTDIR/order; exit 0' TERM; while :; do sleep 0.05; done"]
needs = ["db"]"#,
    )
    .enable("app");
    e.start();
    e.wait_state("app", "running");
    assert_eq!(e.state("db"), "running");
    e.shutdown();
    assert_eq!(e.file("order"), "db-ready\napp-start\napp-stop\ndb-stop\n");
}

#[test]
fn start_reports_failure_with_output() {
    let mut e = Env::new("fail");
    e.service("bad", "run = \"sh -c 'echo boom; exit 4'\"\nrestart = \"never\"");
    e.start();
    let (ok, out) = e.ctl(&["start", "bad"]);
    assert!(!ok);
    assert!(out.contains("exited with code 4"), "{out}");
    assert!(out.contains("boom"), "{out}");
}

#[test]
fn missing_program_is_explained() {
    let mut e = Env::new("missing");
    e.service("ghost", "run = \"/nonexistent/prog\"");
    e.start();
    let (ok, out) = e.ctl(&["start", "ghost"]);
    assert!(!ok);
    assert!(out.contains("could not run /nonexistent/prog: No such file or directory"), "{out}");
}

#[test]
fn crash_loop_gives_up() {
    let mut e = Env::new("crash");
    e.service("crashy", "run = \"sh -c 'exit 1'\"\nrestart-delay = 0.05\nrestart-limit = 3")
        .enable("crashy");
    e.start();
    e.wait_state("crashy", "failed");
    let (_, out) = e.ctl(&["status", "crashy"]);
    assert!(out.contains("gave up after 3 restarts"), "{out}");
    assert!(out.contains("restarted 3 times"), "{out}");
}

#[test]
fn needed_service_failing_fails_dependents() {
    let mut e = Env::new("depfail");
    e.service("base", "run = \"sh -c 'exit 2'\"\nrestart = \"never\"")
        .service("top", "run = \"sleep 100\"\nneeds = [\"base\"]");
    e.start();
    let (ok, out) = e.ctl(&["start", "top"]);
    assert!(!ok);
    assert!(out.contains("base failed") || out.contains("needs base, which failed"), "{out}");
}

#[test]
fn wants_tolerates_failure() {
    let mut e = Env::new("wants");
    e.service("optional", "run = \"sh -c 'exit 2'\"\nrestart = \"never\"")
        .service("main", "run = \"sleep 100\"\nwants = [\"optional\"]");
    e.start();
    let (ok, out) = e.ctl(&["start", "main"]);
    assert!(ok, "{out}");
    assert_eq!(e.state("optional"), "failed");
}

#[test]
fn stop_takes_dependents_down_and_restart_brings_them_back() {
    let mut e = Env::new("restart");
    e.service("bus", "run = \"sleep 100\"")
        .service("audio", "run = \"sleep 100\"\nneeds = [\"bus\"]")
        .enable("audio");
    e.start();
    e.wait_state("audio", "running");

    let (ok, out) = e.ctl(&["restart", "bus"]);
    assert!(ok, "{out}");
    e.wait_state("audio", "running");

    let (ok, _) = e.ctl(&["stop", "bus"]);
    assert!(ok);
    assert_eq!(e.state("audio"), "stopped");
    let (_, out) = e.ctl(&["status", "audio"]);
    assert!(out.contains("stopped because bus was stopped"), "{out}");
}

#[test]
fn oneshot_and_group() {
    let mut e = Env::new("oneshot");
    e.service("setup", "type = \"oneshot\"\nrun = \"sh -c 'echo done > $TESTDIR/setup'\"")
        .service("everything", "needs = [\"setup\"]")
        .enable("everything");
    e.start();
    e.wait_state("everything", "done");
    assert_eq!(e.state("setup"), "done");
    assert_eq!(e.file("setup"), "done\n");
}

#[test]
fn notify_readiness() {
    if Command::new("python3").arg("-c").arg("pass").status().map(|s| !s.success()).unwrap_or(true) {
        eprintln!("skipping: needs python3");
        return;
    }
    let mut e = Env::new("notify");
    e.service(
        "talker",
        r#"run = ["python3", "-c", '''
import os, socket, time
time.sleep(0.2)
addr = os.environ['NOTIFY_SOCKET']
if addr.startswith('@'): addr = '\0' + addr[1:]
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.sendto(b'STATUS=all good\nREADY=1', addr)
time.sleep(100)
''']
ready = "notify"
start-timeout = 5"#,
    );
    e.start();
    let (ok, out) = e.ctl(&["start", "talker"]);
    assert!(ok, "{out}");
    let (_, out) = e.ctl(&["status", "talker"]);
    assert!(out.contains("says: all good"), "{out}");
}

#[test]
fn start_timeout_kills() {
    let mut e = Env::new("timeout");
    e.service("slow", "run = \"sleep 100\"\nready = \"fd:3\"\nstart-timeout = 0.3\nrestart = \"never\"");
    e.start();
    let (ok, out) = e.ctl(&["start", "slow"]);
    assert!(!ok);
    assert!(out.contains("was not ready after"), "{out}");
}

#[test]
fn file_readiness() {
    let mut e = Env::new("fileready");
    e.service(
        "maker",
        "run = \"sh -c 'sleep 0.2; touch $TESTDIR/sock; exec sleep 100'\"\nready = \"file:$TESTDIR/sock\"",
    );
    // `ready` doesn't expand variables, so write the real path in.
    let text = std::fs::read_to_string(e.dir.join("cfg/supervisor/maker.toml")).unwrap();
    let text = text.replace("file:$TESTDIR", &format!("file:{}", e.dir.display()));
    e.service("maker", &text);
    e.start();
    let (ok, out) = e.ctl(&["start", "maker"]);
    assert!(ok, "{out}");
}

#[test]
fn config_errors_are_short_and_helpful() {
    let mut e = Env::new("config");
    e.service("typo", "run = \"/bin/true\"\nnedds = [\"x\"]");
    e.start();
    let (ok, out) = e.ctl(&["start", "typo"]);
    assert!(!ok);
    assert!(out.contains("line 2: unknown setting `nedds` (did you mean `needs`?)"), "{out}");
    let (ok, out) = e.ctl(&["check"]);
    assert!(!ok);
    assert!(out.contains("problem typo"), "{out}");
}

#[test]
fn dependency_loop_is_detected() {
    let mut e = Env::new("loop");
    e.service("a", "run = \"sleep 100\"\nneeds = [\"b\"]")
        .service("b", "run = \"sleep 100\"\nneeds = [\"a\"]");
    e.start();
    let (ok, out) = e.ctl(&["start", "a"]);
    assert!(!ok);
    assert!(out.contains("dependency loop"), "{out}");
}

#[test]
fn templates() {
    let mut e = Env::new("template");
    e.service("echo@", "type = \"oneshot\"\nrun = \"sh -c 'echo {arg} >> $TESTDIR/args'\"");
    e.start();
    let (ok, out) = e.ctl(&["start", "echo@one", "echo@two"]);
    assert!(ok, "{out}");
    let args = e.file("args");
    assert!(args.contains("one") && args.contains("two"), "{args}");
}

#[test]
fn enable_disable_and_reload() {
    let mut e = Env::new("enable");
    e.start();
    let (ok, out) = e.ctl(&["enable", "later"]);
    assert!(!ok);
    assert!(out.contains("svctrl edit later"), "{out}");
    e.service("later", "run = \"sleep 100\"");
    let (ok, out) = e.ctl(&["reload"]);
    assert!(ok, "{out}");
    let (ok, out) = e.ctl(&["enable", "--now", "later"]);
    assert!(ok, "{out}");
    assert!(out.contains("will start at login"), "{out}");
    assert_eq!(e.state("later"), "running");
    assert!(Path::new(&e.dir.join("cfg/supervisor/enabled/later")).exists());
    let (ok, _) = e.ctl(&["disable", "--now", "later"]);
    assert!(ok);
    assert_eq!(e.state("later"), "stopped");
}

#[test]
fn forking_daemon_with_pidfile() {
    let mut e = Env::new("forking");
    let pidfile = e.dir.join("d.pid");
    e.service(
        "old",
        &format!(
            "type = \"forking\"\npidfile = \"{}\"\nrun = [\"sh\", \"-c\", \"sleep 100 & echo $! > {}\"]",
            pidfile.display(),
            pidfile.display()
        ),
    );
    e.start();
    let (ok, out) = e.ctl(&["start", "old"]);
    assert!(ok, "{out}");
    let pid: i32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
    let (_, out) = e.ctl(&["status", "old"]);
    assert!(out.contains(&format!("pid {pid}")), "{out}");
    let (ok, _) = e.ctl(&["stop", "old"]);
    assert!(ok);
    assert!(unsafe { libc::kill(pid, 0) } == -1, "daemon still alive");
}

#[test]
fn stop_kills_leftover_children() {
    let mut e = Env::new("leftovers");
    e.service("spawner", "run = [\"sh\", \"-c\", \"sleep 100 & echo $! > $TESTDIR/child; exec sleep 100\"]");
    e.start();
    let (ok, out) = e.ctl(&["start", "spawner"]);
    assert!(ok, "{out}");
    std::thread::sleep(Duration::from_millis(200));
    let child: i32 = e.file("child").trim().parse().unwrap();
    assert!(unsafe { libc::kill(child, 0) } == 0);
    e.ctl(&["stop", "spawner"]);
    std::thread::sleep(Duration::from_millis(100));
    assert!(unsafe { libc::kill(child, 0) } == -1, "child of stopped service still alive");
}

#[test]
fn logs_and_env() {
    let mut e = Env::new("logs");
    e.service("chatty", "run = \"sh -c 'echo hello $GREETING; exec sleep 100'\"");
    e.start();
    let (ok, _) = e.ctl(&["set-env", "GREETING=world"]);
    assert!(ok);
    e.ctl(&["start", "chatty"]);
    std::thread::sleep(Duration::from_millis(200));
    let (ok, out) = e.ctl(&["logs", "chatty"]);
    assert!(ok);
    assert!(out.contains("hello world"), "{out}");
}

#[test]
fn second_supervisor_refuses() {
    let mut e = Env::new("twice");
    e.start();
    let out = e.cmd(env!("CARGO_BIN_EXE_supervisor")).arg("--user").output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already running"));
}

#[test]
fn restart_chain_of_three() {
    let mut e = Env::new("chain");
    e.service("a", "run = \"sleep 100\"")
        .service("b", "run = \"sleep 100\"\nneeds = [\"a\"]")
        .service("c", "run = \"sleep 100\"\nneeds = [\"b\"]")
        .enable("c");
    e.start();
    e.wait_state("c", "running");
    let pid_of = |e: &Env, n: &str| {
        let (_, out) = e.ctl(&["status", n]);
        out.split("pid ").nth(1).and_then(|s| s.split_whitespace().next()).unwrap_or("").to_string()
    };
    let before = pid_of(&e, "c");
    let (ok, out) = e.ctl(&["restart", "a"]);
    assert!(ok, "{out}");
    e.wait_state("c", "running");
    assert_eq!(e.state("b"), "running");
    assert_ne!(pid_of(&e, "c"), before, "c should have been restarted too");
}

#[test]
fn stopping_a_wanted_service_leaves_the_wanter_running() {
    let mut e = Env::new("wantstop");
    e.service("extra", "run = \"sleep 100\"")
        .service("main", "run = \"sleep 100\"\nwants = [\"extra\"]")
        .enable("main");
    e.start();
    e.wait_state("main", "running");
    e.wait_state("extra", "running");
    let (ok, _) = e.ctl(&["stop", "extra"]);
    assert!(ok);
    assert_eq!(e.state("extra"), "stopped");
    assert_eq!(e.state("main"), "running");
}

#[test]
fn stop_waits_for_dependents_regardless_of_name_order() {
    // "db" sorts before "web", so db is looked at first; it must still wait.
    let mut e = Env::new("stoporder");
    e.service(
        "db",
        r#"run = ["sh", "-c", "trap 'echo db-stop >> $TESTDIR/order; exit 0' TERM; while :; do sleep 0.05; done"]"#,
    )
    .service(
        "web",
        r#"run = ["sh", "-c", "trap 'sleep 0.3; echo web-stop >> $TESTDIR/order; exit 0' TERM; while :; do sleep 0.05; done"]
needs = ["db"]"#,
    )
    .enable("web");
    e.start();
    e.wait_state("web", "running");
    let (ok, out) = e.ctl(&["stop", "db"]);
    assert!(ok, "{out}");
    e.wait_state("web", "stopped");
    assert_eq!(e.file("order"), "web-stop\ndb-stop\n");
}

#[test]
fn start_during_restart_does_not_get_stuck() {
    let mut e = Env::new("restartstart");
    e.service(
        "slowstop",
        r#"run = ["sh", "-c", "trap 'sleep 0.5; exit 0' TERM; while :; do sleep 0.05; done"]"#,
    )
    .service("app", "run = \"sleep 100\"\nneeds = [\"slowstop\"]");
    e.start();
    let (ok, _) = e.ctl(&["start", "slowstop"]);
    assert!(ok);
    let (ok, _) = e.ctl(&["restart", "slowstop", "--no-wait"]);
    assert!(ok);
    let (ok, out) = e.ctl(&["start", "app"]);
    assert!(ok, "{out}");
    assert_eq!(e.state("slowstop"), "running");
}

#[test]
fn starting_a_dependent_during_a_restart() {
    let mut e = Env::new("restartdep");
    e.service(
        "base",
        r#"run = ["sh", "-c", "trap 'sleep 0.4; exit 0' TERM; while :; do sleep 0.05; done"]"#,
    )
    .service("top", "run = \"sleep 100\"\nneeds = [\"base\"]");
    e.start();
    e.ctl(&["start", "base"]);
    e.ctl(&["restart", "base", "--no-wait"]);
    let (ok, out) = e.ctl(&["start", "top"]);
    assert!(ok, "{out}");
    e.wait_state("base", "running");
    e.wait_state("top", "running");
}

#[test]
fn forking_ignores_stale_pidfile_and_waits_for_late_one() {
    let mut e = Env::new("pidfiles");
    let pidfile = e.dir.join("late.pid");
    // A stale pidfile naming an unrelated live process (this test).
    std::fs::write(&pidfile, std::process::id().to_string()).unwrap();
    e.service(
        "late",
        &format!(
            "type = \"forking\"\npidfile = \"{p}\"\nrun = [\"sh\", \"-c\", \"(sleep 0.3; sh -c 'echo $$ > {p}; exec sleep 100') &\"]",
            p = pidfile.display()
        ),
    );
    e.start();
    let (ok, out) = e.ctl(&["start", "late"]);
    assert!(ok, "{out}");
    let pid: i32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
    assert_ne!(pid, std::process::id() as i32);
    e.ctl(&["stop", "late"]);
}

#[test]
fn broken_edit_keeps_running_service_settings() {
    let mut e = Env::new("brokenedit");
    e.service(
        "svc",
        r#"run = ["sh", "-c", "while :; do sleep 0.05; done"]
stop = ["sh", "-c", "echo custom-stop > $TESTDIR/stopped; kill $MAINPID"]"#,
    );
    e.start();
    e.ctl(&["start", "svc"]);
    e.service("svc", "run = \"/bin/true\"\nthis-is-wrong = 1");
    let (_, out) = e.ctl(&["reload"]);
    assert!(out.contains("Reloaded"), "{out}");
    let (_, out) = e.ctl(&["status", "svc"]);
    assert!(out.contains("keeps the old settings"), "{out}");
    let (ok, _) = e.ctl(&["stop", "svc"]);
    assert!(ok);
    assert_eq!(e.file("stopped"), "custom-stop\n");
}

#[test]
fn closing_ready_fd_without_ready_fails_fast() {
    let mut e = Env::new("readyeof");
    e.service("quiet", "run = \"sh -c 'exec 3>&-; sleep 100'\"\nready = \"fd:3\"\nrestart = \"never\"");
    e.start();
    let t = Instant::now();
    let (ok, out) = e.ctl(&["start", "quiet"]);
    assert!(!ok);
    assert!(out.contains("closed fd 3 without saying it was ready"), "{out}");
    assert!(t.elapsed() < Duration::from_secs(5));
}

#[test]
fn saying_ready_twice_is_fine() {
    let mut e = Env::new("readytwice");
    e.service("chatty", r#"run = ["sh", "-c", "echo ready >&3; sleep 0.3; echo ready >&3; exec sleep 100"]
ready = "fd:3"
restart = "never""#);
    e.start();
    let (ok, out) = e.ctl(&["start", "chatty"]);
    assert!(ok, "{out}");
    std::thread::sleep(Duration::from_millis(800));
    e.wait_state("chatty", "running");
    let (_, out) = e.ctl(&["status", "chatty"]);
    assert!(!out.contains("SIGPIPE"), "{out}");
}

#[test]
fn a_deleted_service_leaves_the_list_once_stopped() {
    let mut e = Env::new("deleted");
    e.service("old", "run = \"sleep 100\"");
    e.service("broken", "run = \"false\"\nrestart = \"never\"");
    e.service("kept", "run = \"sleep 100\"");
    e.start();
    let (ok, out) = e.ctl(&["start", "old"]);
    assert!(ok, "{out}");
    e.ctl(&["start", "broken"]);
    std::fs::remove_file(e.dir.join("cfg/supervisor/old.toml")).unwrap();
    std::fs::remove_file(e.dir.join("cfg/supervisor/broken.toml")).unwrap();
    e.ctl(&["reload"]);
    let (_, out) = e.ctl(&["list"]);
    assert!(out.contains("old"), "still running, so still listed: {out}");
    e.ctl(&["stop", "old"]);
    let (ok, out) = e.ctl(&["reload"]);
    assert!(ok && !out.contains("problems"), "{out}");
    let (_, out) = e.ctl(&["list"]);
    assert!(!out.contains("old") && !out.contains("broken") && out.contains("kept"), "{out}");
}

#[test]
fn groups_are_labelled() {
    let mut e = Env::new("groups");
    e.service("a", "run = \"sleep 100\"");
    e.service("b", "run = \"sleep 100\"");
    e.service("desk", "description = \"My desktop\"\nneeds = [\"a\"]\nwants = [\"b\"]");
    e.start();
    let (ok, out) = e.ctl(&["start", "desk"]);
    assert!(ok, "{out}");
    let (_, out) = e.ctl(&["list"]);
    assert!(out.contains("group of 2: My desktop"), "{out}");
    let (_, out) = e.ctl(&["status", "desk"]);
    assert!(out.contains("a group: runs nothing itself"), "{out}");
}

#[test]
fn idle_connections_from_a_user_dont_block_svctrl() {
    let mut e = Env::new("flood");
    e.service("x", "run = \"sleep 100\"");
    e.start();
    let sock = e.dir.join("run/supervisor.sock");
    let _held: Vec<_> = (0..300).filter_map(|_| std::os::unix::net::UnixStream::connect(&sock).ok()).collect();
    // These all come from the supervisor's own user (or root), so only the
    // total cap applies; svctrl must still get through.
    let (ok, out) = e.ctl(&["start", "x"]);
    assert!(ok, "{out}");
}

#[test]
fn new_supervisor_stops_what_a_crashed_one_left() {
    let mut e = Env::new("crashleft");
    e.service("daemon", r#"run = ["sh", "-c", "echo $$ >> $TESTDIR/pids; exec sleep 1000"]"#).enable("daemon");
    e.start();
    e.wait_state("daemon", "running");
    // Crash the supervisor: its daemon keeps running, unwatched.
    let mut c = e.child.take().unwrap();
    c.kill().unwrap();
    c.wait().unwrap();
    let first: i32 = e.file("pids").trim().parse().unwrap();
    assert_eq!(unsafe { libc::kill(first, 0) }, 0, "daemon should outlive the crash");

    let _ = std::fs::remove_file(e.dir.join("run/supervisor.sock"));
    e.start();
    e.wait_state("daemon", "running");
    let alive = |p: i32| {
        std::fs::read_to_string(format!("/proc/{p}/stat")).is_ok_and(|s| !s.contains(") Z "))
    };
    let t = Instant::now();
    while alive(first) {
        assert!(t.elapsed() < Duration::from_secs(5), "the old daemon is still running: started twice");
        std::thread::sleep(Duration::from_millis(50));
    }
    while e.file("pids").lines().count() < 2 {
        assert!(t.elapsed() < Duration::from_secs(5), "the daemon wasn't started again");
        std::thread::sleep(Duration::from_millis(20));
    }
    e.shutdown();
}

#[test]
fn stop_children_false_leaves_sessions_running() {
    let mut e = Env::new("keepkids");
    // Like sshd: the session is in its own process group, started by the daemon.
    e.service(
        "sshd",
        r#"run = ["sh", "-c", "setsid sh -c 'echo $$ > $TESTDIR/session; exec sleep 1000' & exec sleep 1000"]
stop-children = false"#,
    );
    e.start();
    assert!(e.ctl(&["start", "sshd"]).0);
    let t = Instant::now();
    while e.file("session").is_empty() {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(20));
    }
    let session: i32 = e.file("session").trim().parse().unwrap();
    assert!(e.ctl(&["stop", "sshd"]).0);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(unsafe { libc::kill(session, 0) }, 0, "the session was killed");
    unsafe { libc::kill(session, libc::SIGKILL) };
    e.shutdown();
}

fn has_python() -> bool {
    Command::new("python3").arg("-c").arg("pass").status().is_ok_and(|s| s.success())
}

#[test]
fn override_files_replace_settings() {
    let mut e = Env::new("override");
    e.service("greeter", r#"run = ["sh", "-c", "echo packaged > $TESTDIR/said; exec sleep 100"]"#);
    let d = e.dir.join("cfg/supervisor/greeter.d");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("override.toml"), r#"run = ["sh", "-c", "echo mine > $TESTDIR/said; exec sleep 100"]"#).unwrap();
    e.start();
    assert!(e.ctl(&["start", "greeter"]).0);
    let t = Instant::now();
    while e.file("said").is_empty() {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(e.file("said"), "mine\n");
    let (_, out) = e.ctl(&["status", "greeter"]);
    assert!(out.contains("greeter.d/override.toml"), "{out}");
    // A mistake in an override names the file and line.
    std::fs::write(d.join("override.toml"), "nedds = []").unwrap();
    let (ok, out) = e.ctl(&["check", "greeter"]);
    assert!(!ok);
    assert!(out.contains("override.toml: line 1") && out.contains("did you mean `needs`"), "{out}");
}

#[test]
fn provides_picks_the_enabled_service() {
    let mut e = Env::new("provides");
    e.service("wired", "run = \"sleep 100\"\nprovides = [\"network\"]")
        .service("wireless", "run = \"sleep 100\"\nprovides = [\"network\"]")
        .service("browser", "run = \"sleep 100\"\nneeds = [\"network\"]")
        .enable("wireless")
        .enable("browser");
    e.start();
    e.wait_state("browser", "running");
    assert_eq!(e.state("wireless"), "running");
    assert_eq!(e.state("wired"), "stopped");
    let (_, out) = e.ctl(&["status", "browser"]);
    assert!(out.contains("needs: wireless"), "{out}");
}

#[test]
fn provides_with_two_candidates_and_none_enabled_explains() {
    let mut e = Env::new("provides2");
    e.service("wired", "run = \"sleep 100\"\nprovides = [\"network\"]")
        .service("wireless", "run = \"sleep 100\"\nprovides = [\"network\"]")
        .service("browser", "run = \"sleep 100\"\nneeds = [\"network\"]");
    e.start();
    let (ok, out) = e.ctl(&["start", "browser"]);
    assert!(!ok);
    assert!(out.contains("several services provide network"), "{out}");
}

#[test]
fn give_up_codes_stop_restarts() {
    let mut e = Env::new("giveup");
    e.service("bad", "run = \"sh -c 'exit 78'\"\ngive-up-codes = [78]\nrestart-delay = 0.05");
    e.start();
    e.ctl(&["start", "bad", "--no-wait"]);
    e.wait_state("bad", "failed");
    let (_, out) = e.ctl(&["status", "bad"]);
    assert!(out.contains("shouldn't be restarted") && !out.contains("restarted 1"), "{out}");
}

#[test]
fn restart_delays_grow() {
    let mut e = Env::new("backoff");
    e.service(
        "flaky",
        "run = \"sh -c 'date +%s.%N >> $TESTDIR/starts; exit 1'\"\nrestart-delay = 0.1\nrestart-delay-max = 5\nrestart-limit = 0",
    );
    e.start();
    e.ctl(&["start", "flaky", "--no-wait"]);
    let t = Instant::now();
    while e.file("starts").lines().count() < 4 {
        assert!(t.elapsed() < Duration::from_secs(10), "only {} starts", e.file("starts").lines().count());
        std::thread::sleep(Duration::from_millis(20));
    }
    let times: Vec<f64> = e.file("starts").lines().map(|l| l.parse().unwrap()).collect();
    let gaps: Vec<f64> = times.windows(2).map(|w| w[1] - w[0]).collect();
    // 0.1, 0.2, 0.4 seconds apart (plus a little start-up time).
    assert!(gaps[2] > gaps[0] * 2.5, "gaps don't grow: {gaps:?}");
}

#[test]
fn watchdog_restarts_a_hung_daemon() {
    if !has_python() {
        return;
    }
    let mut e = Env::new("watchdog");
    e.service(
        "hangs",
        r#"run = ["python3", "-c", '''
import os, socket, time
addr = os.environ['NOTIFY_SOCKET']
if addr.startswith('@'): addr = '\0' + addr[1:]
assert os.environ['WATCHDOG_USEC'] == '400000'
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.sendto(b'READY=1', addr)
for i in range(3):
    time.sleep(0.1)
    s.sendto(b'WATCHDOG=1', addr)
time.sleep(100)
''']
ready = "notify"
watchdog = 0.4
restart = "never""#,
    );
    e.start();
    assert!(e.ctl(&["start", "hangs"]).0);
    e.wait_state("hangs", "failed");
    let (_, out) = e.ctl(&["status", "hangs"]);
    assert!(out.contains("stopped responding"), "{out}");
}

#[test]
fn slow_start_can_ask_for_more_time() {
    if !has_python() {
        return;
    }
    let mut e = Env::new("extend");
    e.service(
        "slow",
        r#"run = ["python3", "-c", '''
import os, socket, time
addr = os.environ['NOTIFY_SOCKET']
if addr.startswith('@'): addr = '\0' + addr[1:]
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.sendto(b'EXTEND_TIMEOUT_USEC=3000000', addr)
time.sleep(0.8)
s.sendto(b'READY=1', addr)
time.sleep(100)
''']
ready = "notify"
start-timeout = 0.4"#,
    );
    e.start();
    let (ok, out) = e.ctl(&["start", "slow"]);
    assert!(ok, "{out}");
}

#[test]
fn reload_sends_the_reload_signal() {
    let mut e = Env::new("reloadsig");
    e.service(
        "daemon",
        r#"run = ["sh", "-c", "trap 'echo reloaded >> $TESTDIR/log' HUP; while :; do sleep 0.05; done"]
reload-signal = "HUP""#,
    )
    .service("plain", "run = \"sleep 100\"");
    e.start();
    assert!(e.ctl(&["start", "daemon", "plain"]).0);
    let (ok, out) = e.ctl(&["reload", "daemon"]);
    assert!(ok, "{out}");
    let t = Instant::now();
    while !e.file("log").contains("reloaded") {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(e.state("daemon"), "running");
    let (ok, out) = e.ctl(&["reload", "plain"]);
    assert!(!ok && out.contains("reload-signal"), "{out}");
    // With no names, reload still re-reads the service files.
    let (ok, out) = e.ctl(&["reload"]);
    assert!(ok && out.contains("Reloaded"), "{out}");
}

#[test]
fn garbage_on_the_control_socket_does_no_harm() {
    use std::io::Write;
    let mut e = Env::new("garbage");
    e.service("x", "run = \"sleep 100\"");
    e.start();
    let sock = e.dir.join("run/supervisor.sock");
    let mut seed: u64 = 0x2545F4914F6CDD1D;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let samples: Vec<Vec<u8>> = vec![
        b"\n".to_vec(),
        b"{}\n".to_vec(),
        b"{\"cmd\":\"start\"}\n".to_vec(),
        b"{\"cmd\":\"start\",\"names\":[1,2],\"wait\":\"yes\"}\n".to_vec(),
        b"{\"cmd\":\"logs\",\"name\":\"x\",\"lines\":18446744073709551615,\"follow\":false}\n".to_vec(),
        b"{\"cmd\":\"status\",\"names\":[\"../../etc/passwd\",\"\\u0000\",\"a@\"]}\n".to_vec(),
        vec![0xff, 0xfe, b'\n'],
        vec![b'{'; 100_000],
    ];
    for round in 0..200 {
        let Ok(mut c) = std::os::unix::net::UnixStream::connect(&sock) else { continue };
        let data = if round < samples.len() {
            samples[round].clone()
        } else {
            (0..(next() % 300)).map(|_| next() as u8).chain(*b"\n").collect()
        };
        let _ = c.write_all(&data);
    }
    let (ok, out) = e.ctl(&["start", "x"]);
    assert!(ok, "supervisor didn't survive: {out}");
}

#[test]
fn finished_oneshots_hold_back_a_cascade() {
    let mut e = Env::new("cascade");
    e.service("devd", "run = \"sleep 100\"");
    e.service("setup", "type = \"oneshot\"\nrun = \"true\"\nneeds = [\"devd\"]");
    e.service("app", "run = \"sleep 100\"\nneeds = [\"setup\"]");
    e.start();
    let (ok, out) = e.ctl(&["start", "app"]);
    assert!(ok, "{out}");
    let (ok, _) = e.ctl(&["restart", "devd"]);
    assert!(ok);
    let (ok, _) = e.ctl(&["stop", "devd"]);
    assert!(ok);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(e.state("setup"), "done");
    assert_eq!(e.state("app"), "running");
}

#[test]
fn timeline_keeps_the_first_start_after_a_restart() {
    let mut e = Env::new("timeline");
    e.service("a", "run = \"sleep 100\"");
    e.service("b", "run = \"sleep 100\"");
    e.start();
    let (ok, _) = e.ctl(&["start", "a", "b"]);
    assert!(ok);
    std::thread::sleep(Duration::from_millis(1200));
    let (ok, _) = e.ctl(&["restart", "a"]);
    assert!(ok);
    let (_, out) = e.ctl(&["timeline"]);
    let order: Vec<&str> = out.lines().filter_map(|l| l.split_whitespace().nth(1)).filter(|n| *n == "a" || *n == "b").collect();
    assert_eq!(order.first(), Some(&"a"), "{out}");
    assert!(!out.contains("+1."), "a restart moved the timeline: {out}");
}

#[test]
fn exit_with_compositor_stops_services_when_the_display_closes() {
    let e = Env::new("compositor");
    e.service("app", "run = \"sleep 100\"\nstop = \"sh -c 'echo stopped > $TESTDIR/stopped; kill $MAINPID'\"").enable("app");
    let listener = std::os::unix::net::UnixListener::bind(e.dir.join("run/wayland-test")).unwrap();
    let mut child = e
        .cmd(env!("CARGO_BIN_EXE_supervisor"))
        .args(["--user", "--exit-with-compositor"])
        .env("WAYLAND_DISPLAY", "wayland-test")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let (conn, _) = listener.accept().unwrap();
    let t = Instant::now();
    while e.state("app") != "running" {
        assert!(t.elapsed() < Duration::from_secs(5), "app never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(conn);
    drop(listener);
    let t = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "{status}");
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(10), "supervisor didn't exit with the compositor");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(e.file("stopped"), "stopped\n", "app wasn't stopped in order");
}

#[test]
fn exit_with_compositor_needs_a_display() {
    let e = Env::new("nodisplay");
    let out = e
        .cmd(env!("CARGO_BIN_EXE_supervisor"))
        .args(["--user", "--exit-with-compositor"])
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("WAYLAND_DISPLAY"));
}

/// Writes what a socket-activated program sees: LISTEN_PID matches its pid,
/// how many fds, their names, and what fd 3 is.
const SHOW_LISTEN: &str = r#"{ [ "$LISTEN_PID" = $$ ] && echo pid-ok; echo "$LISTEN_FDS $LISTEN_FDNAMES"; readlink /proc/$$/fd/3 | cut -c1-7; }"#;

#[test]
fn listen_passes_sockets_and_keeps_them_across_restarts() {
    let mut e = Env::new("listen");
    let sock = e.dir.join("run/app.sock");
    e.service(
        "app",
        &format!(
            "run = [\"sh\", \"-c\", '''{SHOW_LISTEN} > $TESTDIR/seen; readlink /proc/$$/fd/3 >> $TESTDIR/inodes; exec sleep 100''']\nlisten = [\"{}\", \"@svtest-{}\"]",
            sock.display(),
            std::process::id()
        ),
    );
    e.start();
    let (ok, out) = e.ctl(&["start", "app"]);
    assert!(ok, "{out}");
    let t = Instant::now();
    while !e.file("seen").contains("socket") {
        assert!(t.elapsed() < Duration::from_secs(5), "{}", e.file("seen"));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(e.file("seen"), "pid-ok\n2 app:app\nsocket:\n");
    assert!(sock.exists());
    let (_, out) = e.ctl(&["status", "app"]);
    assert!(out.contains(&format!("listens on: {}, @svtest-", sock.display())), "{out}");

    let (ok, _) = e.ctl(&["restart", "app"]);
    assert!(ok);
    let t = Instant::now();
    while e.file("inodes").lines().count() < 2 {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(20));
    }
    let inodes: Vec<String> = e.file("inodes").lines().map(String::from).collect();
    assert_eq!(inodes[0], inodes[1], "the socket was reopened on restart");

    let (ok, _) = e.ctl(&["stop", "app"]);
    assert!(ok);
    assert!(!sock.exists(), "socket file left behind");
}

#[test]
fn on_demand_starts_on_the_first_connection_and_must_take_it() {
    let mut e = Env::new("ondemand");
    let sock = e.dir.join("run/od.sock");
    e.service(
        "od",
        &format!(
            "run = [\"sh\", \"-c\", '''echo started >> $TESTDIR/runs; sleep 0.3''']\nlisten = [\"{}\"]\non-demand = true\nrestart-delay = 0.1\nrestart-limit = 2",
            sock.display()
        ),
    )
    .enable("od");
    e.start();
    e.wait_state("od", "listening");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(e.file("runs"), "", "started without a connection");

    let _conn = std::os::unix::net::UnixStream::connect(&sock).unwrap();
    e.wait_state("od", "running");
    // It never accepts the connection, so it would be started forever:
    // that counts as a failure, and the restart limit ends it.
    e.wait_state("od", "failed");
    let (_, out) = e.ctl(&["status", "od"]);
    assert!(out.contains("without taking the waiting connection"), "{out}");
    assert_eq!(e.file("runs"), "started\nstarted\nstarted\n");
    assert!(std::os::unix::net::UnixStream::connect(&sock).is_err(), "socket still open after failing");
}

#[test]
fn on_demand_program_answers_the_waiting_connection() {
    if Command::new("python3").arg("-c").arg("pass").status().map(|s| !s.success()).unwrap_or(true) {
        eprintln!("skipping: needs python3");
        return;
    }
    let mut e = Env::new("ondemand-tcp");
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    e.service(
        "echo",
        &format!(
            r#"run = ["python3", "-c", '''
import os, socket
assert os.environ["LISTEN_PID"] == str(os.getpid())
s = socket.socket(fileno=3)
c, _ = s.accept()
c.sendall(b"hello from " + os.environ["LISTEN_FDNAMES"].encode())
''']
listen = ["127.0.0.1:{port}"]
on-demand = true"#
        ),
    )
    .enable("echo");
    e.start();
    e.wait_state("echo", "listening");
    use std::io::Read;
    let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut got = String::new();
    c.read_to_string(&mut got).unwrap();
    assert_eq!(got, "hello from echo");
    // It exits once it has answered; that's not a failure.
    e.wait_state("echo", "listening");
    let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut got = String::new();
    c.read_to_string(&mut got).unwrap();
    assert_eq!(got, "hello from echo");
    let (_, out) = e.ctl(&["status", "echo"]);
    assert!(!out.contains("restarted"), "{out}");
}
