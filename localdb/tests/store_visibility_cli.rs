//! `localdb store add --visibility` and `localdb store set-visibility`,
//! embedded and daemon-routed: a store can be shared, granted and made
//! private again without leaving the CLI, and both modes send and report the
//! same thing.

use assert_cmd::Command;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// A command confined to `dir`: its own config file, and no daemon URL or
/// API key inherited from the caller's environment — the daemon-routed
/// tests set both themselves.
fn cmd_with_dir(dir: &TempDir) -> Command {
    let mut c = Command::cargo_bin("localdb").expect("localdb binary must exist");
    c.env("LOCALDB_CONFIG", dir.path().join("config.yaml"))
        .env_remove("LOCALDB_DAEMON_URL")
        .env_remove("LOCALDB_API_KEY");
    c
}

/// A temp dir holding a config whose data directory is inside it.
fn configured_dir() -> TempDir {
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let config = format!(
        "version: 1\npaths:\n  data: {}\ndefaults:\n  indexing:\n    embedding:\n      provider: fake\n      model: bge-small-en-v1.5\n",
        // A JSON string is a valid YAML double-quoted scalar, so a temp path
        // containing `: ` or `#` still parses.
        serde_json::to_string(&data_dir).unwrap()
    );
    std::fs::write(dir.path().join("config.yaml"), &config).unwrap();
    dir
}

/// Run `args`, expecting `code`; returns stdout and stderr.
fn run(command: &mut Command, args: &[&str], code: i32) -> (String, String) {
    let output = command.args(args).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        output.status.code(),
        Some(code),
        "{args:?}\nstdout: {stdout}\nstderr: {stderr}"
    );
    (stdout, stderr)
}

fn run_json(command: &mut Command, args: &[&str]) -> serde_json::Value {
    let (stdout, _) = run(command, args, 0);
    serde_json::from_str(&stdout).unwrap()
}

/// `name`'s visibility as `store list --json` reports it.
fn listed_visibility(dir: &TempDir, name: &str) -> String {
    let listed = run_json(&mut cmd_with_dir(dir), &["--json", "store", "list"]);
    listed["stores"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == name)
        .unwrap_or_else(|| panic!("store '{name}' must be listed: {listed}"))["visibility"]
        .as_str()
        .unwrap()
        .to_string()
}

// ---------------------------------------------------------------------------
// Direct-database mode
// ---------------------------------------------------------------------------

#[test]
fn a_store_made_shared_can_be_granted() {
    let dir = configured_dir();
    run(&mut cmd_with_dir(&dir), &["store", "add", "team"], 0);
    run(&mut cmd_with_dir(&dir), &["user", "add", "bob"], 0);
    assert_eq!(listed_visibility(&dir, "team"), "private");

    let (stdout, _) = run(
        &mut cmd_with_dir(&dir),
        &["store", "set-visibility", "team", "shared"],
        0,
    );
    assert_eq!(stdout, "Store 'team' is now shared\n");
    assert_eq!(listed_visibility(&dir, "team"), "shared");
    run(
        &mut cmd_with_dir(&dir),
        &["store", "grant", "team", "bob"],
        0,
    );

    let (stdout, _) = run(
        &mut cmd_with_dir(&dir),
        &["store", "set-visibility", "team", "private"],
        0,
    );
    assert_eq!(stdout, "Store 'team' is now private\n");
    assert_eq!(listed_visibility(&dir, "team"), "private");
}

/// A grant outlives the store going private: `store revoke` still finds it
/// once the store is shared again.
#[test]
fn making_a_store_private_keeps_its_grants() {
    let dir = configured_dir();
    run(
        &mut cmd_with_dir(&dir),
        &["store", "add", "team", "--visibility", "shared"],
        0,
    );
    run(&mut cmd_with_dir(&dir), &["user", "add", "bob"], 0);
    run(
        &mut cmd_with_dir(&dir),
        &["store", "grant", "team", "bob"],
        0,
    );
    for visibility in ["private", "shared"] {
        run(
            &mut cmd_with_dir(&dir),
            &["store", "set-visibility", "team", visibility],
            0,
        );
    }
    run(
        &mut cmd_with_dir(&dir),
        &["store", "revoke", "team", "bob", "--yes"],
        0,
    );
}

