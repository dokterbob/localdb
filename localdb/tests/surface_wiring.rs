//! Binary-level wiring tests for `localdb mcp` (T10) and `localdb serve` (T11).
//!
//! T10/T11 implemented the MCP server and HTTP daemon as library crates with
//! their own tests, but the `localdb` binary surface must actually dispatch to
//! them. These tests drive the real binary as a subprocess, per
//! specs/05-surfaces.md §2 (CLI), §3 (HTTP API), §4 (MCP).

use assert_cmd::Command;
use std::io::{BufRead, BufReader, Read, Write};
use tempfile::TempDir;

fn cmd() -> Command {
    Command::cargo_bin("localdb").expect("localdb binary must exist")
}

fn cmd_with_dir(dir: &TempDir) -> Command {
    let mut c = cmd();
    c.env("LOCALDB_CONFIG", dir.path().join("config.yaml"));
    c
}

/// Write a config with `paths.data` inside the temp dir plus optional extra YAML.
/// Always pins `provider: fake` so tests run offline without an API key.
fn write_config(dir: &TempDir, extra: &str) {
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let config = format!(
        "version: 1\npaths:\n  data: {}\ndefaults:\n  indexing:\n    embedding:\n      provider: fake\n      model: bge-small-en-v1.5\n{}",
        data_dir.to_string_lossy(),
        extra
    );
    std::fs::write(dir.path().join("config.yaml"), &config).unwrap();
}

/// Seed a store named `notes` with one indexed markdown file.
fn seed_indexed_store(dir: &TempDir) {
    let corpus = dir.path().join("corpus");
    std::fs::create_dir_all(&corpus).unwrap();
    std::fs::write(
        corpus.join("zebra.md"),
        "# Zebra facts\n\nZebras have distinctive stripe patterns used for identification.\n",
    )
    .unwrap();
    cmd_with_dir(dir)
        .args(["store", "add", "notes"])
        .assert()
        .success();
    cmd_with_dir(dir)
        .args([
            "source",
            "add",
            corpus.to_str().unwrap(),
            "--store",
            "notes",
        ])
        .assert()
        .success();
    cmd_with_dir(dir)
        .args(["index", "--store", "notes"])
        .assert()
        .success();
}

// ---------------------------------------------------------------------------
// MCP over stdio
// ---------------------------------------------------------------------------

/// The `structuredContent` of a raw `tools/call` response line, after
/// asserting that its one text block holds exactly the same JSON.
fn structured_content(response: &serde_json::Value) -> &serde_json::Value {
    let (structured, text) = result_parts(response);
    assert_eq!(structured, &text);
    structured
}

/// [`structured_content`] for a result relayed by the proxy, which parses and
/// rewrites `structuredContent` but not the text block. `serde_json`'s default
/// float parsing can move a score by one unit in the last place each time, so
/// the text is put through the same extra round before comparing.
fn relayed_structured_content(response: &serde_json::Value) -> &serde_json::Value {
    let (structured, text) = result_parts(response);
    let reparsed: serde_json::Value = serde_json::from_str(&text.to_string()).unwrap();
    assert_eq!(structured, &reparsed);
    structured
}

/// The `structuredContent` and the parsed text block of a successful raw
/// `tools/call` response.
fn result_parts(response: &serde_json::Value) -> (&serde_json::Value, serde_json::Value) {
    assert!(
        response["error"].is_null(),
        "tools/call errored: {response}"
    );
    let result = &response["result"];
    assert_eq!(result["isError"], false, "{response}");
    let content = result["content"].as_array().expect("content array");
    assert_eq!(content.len(), 1, "{response}");
    let text = content[0]["text"].as_str().expect("a text block");
    let parsed = serde_json::from_str(text).expect("the whole text block is JSON");
    (&result["structuredContent"], parsed)
}

/// Assert `structured` is a search result citing the seeded corpus.
fn assert_cites_zebra(structured: &serde_json::Value) {
    let citations = structured["citations"].as_array().expect("citations");
    let mut snippets = citations.iter().filter_map(|c| c["snippet"].as_str());
    assert!(
        snippets.any(|s| s.contains("stripe patterns")),
        "search result must cite the corpus: {structured}"
    );
}

