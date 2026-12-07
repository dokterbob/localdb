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
//! login under test waits on its loopback listener: most tests here read
//! what it prints and then stop it; one completes a real login against a
//! spawned daemon through that listener.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::process::Stdio;
use std::time::{Duration, Instant};

use assert_cmd::Command;
use tempfile::TempDir;

fn cmd() -> Command {
    Command::cargo_bin("localdb").expect("localdb binary must exist")
}

/// A command confined to `dir`: its own config file, and no daemon URL or
/// API key inherited from the caller's environment.
fn cmd_with_dir(dir: &TempDir) -> Command {
    let mut c = cmd();
    c.env("LOCALDB_CONFIG", dir.path().join("config.yaml"));
    c.env_remove("LOCALDB_DAEMON_URL");
    c.env_remove("LOCALDB_API_KEY");
    c
}

/// A child process that is killed and reaped when dropped, so a failed
/// assertion never leaves it running.
struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl std::ops::Deref for ChildGuard {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for ChildGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Bound for every wait on a child's output or on a socket.
const IO_TIMEOUT: Duration = Duration::from_secs(30);

/// Start `localdb login --no-browser --json` with piped stdin, wait until
/// the sign-in URL appears on stderr, stop it, and return
/// `(stdout, stderr)`.
fn login_output_until_url_is_printed(dir: &TempDir) -> (String, String) {
    let mut std_cmd = std::process::Command::new(assert_cmd::cargo::cargo_bin("localdb"));
    std_cmd
        .env("LOCALDB_CONFIG", dir.path().join("config.yaml"))
        .env_remove("LOCALDB_DAEMON_URL")
        .env_remove("LOCALDB_API_KEY")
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
    let mut child = ChildGuard(std_cmd.spawn().expect("spawn localdb login"));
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
        "the redirect must be the loopback listener, never an out-of-band sentinel"
    );
    assert!(
        !pairs.contains_key("setup_code"),
        "the setup code never travels in a URL"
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

/// `--invite -` from a pipe takes the first line as the token, with no
/// prompt, and redeems exactly that line: a test-owned listener stands in
/// for the daemon, records the redeem request, and refuses it with
/// `forbidden`, so the login ends with exit 6.
#[test]
fn login_invite_from_a_pipe_reads_the_first_line_without_a_prompt() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept the redeem request");
        stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        let mut reader = BufReader::new(stream);
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let mut content_length = 0usize;
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            if header.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = header.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    content_length = v.trim().parse().unwrap();
                }
            }
        }
        let mut body = vec![0u8; content_length];
        reader.read_exact(&mut body).unwrap();
        let response_body = r#"{"code":"forbidden","message":"invite refused"}"#;
        reader
            .get_mut()
            .write_all(
                format!(
                    "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                    response_body.len()
                )
                .as_bytes(),
            )
            .unwrap();
        let _ = tx.send((request_line, String::from_utf8_lossy(&body).into_owned()));
    });

    let dir = TempDir::new().unwrap();
    let output = cmd_with_dir(&dir)
        .args([
            "login", "--url", &base_url, "--invite", "-", "--name", "alice",
        ])
        .write_stdin("ldb_invite-piped-token\nignored\n")
        .timeout(Duration::from_secs(10))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(6),
        "the refused invite must exit 6"
    );
    assert!(!stderr.contains("Invite token:"), "a pipe gets no prompt");

    let (request_line, body) = rx
        .recv_timeout(IO_TIMEOUT)
        .expect("the login must send a redeem request");
    assert!(
        request_line.starts_with("POST /v1/invites/redeem "),
        "{request_line}"
    );
    let body: serde_json::Value = serde_json::from_str(&body).expect("a JSON redeem body");
    assert_eq!(body["token"], "ldb_invite-piped-token");
    assert_eq!(body["requested_name"], "alice");
}