#[test]
fn store_add_visibility_shared_creates_a_grantable_store() {
    let dir = configured_dir();
    let added = run_json(
        &mut cmd_with_dir(&dir),
        &["--json", "store", "add", "team", "--visibility", "shared"],
    );
    assert_eq!(added["status"], "ok");
    assert_eq!(added["name"], "team");
    assert_eq!(added["visibility"], "shared");
    run(&mut cmd_with_dir(&dir), &["user", "add", "bob"], 0);
    run(
        &mut cmd_with_dir(&dir),
        &["store", "grant", "team", "bob"],
        0,
    );
}

#[test]
fn store_add_defaults_to_private() {
    let dir = configured_dir();
    let added = run_json(&mut cmd_with_dir(&dir), &["--json", "store", "add", "team"]);
    assert_eq!(added["visibility"], "private");
}

/// The `--json` object names the store `store add` created, and repeating
/// the command with the value already set succeeds with the same object.
#[test]
fn set_visibility_json_is_stable_when_repeated() {
    let dir = configured_dir();
    let added = run_json(&mut cmd_with_dir(&dir), &["--json", "store", "add", "team"]);
    let expected = serde_json::json!({
        "status": "ok",
        "name": "team",
        "id": added["id"],
        "visibility": "shared",
    });
    for _ in 0..2 {
        let set = run_json(
            &mut cmd_with_dir(&dir),
            &["--json", "store", "set-visibility", "team", "shared"],
        );
        assert_eq!(set, expected);
    }
}

#[test]
fn set_visibility_rejects_what_it_cannot_apply() {
    let dir = configured_dir();
    run(&mut cmd_with_dir(&dir), &["store", "add", "team"], 0);
    for (args, code) in [
        (vec!["store", "set-visibility", "nope", "shared"], 3),
        (vec!["store", "set-visibility", "../team", "shared"], 2),
        (
            vec!["-s", "team", "store", "set-visibility", "team", "shared"],
            2,
        ),
    ] {
        run(&mut cmd_with_dir(&dir), &args, code);
    }
    for args in [
        ["store", "set-visibility", "team", "public"].as_slice(),
        &["store", "add", "other", "--visibility", "public"],
    ] {
        let (_, stderr) = run(&mut cmd_with_dir(&dir), args, 2);
        assert!(
            stderr.contains("[possible values: private, shared]"),
            "{stderr}"
        );
    }
    assert_eq!(listed_visibility(&dir, "team"), "private");
}

/// A private store is never shared as a side effect of granting or inviting:
/// both refuse, and both say which command shares it.
#[test]
fn grant_and_invite_on_a_private_store_name_the_command_that_shares_it() {
    let dir = configured_dir();
    run(&mut cmd_with_dir(&dir), &["store", "add", "notes"], 0);
    run(&mut cmd_with_dir(&dir), &["user", "add", "bob"], 0);
    for args in [
        ["store", "grant", "notes", "bob"].as_slice(),
        &["invite", "create", "--mode", "open", "--store", "notes"],
    ] {
        let (_, stderr) = run(&mut cmd_with_dir(&dir), args, 6);
        assert!(
            stderr.contains(
                "store 'notes' is private; make it shared first: \
                 localdb store set-visibility <store> shared"
            ),
            "{stderr}"
        );
    }
    assert_eq!(listed_visibility(&dir, "notes"), "private");
}

#[test]
fn store_list_shows_each_stores_visibility() {
    let dir = configured_dir();
    run(&mut cmd_with_dir(&dir), &["store", "add", "notes"], 0);
    run(
        &mut cmd_with_dir(&dir),
        &["store", "add", "team", "--visibility", "shared"],
        0,
    );
    let (stdout, _) = run(&mut cmd_with_dir(&dir), &["store", "list"], 0);
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(lines.contains(&"notes [libsql] private"), "{stdout}");
    assert!(lines.contains(&"team [libsql] shared"), "{stdout}");
}

// ---------------------------------------------------------------------------
// Daemon-routed mode
// ---------------------------------------------------------------------------

/// The requests a mock daemon received: each request line with its body.
type Received = Arc<Mutex<Vec<(String, String)>>>;