/// `localdb mcp` must speak MCP over stdio: initialize → tools/list →
/// tools/call search against an indexed store, then exit 0 on stdin EOF.
#[test]
fn mcp_stdio_initialize_tools_list_and_search() {
    let dir = TempDir::new().unwrap();
    write_config(&dir, "");
    seed_indexed_store(&dir);

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test-client","version":"0.0.1"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"search","arguments":{"query":"zebra stripes"}}}"#,
        "\n",
    );

    let assert = cmd_with_dir(&dir)
        .arg("mcp")
        .write_stdin(input)
        .assert()
        .success();

    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let responses: Vec<serde_json::Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("each stdout line is JSON"))
        .collect();
    // initialize + tools/list + tools/call get responses; the notification does not.
    assert_eq!(responses.len(), 3, "stdout was: {stdout}");

    let init = &responses[0];
    assert_eq!(init["id"], 1);
    assert!(
        init["result"]["protocolVersion"].is_string(),
        "initialize result must carry protocolVersion: {init}"
    );

    let tools = &responses[1];
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .expect("tools/list result.tools is an array")
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for expected in ["search", "get_document", "get_chunks", "list_stores"] {
        assert!(
            names.contains(&expected),
            "missing tool {expected}: {names:?}"
        );
    }

    assert_cites_zebra(structured_content(&responses[2]));
}

/// `--allow-write` is parsed but must be rejected at tool level in v1
/// (server still starts and serves read-only tools).
#[test]
fn mcp_allow_write_flag_still_serves_tools() {
    let dir = TempDir::new().unwrap();
    write_config(&dir, "");

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test-client","version":"0.0.1"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
    );
    let assert = cmd_with_dir(&dir)
        .args(["mcp", "--allow-write"])
        .write_stdin(input)
        .assert()
        .success();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("tools"), "stdout was: {stdout}");
}

/// Phase 3: `localdb mcp` delegates to a running daemon's `/mcp` HTTP route
/// (Phase 2's mount) instead of opening the store embedded, when a daemon is
/// already up — proven by a real two-subprocess round trip, not a mock.
///
/// Also verifies that `--store` is *honored* in proxied mode
/// (specs/05-surfaces.md §4.2.1). This assertion used to be its exact
/// inverse — it pinned a warning saying the flag was ignored, which was the
/// documented v1 gap until issue #201 showed that "ignored" meant silently
/// serving the daemon's **full** store set precisely when the caller had
/// asked to narrow it.
#[test]
fn mcp_stdio_proxies_to_running_daemon() {
    let dir = TempDir::new().unwrap();
    write_config(&dir, "server:\n  port: 0\n");
    seed_indexed_store(&dir);

    let bin = assert_cmd::cargo::cargo_bin("localdb");
    let mut daemon = std::process::Command::new(&bin)
        .arg("serve")
        .env("LOCALDB_CONFIG", dir.path().join("config.yaml"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn localdb serve");

    let daemon_stdout = daemon.stdout.take().unwrap();
    let mut reader = BufReader::new(daemon_stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read announce line");
    let addr = line
        .split("http://")
        .nth(1)
        .unwrap_or_else(|| panic!("announce line must contain http:// URL, got: {line}"))
        .trim()
        .trim_end_matches('/')
        .to_string();
    let base_url = format!("http://{addr}");

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test-client","version":"0.0.1"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_stores","arguments":{}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"search","arguments":{"query":"zebra stripes"}}}"#,
        "\n",
    );

    // `--store notes` is passed on purpose: proxied mode must *honor* it.
    // `notes` is the store `seed_indexed_store` creates, so this is a valid
    // name — an invalid one would now exit 3 before serving anything.
    let assert = cmd_with_dir(&dir)
        .env("LOCALDB_DAEMON_URL", &base_url)
        .args(["mcp", "--store", "notes"])
        .write_stdin(input)
        .assert()
        .success();

    daemon.kill().ok();
    daemon.wait().ok();

    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let responses: Vec<serde_json::Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("each stdout line is JSON"))
        .collect();
    assert_eq!(responses.len(), 4, "stdout was: {stdout}");

    // Index by JSON-RPC id rather than arrival position: the proxy issues its
    // own upstream calls, so responses are correlated by id, not ordered.
    let by_id = |id: u64| -> &serde_json::Value {
        responses
            .iter()
            .find(|r| r["id"].as_u64() == Some(id))
            .unwrap_or_else(|| panic!("no response with id {id}; stdout was: {stdout}"))
    };

    let tools = by_id(2);
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .expect("tools/list result.tools is an array")
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for expected in ["search", "get_document", "get_chunks", "list_stores"] {
        assert!(
            names.contains(&expected),
            "missing tool {expected} via daemon-proxied mcp: {names:?}"
        );
    }

    // The scope reached the daemon: `list_stores` came back filtered to the
    // one store named by `--store`, over a real HTTP hop to a real daemon.
    let listed = structured_content(by_id(3));
    let stores = listed["stores"].as_array().expect("stores array");
    assert_eq!(
        stores.len(),
        1,
        "a --store-scoped proxy must expose exactly the scoped store: {listed}"
    );
    assert_eq!(stores[0]["name"], "notes");
    assert_cites_zebra(relayed_structured_content(by_id(4)));

    // And the old "not honored" warning is gone — its presence would mean
    // the #201 regression is back.
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
    assert!(
        !stderr.contains("--store is not honored"),
        "proxied mode now enforces --store rather than warning it away: {stderr}"
    );
}

