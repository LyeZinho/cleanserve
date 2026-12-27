//! Browsers resolve `localhost` to `::1` as well as `127.0.0.1`. Regression: `up` only checked
//! IPv4, announced `http://localhost:8080`, and the browser reached whatever else was already
//! listening on `[::1]:8080`.
#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// A shell script that answers the few PHP invocations `up` makes.
const FAKE_PHP: &str = r#"#!/bin/sh
if [ "$1" = "-c" ]; then shift 2; fi
case "$1" in
  -m) printf '%s\n' '[PHP Modules]' ctype filter hash json mbstring openssl Phar session tokenizer ;;
  -n) printf '%s' '8.4.23' ;;
  -S) echo "${2##*:}" > "$FAKE_PHP_PORT"; exec sleep 30 ;;
esac
"#;

/// A port taken on `[::1]` only, with it and the next one (HMR) free on `127.0.0.1`.
/// `None` when the machine has no IPv6 loopback.
fn occupy_ipv6_only() -> Option<(TcpListener, u16)> {
    TcpListener::bind("[::1]:0").ok()?;
    (0..50).find_map(|_| {
        let blocker = TcpListener::bind("[::1]:0").ok()?;
        let port = blocker.local_addr().ok()?.port();
        TcpListener::bind(("127.0.0.1", port)).ok()?;
        TcpListener::bind(("127.0.0.1", port.checked_add(1)?)).ok()?;
        Some((blocker, port))
    })
}

#[test]
fn up_does_not_announce_a_port_that_is_taken_on_ipv6_localhost() {
    let Some((_blocker, busy)) = occupy_ipv6_only() else {
        eprintln!("skipped: no IPv6 loopback");
        return;
    };

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let php = home.join("bin/php-8.4/php");
    std::fs::create_dir_all(php.parent().unwrap()).unwrap();
    std::fs::write(&php, FAKE_PHP).unwrap();
    std::fs::set_permissions(&php, std::fs::Permissions::from_mode(0o755)).unwrap();

    let project = tmp.path().join("project");
    std::fs::create_dir_all(project.join("public")).unwrap();
    std::fs::create_dir_all(tmp.path().join("user")).unwrap();
    std::fs::write(project.join("public/index.php"), "<?php\n").unwrap();
    std::fs::write(
        project.join("cleanserve.json"),
        r#"{"name":"t","engine":{"php":"8.4"},"server":{"root":"public/","port":8080}}"#,
    )
    .unwrap();

    let port_file = tmp.path().join("php-port");
    let mut server = Command::new(env!("CARGO_BIN_EXE_cleanserve"))
        .args(["up", "--no-tui", "--http-only", "--port", &busy.to_string()])
        .current_dir(&project)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", tmp.path().join("user"))
        .env("CLEANSERVE_HOME", &home)
        .env("FAKE_PHP_PORT", &port_file)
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
    let _php_listener = loop {
        let port = std::fs::read_to_string(&port_file).unwrap_or_default();
        if let Ok(port) = port.trim().parse::<u16>() {
            break TcpListener::bind(("127.0.0.1", port)).unwrap();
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

    let announced: u16 = log
        .split("CleanServe running at http://localhost:")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .and_then(|port| port.trim().parse().ok())
        .unwrap_or_else(|| panic!("no URL announced:\n{log}"));
    assert_ne!(announced, busy, "announced a port taken on [::1]:\n{log}");
    assert!(
        log.contains(&format!("Port {busy} is in use, using {announced} instead"))
            && log.contains("--port"),
        "{log}"
    );
}
