//! `localdb store grant|revoke --json`: both report the store as an
//! `{id, name}` object, embedded and daemon-routed alike, and both resolve
//! the user the same way in either mode.

use assert_cmd::Command;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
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

fn write_default_config(dir: &TempDir) {
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let config = format!(
        "version: 1\npaths:\n  data: {}\ndefaults:\n  indexing:\n    embedding:\n      provider: fake\n      model: bge-small-en-v1.5\n",
        // A JSON string is a valid YAML double-quoted scalar, so a temp path
        // containing `: ` or `#` still parses.
        serde_json::to_string(&data_dir).unwrap()
    );
    std::fs::write(dir.path().join("config.yaml"), &config).unwrap();
}

fn json_stdout(command: &mut Command) -> serde_json::Value {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "command should succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Run one SQL statement against the CLI's database directly — for state
/// no command creates (a shared store, a legacy user row).
fn execute_sql(dir: &TempDir, sql: &str, params: Vec<String>) {
    let db_path = dir.path().join("data").join("localdb.db");
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let db = libsql::Builder::new_local(db_path.to_str().unwrap())
            .build()
            .await
            .unwrap();
        db.connect().unwrap().execute(sql, params).await.unwrap();
    });
}

fn add_shared_store(dir: &TempDir, name: &str) {
    cmd_with_dir(dir)
        .args(["store", "add", name])
        .assert()
        .success();
    execute_sql(
        dir,
        "UPDATE stores SET visibility = 'shared' WHERE name = ?1",
        vec![name.to_string()],
    );
}

#[test]
fn store_grant_and_revoke_json_report_the_same_store_object_direct_db() {
    let dir = TempDir::new().unwrap();
    write_default_config(&dir);
    add_shared_store(&dir, "shared-notes");
    cmd_with_dir(&dir)
        .args(["user", "add", "frank"])
        .assert()
        .success();

    let granted =
        json_stdout(cmd_with_dir(&dir).args(["--json", "store", "grant", "shared-notes", "frank"]));
    let revoked = json_stdout(cmd_with_dir(&dir).args([
        "--json",
        "store",
        "revoke",
        "shared-notes",
        "frank",
        "--yes",
    ]));

    assert_eq!(granted["store"]["name"], "shared-notes");
    assert!(granted["store"]["id"].is_string());
    assert_eq!(revoked["store"], granted["store"]);
    assert_eq!(revoked["user"], "frank");
    assert_eq!(revoked["status"], "ok");
}

/// The real route's answer to `DELETE /v1/stores/docs/grants/alice`.
const REVOKED_BODY: &str =
    r#"{"store":{"id":"store-docs-id","name":"docs"},"user_id":"u1","user_name":"alice"}"#;

/// A daemon that answers every `DELETE /v1/stores/docs/grants/alice` with
/// `status` and `body`, counting the requests in the returned counter.
fn start_revoke_mock_daemon(status: &'static str, body: &'static str) -> (u16, Arc<AtomicUsize>) {
    start_mock_daemon_for("DELETE /v1/stores/docs/grants/alice ", status, body)
}