/// A daemon that answers every request with `status` and `body`, recording
/// what it was sent.
fn start_mock_daemon(status: &'static str, body: &'static str) -> (String, Received) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock daemon");
    let url = format!("http://{}", listener.local_addr().unwrap());
    let received = Received::default();
    let log = received.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let request = read_request(&stream);
            log.lock().unwrap().push(request);
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    (url, received)
}

fn read_request(stream: &std::net::TcpStream) -> (String, String) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    let _ = reader.read_line(&mut request_line);
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        let _ = reader.read_line(&mut line);
        if line == "\r\n" || line.is_empty() {
            break;
        }
        if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            content_length = rest.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; content_length];
    let _ = reader.read_exact(&mut body);
    (
        request_line.trim_end().to_string(),
        String::from_utf8_lossy(&body).into_owned(),
    )
}

fn cmd_with_daemon(dir: &TempDir, url: &str) -> Command {
    let mut command = cmd_with_dir(dir);
    command
        .env("LOCALDB_DAEMON_URL", url)
        .env("LOCALDB_API_KEY", "ldb_some_key");
    command
}

/// The one request sent whose line starts with `method`, with its JSON body.
fn sent(received: &Received, method: &str) -> (String, serde_json::Value) {
    let requests = received.lock().unwrap();
    let matching: Vec<_> = requests
        .iter()
        .filter(|(line, _)| line.starts_with(method))
        .collect();
    assert_eq!(matching.len(), 1, "{requests:?}");
    let (line, body) = matching[0];
    (line.clone(), serde_json::from_str(body).unwrap())
}

#[test]
fn set_visibility_via_daemon_patches_the_encoded_store() {
    let dir = configured_dir();
    let (url, received) = start_mock_daemon(
        "200 OK",
        r#"{"name":"my docs#1","id":"s1","visibility":"shared","backend":"libsql"}"#,
    );

    let set = run_json(
        &mut cmd_with_daemon(&dir, &url),
        &["--json", "store", "set-visibility", "my docs#1", "shared"],
    );

    assert_eq!(
        set,
        serde_json::json!({
            "status": "ok", "name": "my docs#1", "id": "s1", "visibility": "shared",
        })
    );
    let (line, body) = sent(&received, "PATCH");
    assert_eq!(line, "PATCH /v1/stores/my%20docs%231 HTTP/1.1");
    assert_eq!(body, serde_json::json!({ "visibility": "shared" }));
}

/// The human line is the same through a daemon as on the database directly.
#[test]
fn set_visibility_via_daemon_prints_the_same_line() {
    let dir = configured_dir();
    let (url, _) = start_mock_daemon(
        "200 OK",
        r#"{"name":"team","id":"s1","visibility":"shared","backend":"libsql"}"#,
    );
    let (stdout, _) = run(
        &mut cmd_with_daemon(&dir, &url),
        &["store", "set-visibility", "team", "shared"],
        0,
    );
    assert_eq!(stdout, "Store 'team' is now shared\n");
}

#[test]
fn set_visibility_maps_the_daemons_refusals_to_exit_codes() {
    for (status, body, code) in [
        (
            "403 Forbidden",
            r#"{"code":"forbidden","message":"user has role 'member'; admin required"}"#,
            6,
        ),
        (
            "401 Unauthorized",
            r#"{"code":"unauthorized","message":"missing bearer token"}"#,
            6,
        ),
        (
            "404 Not Found",
            r#"{"code":"store_not_found","message":"store not found: team"}"#,
            3,
        ),
    ] {
        let dir = configured_dir();
        let (url, _) = start_mock_daemon(status, body);
        run(
            &mut cmd_with_daemon(&dir, &url),
            &["store", "set-visibility", "team", "shared"],
            code,
        );
    }
}

#[test]
fn store_add_via_daemon_posts_the_visibility() {
    let dir = configured_dir();
    let (url, received) = start_mock_daemon(
        "201 Created",
        r#"{"name":"team","id":"s1","visibility":"shared","backend":"libsql"}"#,
    );
    let added = run_json(
        &mut cmd_with_daemon(&dir, &url),
        &["--json", "store", "add", "team", "--visibility", "shared"],
    );
    assert_eq!(added["visibility"], "shared");
    let (line, body) = sent(&received, "POST");
    assert_eq!(line, "POST /v1/stores HTTP/1.1");
    assert_eq!(body["name"], "team");
    assert_eq!(body["visibility"], "shared");
}
