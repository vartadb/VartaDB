#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static NEXT_TEST_DIR: AtomicUsize = AtomicUsize::new(1);

struct ServerGuard {
    child: Child,
    dir: PathBuf,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

fn spawn_test_server() -> (ServerGuard, String, PathBuf) {
    let bin = env!("CARGO_BIN_EXE_vartadb");
    let seq = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
    let unique = format!(
        "varta_vf028_{}_{}_{}",
        std::process::id(),
        seq,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(unique);
    let data_dir = dir.join("data");
    let key_file = dir.join("master.key");
    let pw_file = dir.join("owner.pw");
    fs::create_dir_all(&dir).unwrap();
    fs::write(&pw_file, "TestOwnerPass#2026!\n").unwrap();

    let init_status = Command::new(bin)
        .args([
            "init",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            key_file.to_str().unwrap(),
        ])
        .status()
        .expect("run vartadb init");
    assert!(init_status.success());

    let port = free_port();
    let bind_addr = format!("127.0.0.1:{port}");
    let base_url = format!("http://{bind_addr}");

    let child = Command::new(bin)
        .args([
            "serve",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--key-file",
            key_file.to_str().unwrap(),
            "--bind",
            &bind_addr,
            "--allow-insecure-loopback-plaintext",
            "--owner-user",
            "admin",
            "--owner-password-file",
            pw_file.to_str().unwrap(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn vartadb serve");

    let mut guard = ServerGuard {
        child,
        dir: dir.clone(),
    };

    // Wait for HTTP /health readiness (up to 15s) rather than bare TCP connect.
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = guard.child.try_wait() {
            panic!("vartadb server exited prematurely with {status}");
        }
        if let Ok(mut stream) = std::net::TcpStream::connect(&bind_addr) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            let req = format!(
                "GET /v1/health HTTP/1.1\r\nHost: {bind_addr}\r\nConnection: close\r\n\r\n"
            );
            if stream.write_all(req.as_bytes()).is_ok() {
                let mut resp = String::new();
                let _ = stream.read_to_string(&mut resp);
                if resp.starts_with("HTTP/1.1 200") || resp.starts_with("HTTP/1.0 200") {
                    return (guard, base_url, pw_file);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("vartadb server failed to become HTTP-ready on {bind_addr}");
}

#[test]
fn vf028_cli_noninteractive_file_formats_profiles_and_exit_codes() {
    let bin = env!("CARGO_BIN_EXE_vartadb");
    let (guard, url, pw_file) = spawn_test_server();
    let profiles_file = guard.dir.join("profiles.json");
    let script_file = guard.dir.join("script.sql");
    fs::write(
        &script_file,
        "CREATE TABLE items (_id TEXT PRIMARY KEY, name TEXT NOT NULL, qty BIGINT);\n\
         INSERT INTO items (_id, name, qty) VALUES ('i1', 'Widget', 5);\n\
         INSERT INTO items (_id, name, qty) VALUES ('i2', 'Gadget', 12);\n\
         SELECT _id, name, qty FROM items ORDER BY _id ASC;\n",
    )
    .unwrap();

    // 1. Save a secure connection profile and verify no password is stored.
    let prof_out = Command::new(bin)
        .env("VARTADB_PROFILES_FILE", &profiles_file)
        .args([
            "profile",
            "set",
            "local",
            "--url",
            &url,
            "--user",
            "admin",
            "--language",
            "sql",
        ])
        .output()
        .unwrap();
    assert!(prof_out.status.success());
    let prof_json = fs::read_to_string(&profiles_file).unwrap();
    assert!(!prof_json.contains("TestOwnerPass"));

    // 2. Execute SQL script via --profile, --output csv, --timing.
    let q_out = Command::new(bin)
        .env("VARTADB_PROFILES_FILE", &profiles_file)
        .args([
            "query",
            "--profile",
            "local",
            "--password-file",
            pw_file.to_str().unwrap(),
            "-f",
            script_file.to_str().unwrap(),
            "--output",
            "csv",
            "--timing",
            "--fail-fast",
        ])
        .output()
        .unwrap();
    assert_eq!(q_out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&q_out.stdout);
    let stderr = String::from_utf8_lossy(&q_out.stderr);
    assert!(stdout.contains("_id,name,qty\ni1,Widget,5\ni2,Gadget,12\n"));
    assert!(stderr.contains("elapsed:"));

    // 3. Deterministic exit codes:
    // Exit code 5 on query error
    let err5 = Command::new(bin)
        .args([
            "query",
            "--url",
            &url,
            "--username",
            "admin",
            "--password-file",
            pw_file.to_str().unwrap(),
            "--language",
            "sql",
            "--vql",
            "SELECT * FROM nonexistent_table;",
        ])
        .output()
        .unwrap();
    assert_eq!(err5.status.code(), Some(5));

    // Exit code 7 on unsupported feature
    let err7 = Command::new(bin)
        .args([
            "query",
            "--url",
            &url,
            "--username",
            "admin",
            "--password-file",
            pw_file.to_str().unwrap(),
            "--language",
            "sql",
            "--vql",
            "SELECT * FROM items WINDOW w AS (ORDER BY qty);",
        ])
        .output()
        .unwrap();
    assert_eq!(err7.status.code(), Some(7));

    // Exit code 4 on bad credentials
    let bad_pw = guard.dir.join("bad.pw");
    fs::write(&bad_pw, "WrongPassword\n").unwrap();
    let err4 = Command::new(bin)
        .args([
            "query",
            "--url",
            &url,
            "--username",
            "admin",
            "--password-file",
            bad_pw.to_str().unwrap(),
            "--vql",
            "items.take(1)",
        ])
        .output()
        .unwrap();
    assert_eq!(err4.status.code(), Some(4));

    // Exit code 2 on missing --url / --profile
    let err2 = Command::new(bin)
        .args(["query", "--vql", "items.take(1)"])
        .output()
        .unwrap();
    assert_eq!(err2.status.code(), Some(2));

    // 4. --in-txn rollback on failure
    let bad_txn_script = guard.dir.join("bad_txn.sql");
    fs::write(
        &bad_txn_script,
        "INSERT INTO items (_id, name, qty) VALUES ('i3', 'ShouldRollback', 99);\n\
         SELECT * FROM missing_tbl;\n",
    )
    .unwrap();
    let txn_err = Command::new(bin)
        .args([
            "query",
            "--url",
            &url,
            "--username",
            "admin",
            "--password-file",
            pw_file.to_str().unwrap(),
            "--language",
            "sql",
            "-f",
            bad_txn_script.to_str().unwrap(),
            "--in-txn",
        ])
        .output()
        .unwrap();
    assert_eq!(txn_err.status.code(), Some(5));

    let check_after = Command::new(bin)
        .args([
            "query",
            "--url",
            &url,
            "--username",
            "admin",
            "--password-file",
            pw_file.to_str().unwrap(),
            "--language",
            "sql",
            "--vql",
            "SELECT _id FROM items WHERE _id = 'i3';",
        ])
        .output()
        .unwrap();
    assert_eq!(check_after.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&check_after.stdout).contains("\"total_rows\": 0"));

    // 5. Interactive Shell with backslash meta-commands, multiline, deprecation warning, and redacted history
    let hist_file = guard.dir.join("cli.history");
    let mut shell = Command::new(bin)
        .args([
            "shell",
            "--url",
            &url,
            "--username",
            "admin",
            "--password-file",
            pw_file.to_str().unwrap(),
            "--history-file",
            hist_file.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = shell.stdin.as_mut().unwrap();
        writeln!(stdin, "\\language sql").unwrap();
        writeln!(stdin, "\\format table").unwrap();
        writeln!(stdin, "\\timing on").unwrap();
        writeln!(stdin, "\\databases").unwrap();
        writeln!(stdin, "\\tables").unwrap();
        writeln!(stdin, "\\describe items").unwrap();
        writeln!(stdin, "\\features").unwrap();
        writeln!(stdin, "SELECT _id, name\nFROM items\nORDER BY _id ASC;").unwrap();
        writeln!(stdin, ".language vartaql").unwrap();
        writeln!(stdin, "items.where(password == \"TopSecret123\")").unwrap();
        writeln!(stdin, "\\quit").unwrap();
    }
    let shell_out = shell.wait_with_output().unwrap();
    assert_eq!(shell_out.status.code(), Some(0));
    let s_out = String::from_utf8_lossy(&shell_out.stdout);
    let s_err = String::from_utf8_lossy(&shell_out.stderr);
    assert!(s_out.contains("default"));
    assert!(s_out.contains("items (strict=true"));
    assert!(s_out.contains("Table: items"));
    assert!(s_out.contains("| i1  | Widget |"));
    assert!(s_err.contains("[DEPRECATED] dot-prefixed meta-command '.language' is deprecated"));
    let hist_contents = fs::read_to_string(&hist_file).unwrap();
    assert!(hist_contents.contains("\\language sql"));
    assert!(!hist_contents.contains("TopSecret123"));
}

#[cfg(unix)]
#[test]
fn vf028_cli_pty_interactive_session() {
    let bin = env!("CARGO_BIN_EXE_vartadb");
    let (_guard, url, pw_file) = spawn_test_server();
    // Use Python stdlib pty to verify interactive TTY prompt + backslash commands
    let py_script = r#"
import os, pty, subprocess, sys, time
bin_path, url, pw_file = sys.argv[1], sys.argv[2], sys.argv[3]
master, slave = pty.openpty()
p = subprocess.Popen(
    [bin_path, "shell", "--url", url, "--username", "admin", "--password-file", pw_file],
    stdin=slave, stdout=slave, stderr=slave, close_fds=True
)
os.close(slave)
time.sleep(0.4)
os.write(master, b"\\language sql\n\\help\n\\quit\n")
out = b""
while True:
    try:
        chunk = os.read(master, 4096)
        if not chunk:
            break
        out += chunk
    except OSError:
        break
os.close(master)
rc = p.wait(timeout=10)
sys.stdout.buffer.write(out)
sys.exit(rc)
"#;
    let out = Command::new("python3")
        .args(["-c", py_script, bin, &url, pw_file.to_str().unwrap()])
        .output();
    if let Ok(res) = out {
        assert!(
            res.status.success(),
            "PTY session failed: {}",
            String::from_utf8_lossy(&res.stderr)
        );
        let combined = String::from_utf8_lossy(&res.stdout);
        assert!(combined.contains("vartadb(default)[vql]>"));
        assert!(combined.contains("Canonical backslash meta-commands:"));
    }
}

#[test]
fn vf028_cli_cross_platform_interactive_constraints_sqlstate_autocomplete() {
    let bin = env!("CARGO_BIN_EXE_vartadb");
    let (_guard, url, pw_file) = spawn_test_server();

    let mut shell = Command::new(bin)
        .args([
            "shell",
            "--url",
            &url,
            "--username",
            "admin",
            "--password-file",
            pw_file.to_str().unwrap(),
            "--language",
            "sql",
            "--interactive",
            "--no-color",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = shell.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "CREATE TABLE parents (pid BIGINT PRIMARY KEY, code TEXT NOT NULL UNIQUE);"
        )
        .unwrap();
        writeln!(
            stdin,
            "CREATE TABLE children (cid BIGINT PRIMARY KEY, pid BIGINT REFERENCES parents(pid), note TEXT);"
        )
        .unwrap();
        writeln!(stdin, "\\describe children").unwrap();
        writeln!(stdin, "\\complete children.").unwrap();
        writeln!(stdin, "SELECT *\nFROM nonexistent;").unwrap();
        writeln!(stdin, "\\quit").unwrap();
    }
    let out = shell.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "interactive shell failed: stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(stderr.contains("vartadb(default)[sql]>"));
    assert!(stderr.contains("...>"));
    assert!(stderr.contains("SQLSTATE"));
    assert!(stdout.contains("Constraints:"));
    assert!(stdout.contains("FOREIGN KEY"));
    assert!(stdout.contains("REFERENCES parents(pid)"));
    assert!(stdout.contains("children.note"));
}

#[cfg(windows)]
#[test]
fn vf028_cli_windows_conpty_interactive_session() {
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};
    use std::io::Read;

    let bin = env!("CARGO_BIN_EXE_vartadb");
    let (_guard, url, pw_file) = spawn_test_server();

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open Windows ConPTY");

    let mut cmd = CommandBuilder::new(bin);
    cmd.args([
        "shell",
        "--url",
        &url,
        "--username",
        "admin",
        "--password-file",
        pw_file.to_str().unwrap(),
        "--no-color",
    ]);

    let mut child = pair
        .slave
        .spawn_command(cmd)
        .expect("spawn vartadb shell inside ConPTY");
    drop(pair.slave);

    // Exercise ConPTY terminal resize (`OD-61`)
    pair.master
        .resize(PtySize {
            rows: 40,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("resize Windows ConPTY");

    let mut reader = pair.master.try_clone_reader().expect("clone ConPTY reader");
    let mut writer = pair.master.take_writer().expect("take ConPTY writer");

    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let captured_bg = std::sync::Arc::clone(&captured);
    let reader_handle = std::thread::spawn(move || {
        let mut buf = [0_u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(mut guard) = captured_bg.lock() {
                        guard.extend_from_slice(&buf[..n]);
                    }
                }
            }
        }
    });

    std::thread::sleep(std::time::Duration::from_millis(500));
    writer
        .write_all(
            b"\\language sql\r\nCREATE TABLE conpty_t (_id TEXT PRIMARY KEY, val BIGINT);\r\nINSERT INTO conpty_t (_id, val) VALUES ('k1', 42);\r\nSELECT _id, val\r\nFROM conpty_t;\r\n\\language vartaql\r\n\\format json\r\n\\help\r\n\\quit\r\n",
        )
        .expect("write commands to ConPTY");
    writer.flush().unwrap();

    // Bounded 20-second wait on child exit (`OD-76`), preventing HPCON EOF deadlock
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let status = loop {
        match child.try_wait().expect("poll ConPTY child") {
            Some(st) => break st,
            None if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let partial = String::from_utf8_lossy(&captured.lock().unwrap()).into_owned();
                panic!("Windows ConPTY session timed out after 20s; partial output:\n{partial}");
            }
            None => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    };

    // Closing writer + pair.master closes HPCON so reader thread reaches EOF
    drop(writer);
    drop(pair.master);
    let _ = reader_handle.join();

    let output = captured.lock().unwrap().clone();
    let text = String::from_utf8_lossy(&output);
    assert!(
        status.success(),
        "Windows ConPTY session failed ({status:?}): {text}"
    );
    assert!(
        text.contains("vartadb(default)[vql]>"),
        "missing VartaQL prompt in ConPTY output: {text}"
    );
    assert!(
        text.contains("vartadb(default)[sql]>"),
        "missing SQL prompt in ConPTY output: {text}"
    );
    assert!(
        text.contains("Canonical backslash meta-commands:"),
        "missing \\help output in ConPTY: {text}"
    );
}

#[test]
fn vf028_cli_interactive_shell_exits_zero_after_query_error() {
    let bin = env!("CARGO_BIN_EXE_vartadb");
    let (_guard, url, pw_file) = spawn_test_server();

    for iter in 0..3 {
        let mut shell = Command::new(bin)
            .args([
                "shell",
                "--url",
                &url,
                "--username",
                "admin",
                "--password-file",
                pw_file.to_str().unwrap(),
                "--language",
                "sql",
                "--interactive",
                "--no-color",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let stdin = shell.stdin.as_mut().unwrap();
            writeln!(stdin, "SELECT * FROM missing_tbl_{iter};").unwrap();
            writeln!(stdin, "\\quit").unwrap();
        }
        let out = shell.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "iter={iter} failed with stderr={stderr:?}"
        );
        assert!(stderr.contains("SQLSTATE"));
    }
}
