//! `php`, `composer`, `doctor`, `use` and `up` must all run the same PHP and report its real
//! version. Regression: a minimal downloaded build (`php/php-8.4.19`) next to a full
//! hand-installed one (`bin/php-8.4`) made each command pick on its own.
#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// A shell script that answers the few PHP invocations CleanServe makes.
fn fake_php(path: &Path, version: &str, modules: &[&str]) {
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "-c" ]; then shift 2; fi
case "$1" in
  -m) printf '%s\n' '[PHP Modules]' {modules} ;;
  -n) printf '%s' '{version}' ;;
  -S) echo "$0 ${{2##*:}}" > "$FAKE_PHP_SERVED"; exec sleep 30 ;;
  *) echo "ran {version}: $0 $*" ;;
esac
"#,
        modules = modules.join(" "),
    );
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

struct Sandbox {
    tmp: tempfile::TempDir,
    project: PathBuf,
}

impl Sandbox {
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cleanserve"));
        cmd.args(args)
            .current_dir(&self.project)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.tmp.path().join("user"))
            .env("CLEANSERVE_HOME", self.tmp.path().join("home"))
            .env("FAKE_PHP_SERVED", self.tmp.path().join("served"));
        cmd
    }

    fn stdout(&self, args: &[&str]) -> String {
        let out = self.command(args).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "{args:?} failed: {stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        stdout
    }
}

#[test]
fn every_command_runs_the_same_php_and_reports_its_real_version() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let minimal = home.join("php/php-8.4.19/linux-x64/php-8.4.19");
    let full = home.join("bin/php-8.4/php");
    fake_php(&minimal, "8.4.19", &["Core", "date", "json"]);
    fake_php(
        &full,
        "8.4.23",
        &[
            "ctype",
            "filter",
            "hash",
            "json",
            "mbstring",
            "openssl",
            "Phar",
            "session",
            "tokenizer",
        ],
    );

    let project = tmp.path().join("project");
    std::fs::create_dir_all(project.join("public")).unwrap();
    std::fs::create_dir_all(tmp.path().join("user")).unwrap();
    std::fs::write(project.join("public/index.php"), "<?php\n").unwrap();
    // Picked up by `cleanserve composer`, so nothing is downloaded.
    std::fs::write(project.join("composer.phar"), "").unwrap();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    std::fs::write(
        project.join("cleanserve.json"),
        format!(
            r#"{{"name":"t","engine":{{"php":"8.4"}},"server":{{"root":"public/","port":{port}}}}}"#
        ),
    )
    .unwrap();
    let sandbox = Sandbox { tmp, project };
    let full = full.to_str().unwrap();

    let php = sandbox.stdout(&["php", "script.php"]);
    assert!(
        php.contains(&format!("ran 8.4.23: {full} script.php")),
        "{php}"
    );

    let composer = sandbox.stdout(&["composer", "--version"]);
    assert!(
        composer.contains("Running Composer with PHP 8.4.23"),
        "{composer}"
    );
    assert!(
        composer.contains(&format!("ran 8.4.23: {full} composer.phar --version")),
        "{composer}"
    );

    let doctor = sandbox.stdout(&["doctor"]);
    assert!(doctor.contains(&format!("PHP 8.4.23 ({full})")), "{doctor}");
    assert!(
        doctor.contains("composer.phar with the project PHP"),
        "{doctor}"
    );

    let used = sandbox.stdout(&["use", "8.4"]);
    assert!(used.contains("8.4.23"), "{used}");

    let (log, served) = run_up(&sandbox);
    assert!(log.contains("PHP 8.4.23 worker"), "{log}");
    assert_eq!(served, full, "server started a different PHP");
}

/// Start `cleanserve up` until it is ready; returns its log and the PHP it served with.
fn run_up(sandbox: &Sandbox) -> (String, String) {
    let served_file = sandbox.tmp.path().join("served");
    let mut server = sandbox
        .command(&["up", "--no-tui", "--http-only"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let stdout = server.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });

    // The fake PHP cannot listen, so accept the readiness probe on its behalf.
    let deadline = Instant::now() + Duration::from_secs(20);
    let (served, _listener) = loop {
        let text = std::fs::read_to_string(&served_file).unwrap_or_default();
        if let Some((binary, port)) = text.trim().rsplit_once(' ') {
            let listener = TcpListener::bind(("127.0.0.1", port.parse::<u16>().unwrap())).unwrap();
            break (binary.to_string(), listener);
        }
        assert!(Instant::now() < deadline, "PHP worker was never started");
        std::thread::sleep(Duration::from_millis(20));
    };

    let mut log = String::new();
    while !log.contains("CleanServe running at") {
        match rx.recv_timeout(Duration::from_secs(20)) {
            Ok(line) => log.push_str(&(line + "\n")),
            Err(_) => break,
        }
    }

    // Ctrl+C, so the server also stops its PHP worker.
    let _ = Command::new("sh")
        .args(["-c", &format!("kill -INT {}", server.id())])
        .status();
    let _ = server.wait();
    (log, served)
}