/// Codex review fix (PR #145): when `LOCALDB_DAEMON_URL` points at an
/// unreachable daemon (stale env var, or the daemon died between
/// `probe_daemon` and the actual `/mcp` connect), `run_mcp_async` must map
/// the connect failure to `daemon_unreachable` (exit 5) — not `internal`
/// (exit 1) — matching every other daemon-backed CLI path.
/// `probe_daemon` trusts `LOCALDB_DAEMON_URL` unconditionally (no health
/// probe when the override is set — see `daemon_client::probe_daemon`), so
/// pointing it at a closed TCP port reliably drives the `Proxied` branch's
/// `ProxyHandler::connect` into a connection failure.
#[test]
fn mcp_stdio_daemon_unreachable_maps_to_daemon_unreachable_exit_code() {
    let dir = TempDir::new().unwrap();
    write_config(&dir, "");

    let closed_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
        // listener drops here, closing the port.
    };
    let stale_url = format!("http://127.0.0.1:{closed_port}");

    let assert = cmd_with_dir(&dir)
        .env("LOCALDB_DAEMON_URL", &stale_url)
        .arg("mcp")
        .write_stdin("")
        .assert()
        .code(5);

    let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
    assert!(
        stderr.contains("daemon_unreachable") || stderr.contains("daemon"),
        "expected a daemon-unreachable error, got stderr: {stderr}"
    );
}

/// Issue #147: a failed proxy connect must not fail *silently* — before this
/// fix, the only signal was `exit_err`'s generic "error: daemon is
/// unreachable" line, with the actual transport-level reason (e.g.
/// connection refused) discarded. `run_mcp_async`'s
/// `Err(ProxyConnectError::Unreachable(e))` arm now emits a `tracing::warn!`
/// carrying `e` before exiting; `localdb/src/main.rs`'s default log filter
/// (`warn,pdf_oxide=off`) means this shows up on stderr with no `RUST_LOG`
/// needed, exactly like every other daemon-connection diagnostic this ticket
/// adds. Reuses the same closed-port setup as
/// `mcp_stdio_daemon_unreachable_maps_to_daemon_unreachable_exit_code` (a
/// single client process is sufficient to drive the connect failure — no
/// second `localdb serve` process is needed to prove the warning fires, so a
/// full two-process test would be disproportionate here).
#[test]
fn mcp_stdio_daemon_unreachable_logs_a_warning() {
    let dir = TempDir::new().unwrap();
    write_config(&dir, "");

    let closed_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
        // listener drops here, closing the port.
    };
    let stale_url = format!("http://127.0.0.1:{closed_port}");

    let assert = cmd_with_dir(&dir)
        .env("LOCALDB_DAEMON_URL", &stale_url)
        .arg("mcp")
        .write_stdin("")
        .assert()
        .code(5);

    let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
    assert!(
        stderr.contains("WARN"),
        "expected a WARN-level log line, got stderr: {stderr}"
    );
    assert!(
        stderr.contains("mcp proxy: failed to connect to daemon"),
        "expected the proxy-connect warning, got stderr: {stderr}"
    );
    assert!(
        stderr.contains(&stale_url),
        "expected the warning to name the unreachable daemon URL, got stderr: {stderr}"
    );
}

