//! `localdb login` subprocess tests.
//!
//! `--json` guarantees stdout is pure JSON (specs/05-surfaces.md §2 /
//! §3.1): the sign-in URL and the paste prompt go to stderr, so a pipe into
//! `jq` or similar sees only the final result.
//!
//! `--url` is passed explicitly so this never needs a real daemon:
//! `resolve_login_base_url` only probes for one when `--url` is absent, and
//! the flow contacts the daemon only once it has an authorization code.
//! Piped stdin is never read as a paste source (only a terminal is), so a
//! login under test waits on its loopback listener; these tests read what
//! it prints and then stop it.

use std::io::{BufRead as _, BufReader, Read as _};
use std::process::Stdio;
use std::time::{Duration, Instant};

use assert_cmd::Command;
use tempfile::TempDir;

fn cmd() -> Command {
    Command::cargo_bin("localdb").expect("localdb binary must exist")
}

/// A command confined to `dir`: its own config file, and no daemon URL
/// inherited from the caller's environment.
fn cmd_with_dir(dir: &TempDir) -> Command {
    let mut c = cmd();
    c.env("LOCALDB_CONFIG", dir.path().join("config.yaml"));
    c.env_remove("LOCALDB_DAEMON_URL");
    c
}

/// Start `localdb login --no-browser --json` with piped stdin, wait until
/// the sign-in URL appears on stderr, stop it, and return
/// `(stdout, stderr)`.
fn login_output_until_url_is_printed(dir: &TempDir) -> (String, String) {
    let mut std_cmd = std::process::Command::new(assert_cmd::cargo::cargo_bin("localdb"));
    std_cmd
        .env("LOCALDB_CONFIG", dir.path().join("config.yaml"))
        .env_remove("LOCALDB_DAEMON_URL")
        .args([
            "login",
            "--url",
            "http://127.0.0.1:1",
            "--no-browser",
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = std_cmd.spawn().expect("spawn localdb login");
    let stderr = child.stderr.take().unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut collected = String::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !collected.contains("/authorize?") {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => collected.push_str(&line),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    // Still running: piped stdin is not a paste source, so the login keeps
    // waiting for its loopback callback.
    assert!(
        child.try_wait().unwrap().is_none(),
        "login must keep waiting on its listener: {collected}"
    );
    child.kill().ok();
    child.wait().ok();
    while let Ok(line) = rx.recv_timeout(Duration::from_millis(100)) {
        collected.push_str(&line);
    }
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    (stdout, collected)
}

#[test]
fn login_prints_the_sign_in_url_to_stderr_and_nothing_to_stdout() {
    let dir = TempDir::new().unwrap();
    let (stdout, stderr) = login_output_until_url_is_printed(&dir);

    assert!(
        stdout.is_empty(),
        "stdout must carry nothing but the final --json result: {stdout:?}"
    );
    assert!(stderr.contains("Open this URL"), "{stderr}");
    let url_line = stderr
        .lines()
        .find(|l| l.contains("/authorize?"))
        .expect("the authorize URL must be printed");
    let url = url::Url::parse(url_line.trim()).unwrap();
    let pairs: std::collections::HashMap<String, String> = url.query_pairs().into_owned().collect();
    assert_eq!(pairs["client_id"], "localdb-cli");
    assert!(
        pairs["redirect_uri"].starts_with("http://127.0.0.1:")
            && pairs["redirect_uri"].ends_with("/callback"),
        "the redirect must be the loopback listener, never an out-of-band sentinel: {url}"
    );
    assert!(
        !pairs.contains_key("setup_code"),
        "the setup code never travels in a URL: {url}"
    );
}

/// The setup code is entered only on the browser consent page; it is not a
/// `login` flag, so passing one is a usage error.
#[test]
fn login_rejects_a_setup_code_flag_with_a_usage_error() {
    let dir = TempDir::new().unwrap();
    let output = cmd_with_dir(&dir)
        .args(["login", "--url", "http://127.0.0.1:1", "--setup-code", "x"])
        .timeout(Duration::from_secs(10))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
}

/// `--url` is omitted here specifically so `resolve_login_base_url` takes
/// its daemon-probing path: against a fresh, empty data dir with no daemon
/// running, that path fails with `Error::DaemonUnreachable` (exit 5). A
/// malformed `credentials.json` must still win over that — the credentials
/// preflight runs before the base URL is ever resolved, so this exits 2.
#[test]
fn login_fails_on_malformed_credentials_before_probing_for_a_daemon() {
    let dir = TempDir::new().unwrap();
    // `paths.data` points daemon discovery at an empty directory inside the
    // fixture, so no daemon is ever found, whatever runs on this machine.
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(
        dir.path().join("config.yaml"),
        format!(
            "version: 1\npaths:\n  data: {}\n",
            data_dir.to_string_lossy()
        ),
    )
    .unwrap();
    std::fs::write(dir.path().join("credentials.json"), "not json at all").unwrap();

    let assert = cmd_with_dir(&dir)
        .arg("login")
        .timeout(Duration::from_secs(10))
        .assert();

    let output = assert.get_output();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(2),
        "a malformed credentials.json must fail preflight (exit 2) before the daemon is \
         ever probed, not surface as daemon-unreachable (exit 5): {stderr}"
    );
    assert!(
        stderr.contains("credentials.json"),
        "the error should name the credentials file: {stderr}"
    );
}
