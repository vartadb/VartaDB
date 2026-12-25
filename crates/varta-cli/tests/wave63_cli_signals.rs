//! Wave 63 Track A (`ADR-0030`): End-to-end `vartadb serve` OS signal tests verifying unified
//! graceful `SIGINT` and Unix `SIGTERM` shutdown with exit code `0`, repeated signals, HTTP +
//! PGWire listeners, encrypted reopen, and exclusive directory-lock release.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[cfg(unix)]
mod unix_signals {
    use std::fs;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn bin() -> &'static str {
        env!("CARGO_BIN_EXE_vartadb")
    }

    fn free_port() -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    }

    fn wait_ready(addr: &str, child: &mut Child) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                let mut out_s = String::new();
                let mut err_s = String::new();
                if let Some(mut so) = child.stdout.take() {
                    let _ = so.read_to_string(&mut out_s);
                }
                if let Some(mut se) = child.stderr.take() {
                    let _ = se.read_to_string(&mut err_s);
                }
                panic!(
                    "vartadb exited early ({status}) before becoming ready; stdout={out_s}; stderr={err_s}"
                );
            }
            if let Ok(mut s) = TcpStream::connect(addr) {
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                if s.write_all(
                    b"GET /v1/ready HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
                )
                .is_ok()
                {
                    let mut resp = String::new();
                    let _ = s.read_to_string(&mut resp);
                    if resp.contains("200 OK") {
                        return;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("server at {addr} did not become ready in time");
    }

    fn spawn_serve(
        data_dir: &Path,
        key_file: &Path,
        pw_file: &Path,
        http_port: u16,
        pg_port: u16,
    ) -> Child {
        Command::new(bin())
            .args([
                "serve",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--key-file",
                key_file.to_str().unwrap(),
                "--bind",
                &format!("127.0.0.1:{http_port}"),
                "--pgwire-bind",
                &format!("127.0.0.1:{pg_port}"),
                "--allow-insecure-loopback-plaintext",
                "--durable-security-catalog",
                "--shutdown-timeout-secs",
                "5",
                "--owner-user",
                "owner",
                "--owner-password-file",
                pw_file.to_str().unwrap(),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn send_signal(pid: u32, sig: &str) {
        let status = Command::new("kill")
            .args([sig, &pid.to_string()])
            .status()
            .unwrap();
        assert!(status.success(), "kill {sig} {pid} failed");
    }

    #[test]
    fn wave63_cli_sigint_sigterm_and_repeated_signal_exit_zero_and_release_lock() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("varta_w63_cli_sig_{}_{nanos}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let data_dir = root.join("db");
        let key_file = root.join("master.key");
        let pw_file = root.join("owner.pw");
        let pw = "W63CliSig#2026!";
        fs::write(&pw_file, pw).unwrap();
        fs::set_permissions(&pw_file, fs::Permissions::from_mode(0o600)).unwrap();

        let init = Command::new(bin())
            .args([
                "init",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--key-file",
                key_file.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(init.success());

        // Reject out-of-range --shutdown-timeout-secs (fail closed).
        let bad_timeout = Command::new(bin())
            .args([
                "serve",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--key-file",
                key_file.to_str().unwrap(),
                "--allow-insecure-loopback-plaintext",
                "--shutdown-timeout-secs",
                "0",
            ])
            .output()
            .unwrap();
        assert!(!bad_timeout.status.success());

        // Test 1: SIGTERM graceful exit 0 (HTTP + PGWire).
        // Test 2: SIGINT graceful exit 0 (proves lock released from Test 1).
        // Test 3: Repeated SIGTERM while an idle stalled TCP socket is held on PGWire.
        for (idx, (sig, hold_stalled_pg, double_sig)) in [
            ("-TERM", false, false),
            ("-INT", false, false),
            ("-TERM", true, true),
        ]
        .into_iter()
        .enumerate()
        {
            let http_port = free_port();
            let pg_port = free_port();
            let http_addr = format!("127.0.0.1:{http_port}");
            let pg_addr = format!("127.0.0.1:{pg_port}");
            let mut child = spawn_serve(&data_dir, &key_file, &pw_file, http_port, pg_port);
            wait_ready(&http_addr, &mut child);
            let _stalled_pg = if hold_stalled_pg {
                Some(TcpStream::connect(&pg_addr).unwrap())
            } else {
                None
            };
            if hold_stalled_pg {
                std::thread::sleep(Duration::from_millis(80));
            }
            let pid = child.id();
            let t0 = Instant::now();
            send_signal(pid, sig);
            if double_sig {
                std::thread::sleep(Duration::from_millis(120));
                send_signal(pid, sig);
            }
            let out = child.wait_with_output().unwrap();
            let elapsed = t0.elapsed();
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success(),
                "case {idx} ({sig}, double={double_sig}) exit={} stdout={stdout} stderr={stderr}",
                out.status
            );
            assert!(
                stdout.contains("VartaDB shutdown complete"),
                "case {idx} missing shutdown summary: {stdout}"
            );
            assert!(
                !stdout.contains(pw) && !stderr.contains(pw),
                "secret leaked"
            );
            assert!(
                elapsed < Duration::from_secs(10),
                "case {idx} too slow: {elapsed:?}"
            );
            // Both ports must be closed immediately.
            assert!(TcpStream::connect(&http_addr).is_err());
            assert!(TcpStream::connect(&pg_addr).is_err());
        }

        let _ = fs::remove_dir_all(&root);
    }
}