/// Codex review (P2): a malformed `--store` name must be rejected as
/// `invalid_request`/exit 2 in proxied mode too, matching embedded mode and
/// every other store-scoped command — not surface as `store_not_found`/exit 3
/// merely because the daemon's store set happens not to contain `../evil`.
///
/// `LOCALDB_DAEMON_URL` pointing at a *closed* port is what makes this sharp:
/// `probe_daemon` trusts the override without a health check, so the proxied
/// branch is definitely taken, and the connect that follows would definitely
/// fail with exit 5. Getting exit 2 therefore proves the name was rejected
/// before anything touched the network.
#[test]
fn mcp_proxied_traversal_store_name_exits_2_before_connecting() {
    let dir = TempDir::new().unwrap();
    write_config(&dir, "");

    let closed_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
        // listener drops here, closing the port.
    };
    let stale_url = format!("http://127.0.0.1:{closed_port}");

    let assert = cmd_with_dir(&dir)
        .env("LOCALDB_DAEMON_URL", &stale_url)
        .args(["--store", "../evil", "mcp"])
        .write_stdin("")
        .assert()
        .code(2);

    let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
    assert!(
        !stderr.contains("store not found"),
        "a malformed name is invalid usage, not a missing store: {stderr}"
    );
}

/// Stamp `PRAGMA user_version = version` on a raw db file at `path`, bypassing
/// any of the CLI's normal open paths — simulates a schema-too-new local
/// store. Copied from `cli_integration.rs`'s helper of the same name: each
/// file under `tests/` is its own compilation unit, so it can't be shared
/// directly.
async fn stamp_user_version(path: &std::path::Path, version: i64) {
    let db = libsql::Builder::new_local(path).build().await.unwrap();
    let conn = db.connect().unwrap();
    conn.query(&format!("PRAGMA user_version = {version}"), ())
        .await
        .unwrap();
}