/// An explicit `--name` that is blank is a usage error (exit 2) even with
/// `$USER`/`%USERNAME%` set: it never falls back to the OS login name, and
/// it is refused before any daemon is contacted, so no invite is spent. The
/// test-owned listener at `--url` must never see a connection.
#[test]
fn login_invite_with_a_blank_name_exits_2_without_contacting_the_daemon() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let dir = TempDir::new().unwrap();
    for name in ["", "   "] {
        let output = cmd_with_dir(&dir)
            .env("USER", "alice")
            .env("USERNAME", "alice")
            .args([
                "login",
                "--url",
                &base_url,
                "--invite",
                "ldb_invite-unspent",
                "--name",
                name,
            ])
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(2),
            "{name:?}: a blank explicit --name must be a usage error"
        );
    }
    assert!(
        matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "a refused name must not contact the daemon"
    );
}

/// A config in `dir` whose `paths.data` is an empty directory inside the
/// fixture, so daemon discovery finds nothing, whatever runs on this machine.
fn write_config_with_empty_data_dir(dir: &TempDir) {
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
}

/// `--name` only means something to an invite redemption, so clap refuses
/// it without `--invite`: a usage error (exit 2) naming the missing flag,
/// rather than a plain login that silently drops the name. With
/// `--no-browser` too (which `--invite` conflicts with), it is still refused,
/// as a conflict.
#[test]
fn login_name_without_invite_is_a_usage_error() {
    let dir = TempDir::new().unwrap();
    for (extra, expected) in [(None, "--invite"), (Some("--no-browser"), "--no-browser")] {
        let mut args = vec!["login", "--url", "http://127.0.0.1:1", "--name", "alice"];
        args.extend(extra);
        let output = cmd_with_dir(&dir)
            .args(&args)
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{extra:?}: {stderr}");
        assert!(
            stderr.contains("Usage:") && stderr.contains(expected),
            "{extra:?}: {stderr}"
        );
    }
}

/// A plain login never consults the OS login name, so one the user-name
/// rule refuses does not stop it: with no daemon to discover, it gets as far
/// as discovery and fails there (exit 5), not on the name.
#[test]
fn plain_login_ignores_an_unusable_os_login_name() {
    let dir = TempDir::new().unwrap();
    write_config_with_empty_data_dir(&dir);
    for os_name in ["..", "01ARZ3NDEKTSV4RRFFQ69G5FAV"] {
        let output = cmd_with_dir(&dir)
            .env("USER", os_name)
            .env("USERNAME", os_name)
            .args(["login", "--no-browser"])
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("user name"), "{os_name}: {stderr}");
        assert_eq!(output.status.code(), Some(5), "{os_name}: {stderr}");
    }
}

/// The name is checked before the credentials file: an invalid `--name`
/// alongside a malformed `credentials.json` reports the name error.
#[test]
fn login_invite_name_error_wins_over_a_malformed_credentials_file() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("credentials.json"), "not json at all").unwrap();
    let output = cmd_with_dir(&dir)
        .args([
            "--json",
            "login",
            "--url",
            "http://127.0.0.1:1",
            "--invite",
            "-",
            "--name",
            "..",
        ])
        .write_stdin("ldb_invite-unread\n")
        .timeout(Duration::from_secs(10))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let result: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("a --json error document");
    assert_eq!(result["error"], "invalid_request", "{result}");
    assert!(
        result["message"]
            .as_str()
            .is_some_and(|m| m.contains("user name") && !m.contains("credentials.json")),
        "{result}"
    );
}

