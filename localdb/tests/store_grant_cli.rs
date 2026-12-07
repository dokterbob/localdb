//! `localdb store grant|revoke --json`: both report the store as an
//! `{id, name}` object, embedded and daemon-routed alike.

use assert_cmd::Command;
use std::io::{BufRead, BufReader, Read, Write};
use tempfile::TempDir;

fn cmd_with_dir(dir: &TempDir) -> Command {
    let mut c = Command::cargo_bin("localdb").expect("localdb binary must exist");
    c.env("LOCALDB_CONFIG", dir.path().join("config.yaml"));
    c
}

fn write_default_config(dir: &TempDir) {
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let config = format!(
        "version: 1\npaths:\n  data: {}\ndefaults:\n  indexing:\n    embedding:\n      provider: fake\n      model: bge-small-en-v1.5\n",
        data_dir.to_string_lossy()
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

#[test]
fn store_grant_and_revoke_json_report_the_same_store_object_direct_db() {
    let dir = TempDir::new().unwrap();
    write_default_config(&dir);
    cmd_with_dir(&dir)
        .args(["store", "add", "shared-notes"])
        .assert()
        .success();
    let db_path = dir.path().join("data").join("localdb.db");
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let db = libsql::Builder::new_local(db_path.to_str().unwrap())
            .build()
            .await
            .unwrap();
        db.connect()
            .unwrap()
            .execute(
                "UPDATE stores SET visibility = 'shared' WHERE name = 'shared-notes'",
                (),
            )
            .await
            .unwrap();
    });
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

/// A daemon that answers one `DELETE /v1/stores/docs/grants/alice` with the
/// revoked grant's identity, as the real route does.
fn start_revoke_mock_daemon() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock daemon");
    let port = listener.local_addr().unwrap().port();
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
            let mut body = vec![0u8; content_length];
            let _ = reader.read_exact(&mut body);

            let (status, json_body) = if request_line
                .starts_with("DELETE /v1/stores/docs/grants/alice ")
            {
                (
                    "200 OK",
                    r#"{"store":{"id":"store-docs-id","name":"docs"},"user_id":"u1","user_name":"alice"}"#,
                )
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
    port
}

#[test]
fn store_revoke_json_reports_the_store_object_via_daemon() {
    let dir = TempDir::new().unwrap();
    write_default_config(&dir);
    let port = start_revoke_mock_daemon();

    let revoked = json_stdout(
        cmd_with_dir(&dir)
            .env("LOCALDB_DAEMON_URL", format!("http://127.0.0.1:{port}"))
            .env("LOCALDB_API_KEY", "ldb_admin_key")
            .args(["--json", "store", "revoke", "docs", "alice", "--yes"]),
    );

    assert_eq!(
        revoked["store"],
        serde_json::json!({ "id": "store-docs-id", "name": "docs" })
    );
    assert_eq!(revoked["user"], "alice");
    assert_eq!(revoked["status"], "ok");
}