/// A daemon that answers every request whose request line starts with
/// `request_prefix` with `status` and `body`, counting those requests in
/// the returned counter; anything else is a `404`.
fn start_mock_daemon_for(
    request_prefix: &'static str,
    status: &'static str,
    body: &'static str,
) -> (u16, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock daemon");
    let port = listener.local_addr().unwrap().port();
    let deletes = Arc::new(AtomicUsize::new(0));
    let counter = deletes.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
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
            let mut request_body = vec![0u8; content_length];
            let _ = reader.read_exact(&mut request_body);

            let (status, json_body) = if request_line.starts_with(request_prefix) {
                counter.fetch_add(1, Ordering::SeqCst);
                (status, body)
            } else {
                (
                    "404 Not Found",
                    r#"{"code":"internal","message":"unhandled mock route"}"#,
                )
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{json_body}",
                json_body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    (port, deletes)
}

fn revoke_via_daemon(dir: &TempDir, port: u16) -> Command {
    let mut command = cmd_with_dir(dir);
    command
        .env("LOCALDB_DAEMON_URL", format!("http://127.0.0.1:{port}"))
        .env("LOCALDB_API_KEY", "ldb_admin_key")
        .args(["--json", "store", "revoke", "docs", "alice", "--yes"]);
    command
}

#[test]
fn store_revoke_json_reports_the_store_object_via_daemon() {
    let dir = TempDir::new().unwrap();
    write_default_config(&dir);
    let (port, _) = start_revoke_mock_daemon("200 OK", REVOKED_BODY);

    let revoked = json_stdout(&mut revoke_via_daemon(&dir, port));

    assert_eq!(
        revoked["store"],
        serde_json::json!({ "id": "store-docs-id", "name": "docs" })
    );
    assert_eq!(revoked["user"], "alice");
    assert_eq!(revoked["status"], "ok");
}

/// A daemon answer without the store identity — a `204` with no body, or a
/// `200` whose body lacks `store` or carries an empty id, name or user
/// name — cannot be reported as a `--json` success: the revoke exits 1
/// with an internal error saying the grant may be gone and where to check,
/// and is not retried.
#[test]
fn store_revoke_json_without_the_store_identity_is_an_internal_error() {
    for (status, body) in [
        ("204 No Content", ""),
        ("200 OK", r#"{"user_id":"u1","user_name":"alice"}"#),
        (
            "200 OK",
            r#"{"store":{"id":"store-docs-id"},"user_name":"alice"}"#,
        ),
        (
            "200 OK",
            r#"{"store":{"id":"","name":"docs"},"user_name":"alice"}"#,
        ),
        (
            "200 OK",
            r#"{"store":{"id":"store-docs-id","name":""},"user_name":"alice"}"#,
        ),
        (
            "200 OK",
            r#"{"store":{"id":"store-docs-id","name":"docs"},"user_name":""}"#,
        ),
    ] {
        let dir = TempDir::new().unwrap();
        write_default_config(&dir);
        let (port, deletes) = start_revoke_mock_daemon(status, body);

        let output = revoke_via_daemon(&dir, port).output().unwrap();

        assert_eq!(output.status.code(), Some(1), "{status} {body}");
        let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(error["error"], "internal");
        assert!(error["message"]
            .as_str()
            .is_some_and(|m| m.contains("did not confirm the store identity")
                && m.contains("may have been revoked")
                && m.contains("GET /v1/stores/docs/grants")));
        assert_eq!(
            deletes.load(Ordering::SeqCst),
            1,
            "the DELETE is not retried"
        );
    }
}

/// Through a daemon, `store grant` puts the store name in the path and the
/// user in the JSON body, and `store revoke` puts both in the path: each
/// path segment is percent-encoded whole, so a name carrying `/`, `?`, `#`,
/// `%` or a space reaches the daemon as one segment that decodes back to it.
#[test]
fn grant_and_revoke_via_daemon_percent_encode_each_path_segment() {
    let dir = TempDir::new().unwrap();
    write_default_config(&dir);
    let store = "my docs#1";
    let user = "a/b?c#d%e f";

    let (port, grants) = start_mock_daemon_for(
        "POST /v1/stores/my%20docs%231/grants ",
        "200 OK",
        r#"{"store":{"id":"s1","name":"my docs#1"},"user_id":"u1","user_name":"a/b?c#d%e f"}"#,
    );
    cmd_with_dir(&dir)
        .env("LOCALDB_DAEMON_URL", format!("http://127.0.0.1:{port}"))
        .env("LOCALDB_API_KEY", "ldb_admin_key")
        .args(["--json", "store", "grant", store, user])
        .assert()
        .success();
    assert_eq!(grants.load(Ordering::SeqCst), 1);

    let (port, revokes) = start_mock_daemon_for(
        "DELETE /v1/stores/my%20docs%231/grants/a%2Fb%3Fc%23d%25e%20f ",
        "200 OK",
        r#"{"store":{"id":"s1","name":"my docs#1"},"user_id":"u1","user_name":"a/b?c#d%e f"}"#,
    );
    let revoked = json_stdout(
        cmd_with_dir(&dir)
            .env("LOCALDB_DAEMON_URL", format!("http://127.0.0.1:{port}"))
            .env("LOCALDB_API_KEY", "ldb_admin_key")
            .args(["--json", "store", "revoke", store, user, "--yes"]),
    );
    assert_eq!(revokes.load(Ordering::SeqCst), 1);
    assert_eq!(revoked["user"], user);
}

/// Embedded `store grant`/`store revoke` refuse an identifier that is one
/// user's name and another user's id, as the daemon's routes do, with the
/// same `invalid_request` (exit 2) — never silently picking the named user.
#[test]
fn embedded_grant_and_revoke_refuse_a_name_that_is_another_users_id() {
    let dir = TempDir::new().unwrap();
    write_default_config(&dir);
    add_shared_store(&dir, "shared-notes");
    let victim = json_stdout(cmd_with_dir(&dir).args(["--json", "user", "add", "victim"]));
    let victim_id = victim["id"].as_str().unwrap().to_string();
    // A row written before names were validated: named with the victim's id.
    execute_sql(
        &dir,
        "INSERT INTO users (id, name, role, created_at) VALUES (?1, ?2, 'member', ?3)",
        vec![
            "01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string(),
            victim_id.clone(),
            "2026-01-01T00:00:00Z".to_string(),
        ],
    );
    json_stdout(cmd_with_dir(&dir).args(["--json", "store", "grant", "shared-notes", "victim"]));

    for args in [
        vec!["--json", "store", "grant", "shared-notes", &victim_id],
        vec![
            "--json",
            "store",
            "revoke",
            "shared-notes",
            &victim_id,
            "--yes",
        ],
    ] {
        let output = cmd_with_dir(&dir).args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(error["error"], "invalid_request");
    }

    // The victim's grant survived the refused revoke; by name it goes.
    let revoked = json_stdout(cmd_with_dir(&dir).args([
        "--json",
        "store",
        "revoke",
        "shared-notes",
        "victim",
        "--yes",
    ]));
    assert_eq!(revoked["user"], "victim");
}