/// Regression test for issue #187 review, PR #212 finding: `run_mcp_async`
/// called `load_app_db` — opening the local `AppDb` — *before* `probe_daemon`,
/// even though the proxied (`DaemonState::Running`) branch below never uses
/// `db`. So a broken local store (unwritable, locked, schema-too-new) would
/// `exit_err` on the open and never reach the daemon probe at all — the same
/// bug class `command_table::dispatch`'s lazy `open_db` closure (issue #187
/// review, finding G4) fixed for every table-driven command. `mcp` is
/// hand-rolled (it never went through `dispatch`), so it needed its own fix.
///
/// This breaks `dir`'s local db deterministically (stamps a schema version
/// this build's migration chain will never reach, the same technique
/// `cli_integration.rs`'s
/// `source_list_routes_to_daemon_when_local_db_schema_is_incompatible` uses)
/// and points `LOCALDB_DAEMON_URL` at a real, healthy `localdb serve` daemon
/// running against a *separate* data directory — proving the fix with a real
/// two-subprocess MCP round trip, the same idiom
/// `mcp_stdio_proxies_to_running_daemon` uses, rather than a mock (a mock
/// HTTP server can't speak the real `/mcp` streamable-HTTP protocol
/// `ProxyHandler::connect` needs).
///
/// Before the fix: `cmd_with_dir(&dir)` opens `dir`'s broken local db before
/// ever consulting `LOCALDB_DAEMON_URL`, so this exits 2 (invalid_config)
/// without ever reaching the proxy branch — red. After the fix: the local db
/// is opened lazily, only from the embedded branch, so the daemon probe (which
/// trusts `LOCALDB_DAEMON_URL` unconditionally) routes to the healthy daemon
/// and the broken local db is never touched — green.
#[test]
fn mcp_routes_to_daemon_when_local_db_schema_is_incompatible() {
    let dir = TempDir::new().unwrap();
    write_config(&dir, "");
    let data_dir = dir.path().join("data");
    let db_path = data_dir.join("localdb.db");

    // `store add` creates a fresh store at head, seeding a real schema this
    // binary understands and can open normally.
    cmd_with_dir(&dir)
        .args(["store", "add", "s1"])
        .assert()
        .success();

    // Stamp a schema version far beyond anything this binary's migration
    // chain will ever reach, so any subsequent `AppDb::open` on this file
    // hits `VersionDisposition::TooNew` -> `Error::InvalidConfig`.
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(stamp_user_version(&db_path, 999_999));

    // A separate, healthy daemon: its own config and data directory,
    // unrelated to the broken db above, so it starts and opens its own store
    // normally.
    let daemon_dir = TempDir::new().unwrap();
    write_config(&daemon_dir, "server:\n  port: 0\n");
    seed_indexed_store(&daemon_dir);

    let bin = assert_cmd::cargo::cargo_bin("localdb");
    let mut daemon = std::process::Command::new(&bin)
        .arg("serve")
        .env("LOCALDB_CONFIG", daemon_dir.path().join("config.yaml"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn localdb serve");

    let daemon_stdout = daemon.stdout.take().unwrap();
    let mut reader = BufReader::new(daemon_stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read announce line");
    let addr = line
        .split("http://")
        .nth(1)
        .unwrap_or_else(|| panic!("announce line must contain http:// URL, got: {line}"))
        .trim()
        .trim_end_matches('/')
        .to_string();
    let base_url = format!("http://{addr}");

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test-client","version":"0.0.1"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
    );

    // `dir`'s local db is broken; `LOCALDB_DAEMON_URL` points at the separate,
    // healthy daemon above.
    let assert = cmd_with_dir(&dir)
        .env("LOCALDB_DAEMON_URL", &base_url)
        .arg("mcp")
        .write_stdin(input)
        .assert()
        .success();

    daemon.kill().ok();
    daemon.wait().ok();

    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let responses: Vec<serde_json::Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("each stdout line is JSON"))
        .collect();
    assert_eq!(responses.len(), 2, "stdout was: {stdout}");

    let tools = &responses[1];
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .expect("tools/list result.tools is an array")
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for expected in ["search", "get_document", "get_chunks", "list_stores"] {
        assert!(
            names.contains(&expected),
            "missing tool {expected} via daemon-proxied mcp: {names:?}"
        );
    }
}

/// Against a daemon that requires authentication, `localdb mcp` and an
/// ordinary daemon-attached command explain a `401` identically: by which
/// credential was sent, if any. Always exit 6.
#[test]
fn mcp_and_status_explain_a_401_by_the_credential_sent() {
    let daemon_dir = TempDir::new().unwrap();
    write_config(&daemon_dir, "server:\n  port: 0\n  auth: required\n");
    let mut daemon = std::process::Command::new(assert_cmd::cargo::cargo_bin("localdb"))
        .arg("serve")
        .env("LOCALDB_CONFIG", daemon_dir.path().join("config.yaml"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn localdb serve");
    // Held until the end: the daemon prints more than the announce line.
    let mut reader = BufReader::new(daemon.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).expect("read announce line");
    let addr = line.split("http://").nth(1).expect("announced URL").trim();
    let base_url = format!("http://{addr}");

    let anonymous = TempDir::new().unwrap();
    write_config(&anonymous, "");
    let logged_in = TempDir::new().unwrap();
    write_config(&logged_in, "");
    let credentials = logged_in.path().join("credentials.json");
    std::fs::write(
        &credentials,
        format!(r#"{{"version":1,"credentials":{{"{base_url}":{{"secret":"ldb_stale"}}}}}}"#),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    let mut outcomes = Vec::new();
    for (dir, api_key, expected) in [
        (
            &anonymous,
            "",
            "not authenticated; run `localdb login` or set LOCALDB_API_KEY",
        ),
        (
            &logged_in,
            "",
            "credentials rejected or expired; run `localdb login` to re-authenticate",
        ),
        (
            &logged_in,
            "ldb_wrong",
            "LOCALDB_API_KEY rejected or expired; set a valid key, or unset it and run \
             `localdb login`",
        ),
    ] {
        for command in ["status", "mcp"] {
            let output = cmd_with_dir(dir)
                .env("LOCALDB_DAEMON_URL", &base_url)
                .env("LOCALDB_API_KEY", api_key)
                .arg(command)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            outcomes.push((command, expected, output.status.code(), stderr));
        }
    }
    daemon.kill().ok();
    daemon.wait().ok();

    for (command, expected, code, stderr) in outcomes {
        assert_eq!(code, Some(6), "{command}: {stderr}");
        assert!(
            stderr.contains(expected),
            "{command}: expected {expected:?}, got: {stderr}"
        );
    }
}

// ---------------------------------------------------------------------------
// HTTP daemon
// ---------------------------------------------------------------------------

/// `localdb serve` must start the daemon: announce the listening address,
/// create the discovery socket, and answer GET /v1/status over HTTP.
#[test]
fn serve_starts_listens_and_serves_status() {
    let dir = TempDir::new().unwrap();
    // Port 0: let the OS pick a free port; the binary must announce the real one.
    write_config(&dir, "server:\n  port: 0\n");

    let bin = assert_cmd::cargo::cargo_bin("localdb");
    let mut child = std::process::Command::new(bin)
        .arg("serve")
        .env("LOCALDB_CONFIG", dir.path().join("config.yaml"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn localdb serve");

    // The first stdout line must announce the bound address.
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read announce line");
    let addr = line
        .split("http://")
        .nth(1)
        .unwrap_or_else(|| panic!("announce line must contain http:// URL, got: {line}"))
        .trim()
        .trim_end_matches('/')
        .to_string();

    // Discovery socket must exist.
    let sock = dir.path().join("data").join("daemon.sock");
    assert!(sock.exists(), "daemon.sock must be created at {sock:?}");

    // Raw HTTP GET /v1/status.
    let mut stream = std::net::TcpStream::connect(&addr).expect("connect to daemon");
    write!(
        stream,
        "GET /v1/status HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();

    child.kill().ok();
    child.wait().ok();

    assert!(
        response.starts_with("HTTP/1.1 200"),
        "GET /v1/status must return 200, got: {response}"
    );
    assert!(
        response.contains("\"daemon\":true") && response.contains("store_count"),
        "/v1/status body must report daemon status and store_count: {response}"
    );
}

// ---------------------------------------------------------------------------
// Unified async job model, daemon-routed (issue #187 stage 3)
// ---------------------------------------------------------------------------

/// Real two-process end-to-end: `localdb serve` (a genuine daemon, no mock)
/// → `localdb store add` + `localdb source add` (routed to it over HTTP,
/// D3: auto-index now runs for a daemon-routed `source add` too) → `localdb
/// search` (also daemon-routed) finds the indexed content.
///
/// Embedder: `provider: fake` (`write_config`'s default, the same one every
/// other `surface_wiring`/`cli_integration` test uses) — a real local-model
/// download is unacceptable in a test, and `fake` is already the
/// established offline stand-in throughout this crate, so no new stub HTTP
/// embedding server is needed.
///
/// Asserts the parts D3 and the unified job model actually promise:
/// - `source add`'s stdout confirms the add went through the daemon.
/// - stderr shows live auto-index progress (the plain-mode progress sink,
///   since stderr is piped rather than a TTY here) — proving the daemon
///   branch actually attached to the job instead of just printing
///   "submitted".
/// - the auto-index summary reports a nonzero indexed/chunk count.
/// - a subsequent `localdb search` (also daemon-routed, since the daemon is
///   still up) finds the content by a distinctive word from the fixture.
#[test]
fn daemon_source_add_auto_indexes_and_is_searchable() {
    let dir = TempDir::new().unwrap();
    write_config(&dir, "server:\n  port: 0\n");

    let bin = assert_cmd::cargo::cargo_bin("localdb");
    let mut daemon = std::process::Command::new(&bin)
        .arg("serve")
        .env("LOCALDB_CONFIG", dir.path().join("config.yaml"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn localdb serve");

    let daemon_stdout = daemon.stdout.take().unwrap();
    let mut reader = BufReader::new(daemon_stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read announce line");
    let addr = line
        .split("http://")
        .nth(1)
        .unwrap_or_else(|| panic!("announce line must contain http:// URL, got: {line}"))
        .trim()
        .trim_end_matches('/')
        .to_string();
    let base_url = format!("http://{addr}");

    // `source add`'s daemon branch defaults to the store named "default"
    // (specs/05-surfaces.md §2.2) — it must already exist, same as the
    // embedded path.
    cmd_with_dir(&dir)
        .env("LOCALDB_DAEMON_URL", &base_url)
        .args(["store", "add", "default"])
        .assert()
        .success();

    let fixture = dir.path().join("e2e-docs");
    std::fs::create_dir_all(&fixture).unwrap();
    std::fs::write(
        fixture.join("quokka.md"),
        "# Quokka facts\n\nQuokkas are small marsupials known for their friendly smiles.\n",
    )
    .unwrap();

    let add_output = cmd_with_dir(&dir)
        .env("LOCALDB_DAEMON_URL", &base_url)
        .args(["source", "add", fixture.to_str().unwrap()])
        .output()
        .expect("run source add");

    if !add_output.status.success() {
        daemon.kill().ok();
        daemon.wait().ok();
        panic!(
            "daemon-routed source add failed: stdout={}\nstderr={}",
            String::from_utf8_lossy(&add_output.stdout),
            String::from_utf8_lossy(&add_output.stderr)
        );
    }

    // Issue #187 review, finding 1: the daemon-only "(via daemon)" text
    // suffix is gone — daemon-routed `source add` now prints byte-identical
    // output to embedded mode (mode is not part of the result; the request
    // actually reaching the daemon is instead confirmed below by the
    // auto-index progress lines, which only the daemon branch produces via
    // `job_attach::run_daemon_store_job`'s SSE attach).
    let add_stdout = String::from_utf8_lossy(&add_output.stdout).to_string();
    assert!(
        add_stdout.contains("Added source ") && add_stdout.contains("to store 'default'"),
        "expected the same success line embedded mode prints: {add_stdout}"
    );
    assert!(
        !add_stdout.contains("(via daemon)"),
        "the daemon-only '(via daemon)' suffix must be gone: {add_stdout}"
    );

    // D3: the daemon branch now auto-indexes too — the plain-mode progress
    // sink (stderr is piped, not a TTY, under `assert_cmd`) must show the
    // job's real outcome, not just a submission acknowledgement.
    //
    // Deliberately NOT asserted: live per-document `Indexing ...` frames.
    // With a near-instant fake-embedder job the SSE subscribe can land
    // after the job already finished, in which case the attach path
    // correctly receives only the terminal event (late-subscribe contract,
    // issue #83) and prints only the summary — a timing race, observed on
    // CI. The summary line below is the deterministic proof of attachment:
    // it is rendered from the terminal job event's stats, which the old
    // fire-and-forget daemon branch (it printed "submitted", polled
    // nothing) could never produce.
    let add_stderr = String::from_utf8_lossy(&add_output.stderr).to_string();
    assert!(
        add_stderr.contains("Auto-indexing source"),
        "expected the auto-indexing announcement on stderr: {add_stderr}"
    );
    assert!(
        add_stderr.contains("indexed 1 docs") && add_stderr.contains("2 chunks"),
        "expected the attached job's terminal summary with real nonzero stats on stderr, \
         proving the daemon branch attached to the job rather than just printing \
         'submitted': {add_stderr}"
    );
    assert!(
        !add_stderr.contains("submitted"),
        "the old fire-and-forget submission hint must be gone: {add_stderr}"
    );

    // Now confirm via an explicit `index --json` that the auto-indexed
    // content actually landed: a plain re-run should report the source as
    // already up to date (docs_skipped > 0), never "no sources to index".
    let index_output = cmd_with_dir(&dir)
        .env("LOCALDB_DAEMON_URL", &base_url)
        .args(["--json", "index"])
        .output()
        .expect("run index --json");
    assert!(
        index_output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&index_output.stderr)
    );
    let index_v: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&index_output.stdout)).unwrap();
    assert!(
        index_v["docs_skipped"].as_u64().unwrap_or(0) > 0,
        "the auto-indexed document must already be up to date on a follow-up index: {index_v}"
    );

    // `localdb search` (daemon-routed, per `search_routes_to_daemon_when_running`
    // — the daemon is still up) must find the content by a word unique to
    // the fixture.
    let search_output = cmd_with_dir(&dir)
        .env("LOCALDB_DAEMON_URL", &base_url)
        .args(["--json", "search", "quokka marsupial"])
        .output()
        .expect("run search");

    daemon.kill().ok();
    daemon.wait().ok();

    assert!(
        search_output.status.success(),
        "search failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&search_output.stdout),
        String::from_utf8_lossy(&search_output.stderr)
    );
    let search_v: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&search_output.stdout)).unwrap();
    let citations = search_v["citations"]
        .as_array()
        .expect("search --json returns a citations array");
    assert!(
        !citations.is_empty(),
        "search must find the auto-indexed quokka content: {search_v}"
    );
}