/// The name is checked before discovery and before stdin is read: with
/// `--invite -`, a blank `--name`, stdin held open with nothing on it, and
/// no `--url` (discovery pointed at an empty data dir), the login exits 2
/// on the name promptly — not 5 from discovery, and not blocked on stdin.
#[test]
fn login_invite_blank_name_is_refused_before_discovery_and_stdin() {
    let dir = TempDir::new().unwrap();
    write_config_with_empty_data_dir(&dir);
    let mut login = spawn_piped(&dir, &["login", "--invite", "-", "--name", "   "]);
    // Held open, never written: a login that read stdin first would block.
    let _stdin = login.stdin.take().unwrap();
    let stderr = line_feed(login.stderr.take().unwrap());

    let deadline = Instant::now() + IO_TIMEOUT;
    let exit = loop {
        if let Some(exit) = login.try_wait().unwrap() {
            break exit;
        }
        assert!(
            Instant::now() < deadline,
            "login must refuse the name without waiting on stdin"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut collected = String::new();
    while let Ok(line) = stderr.recv_timeout(Duration::from_millis(200)) {
        collected.push_str(&line);
        collected.push('\n');
    }
    assert_eq!(exit.code(), Some(2), "{collected}");
    assert!(
        collected.contains("user name must not be empty"),
        "{collected}"
    );
}

/// `--invite -` with nothing on stdin is a usage error (exit 2).
#[test]
fn login_invite_from_an_empty_pipe_is_a_usage_error() {
    let dir = TempDir::new().unwrap();
    for input in ["", "\n"] {
        let output = cmd_with_dir(&dir)
            .args(["login", "--url", "http://127.0.0.1:1", "--invite", "-"])
            .write_stdin(input)
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{input:?}: {output:?}");
    }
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
         ever probed, not surface as daemon-unreachable (exit 5)"
    );
    assert!(
        stderr.contains("credentials.json"),
        "the error should name the credentials file"
    );
}

/// Spawn `localdb` with `args`, confined to `dir`, all three streams piped.
fn spawn_piped(dir: &TempDir, args: &[&str]) -> ChildGuard {
    let child = std::process::Command::new(assert_cmd::cargo::cargo_bin("localdb"))
        .env("LOCALDB_CONFIG", dir.path().join("config.yaml"))
        .env_remove("LOCALDB_DAEMON_URL")
        .env_remove("LOCALDB_API_KEY")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn localdb");
    ChildGuard(child)
}

/// Forward `stream`'s lines to a channel from a background thread.
fn line_feed(stream: impl std::io::Read + Send + 'static) -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

/// One raw HTTP/1.1 request to `addr`; returns `(status, location, body)`.
/// Connecting, writing and reading are each bounded by [`IO_TIMEOUT`].
fn raw_http(addr: &str, request_head: &str, body: &str) -> (u16, Option<String>, String) {
    let socket_addr: std::net::SocketAddr = addr.parse().expect("a numeric host:port");
    let mut stream =
        std::net::TcpStream::connect_timeout(&socket_addr, IO_TIMEOUT).expect("connect");
    stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
    stream
        .write_all(
            format!("{request_head}Host: {addr}\r\nConnection: close\r\n\r\n{body}").as_bytes(),
        )
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let location = head.lines().find_map(|l| {
        l.split_once(':')
            .filter(|(k, _)| k.eq_ignore_ascii_case("location"))
            .map(|(_, v)| v.trim().to_string())
    });
    (status, location, body.to_string())
}

/// A real login with stdin piped and left open: the pipe is never read,
/// and the browser's redirect on the loopback listener completes the login
/// with no keystroke.
///
/// The pipe carries a valid-looking redirect URL for this very attempt —
/// an OAuth denial with the right `state`. Read as a paste, it would end
/// the login with exit 6; the login succeeding proves the result came from
/// the callback.
#[test]
fn login_with_piped_stdin_completes_through_the_callback_alone() {
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(
        dir.path().join("config.yaml"),
        format!(
            "version: 1\npaths:\n  data: {}\ndefaults:\n  indexing:\n    embedding:\n      \
             provider: fake\n      model: bge-small-en-v1.5\nserver:\n  auth: required\n  port: 0\n",
            data_dir.to_string_lossy()
        ),
    )
    .unwrap();

    let mut serve = spawn_piped(&dir, &["--json", "serve"]);
    let announced: serde_json::Value = {
        let stdout = serve.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let first = serde_json::Deserializer::from_reader(BufReader::new(stdout))
                .into_iter::<serde_json::Value>()
                .next();
            let _ = tx.send(first);
        });
        rx.recv_timeout(IO_TIMEOUT)
            .expect("serve must announce itself in time")
            .expect("serve must announce itself")
            .expect("the announcement is JSON")
    };
    let base_url = announced["url"].as_str().unwrap().to_string();
    let daemon_addr = base_url.trim_start_matches("http://").to_string();
    let setup_code = announced["setup_code"].as_str().unwrap().to_string();

    let mut login = spawn_piped(
        &dir,
        &["login", "--url", &base_url, "--no-browser", "--json"],
    );
    let mut stdin = login.stdin.take().unwrap();
    let stderr = line_feed(login.stderr.take().unwrap());
    let mut collected = String::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let authorize_url = loop {
        assert!(
            Instant::now() < deadline,
            "no authorize URL was printed in time: {collected}"
        );
        let line = stderr
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|_| panic!("no authorize URL was printed: {collected}"));
        collected.push_str(&line);
        collected.push('\n');
        if line.contains("/authorize?") {
            break url::Url::parse(line.trim()).unwrap();
        }
    };
    let params: std::collections::HashMap<String, String> =
        authorize_url.query_pairs().into_owned().collect();
    let redirect_uri = &params["redirect_uri"];

    stdin
        .write_all(
            format!(
                "{redirect_uri}?error=access_denied&state={}\n",
                params["state"]
            )
            .as_bytes(),
        )
        .unwrap();
    stdin.flush().unwrap();

    // The consent form, as the browser submits it with the setup code.
    let form = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params.iter().filter(|(k, _)| k.as_str() != "credential"))
        .append_pair("credential", &setup_code)
        .finish();
    let (status, location, body) = raw_http(
        &daemon_addr,
        &format!(
            "POST /authorize HTTP/1.1\r\nContent-Type: application/x-www-form-urlencoded\r\n\
             Content-Length: {}\r\n",
            form.len()
        ),
        &form,
    );
    assert_eq!(
        status,
        303,
        "consent must redirect (body len {})",
        body.len()
    );
    let location = url::Url::parse(&location.expect("a redirect Location")).unwrap();
    assert!(
        location.as_str().starts_with(redirect_uri.as_str()),
        "the consent redirect must target the loopback listener"
    );

    // The browser follows the redirect to the loopback listener.
    let listener_addr = format!(
        "{}:{}",
        location.host_str().unwrap(),
        location.port().unwrap()
    );
    let target = format!("{}?{}", location.path(), location.query().unwrap());
    let (status, _, body) = raw_http(&listener_addr, &format!("GET {target} HTTP/1.1\r\n"), "");
    assert_eq!(
        status,
        200,
        "the listener must accept the callback (body len {})",
        body.len()
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    let exit = loop {
        if let Some(exit) = login.try_wait().unwrap() {
            break exit;
        }
        assert!(
            Instant::now() < deadline,
            "login must exit after the callback"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    while let Ok(line) = stderr.recv_timeout(Duration::from_millis(200)) {
        collected.push_str(&line);
        collected.push('\n');
    }
    let mut stdout = String::new();
    login
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    drop(stdin);
    drop(serve);

    assert_eq!(
        exit.code(),
        Some(0),
        "stdout: {stdout}\nstderr: {collected}"
    );
    let result: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(result["status"], "ok", "{result}");
    assert_eq!(result["role"], "admin", "{result}");
    assert!(
        collected.contains("Waiting for the browser"),
        "piped stdin means no paste prompt: {collected}"
    );
    assert!(
        !collected.contains("access_denied"),
        "the piped denial must never have been read: {collected}"
    );
}
