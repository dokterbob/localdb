use super::*;
use tempfile::TempDir;

/// Write `body` as a credentials file with the `0600` mode localdb itself
/// writes, which a read requires.
fn write_credentials(dir: &TempDir, body: &str) -> PathBuf {
    let path = dir.path().join("credentials.json");
    std::fs::write(&path, body).unwrap();
    set_mode(&path, 0o600);
    path
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

#[test]
fn credentials_path_is_sibling_of_config() {
    assert_eq!(
        credentials_path(Path::new("/etc/localdb/config.yaml")),
        PathBuf::from("/etc/localdb/credentials.json")
    );
}

#[test]
fn lookup_finds_secret_by_base_url() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(
        &dir,
        r#"{"version":1,"credentials":{"http://127.0.0.1:7700":{"secret":"ldb_cached"}}}"#,
    );
    assert_eq!(
        lookup_secret(&path, "http://127.0.0.1:7700").as_deref(),
        Some("ldb_cached")
    );
}

#[test]
fn lookup_normalizes_trailing_slash() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(
        &dir,
        r#"{"version":1,"credentials":{"http://127.0.0.1:7700":{"secret":"ldb_cached"}}}"#,
    );
    assert_eq!(
        lookup_secret(&path, "http://127.0.0.1:7700/").as_deref(),
        Some("ldb_cached")
    );
}

#[test]
fn lookup_returns_none_for_unknown_url() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(
        &dir,
        r#"{"version":1,"credentials":{"http://127.0.0.1:7700":{"secret":"ldb_cached"}}}"#,
    );
    assert_eq!(lookup_secret(&path, "http://10.0.0.5:7700"), None);
}

#[test]
fn lookup_returns_none_for_missing_file() {
    let dir = TempDir::new().unwrap();
    assert_eq!(
        lookup_secret(&dir.path().join("credentials.json"), "http://x"),
        None
    );
}

#[test]
fn lookup_returns_none_for_malformed_json() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(&dir, "not json at all");
    assert_eq!(lookup_secret(&path, "http://127.0.0.1:7700"), None);
}

// Env-key precedence, the credentials-file fallback, and the "nothing
// available" case are pinned at the `daemon_client::fresh_bearer_for_url`
// level (`daemon_client::tests::auth`), the one place that now resolves a
// request's bearer — this module's tests stick to the lookup/write
// primitives it builds on.

// -----------------------------------------------------------------
// Mutation paths must never treat an unreadable/malformed file as empty:
// only a missing file is empty; anything else is a reported error so a
// write/remove can't silently replace credentials it failed to parse.
// -----------------------------------------------------------------

#[test]
fn write_entry_fails_on_malformed_json_instead_of_overwriting() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(&dir, "not json at all");

    let result = write_entry(
        &path,
        "http://127.0.0.1:7700",
        CredentialEntry {
            secret: Some("ldb_new".into()),
            ..Default::default()
        },
    );

    assert!(result.is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "not json at all",
        "a malformed file must be left untouched, not replaced with the new entry alone"
    );
}

#[test]
fn remove_entry_fails_on_malformed_json_instead_of_overwriting() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(&dir, "not json at all");

    let result = remove_entry(&path, "http://127.0.0.1:7700");

    assert!(result.is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json at all");
}

#[test]
fn write_entry_error_names_the_file() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(&dir, "not json at all");

    let error = write_entry(&path, "http://x", CredentialEntry::default()).unwrap_err();

    assert!(
        error.to_string().contains(&path.display().to_string()),
        "error should name the unparseable file: {error}"
    );
}

#[test]
fn write_entry_parse_error_does_not_leak_secret_from_file_contents() {
    // A value of the wrong type (a bare string where a `CredentialEntry`
    // object is expected) makes serde_json quote the offending value in its
    // own message — exactly the shape a hand-edited file holding a real
    // secret would take.
    let dir = TempDir::new().unwrap();
    let path = write_credentials(
        &dir,
        r#"{"version":1,"credentials":{"http://localhost:7700":"ldb_REAL_SECRET"}}"#,
    );

    let error = write_entry(&path, "http://x", CredentialEntry::default()).unwrap_err();

    assert!(
        !format!("{error}").contains("ldb_REAL_SECRET"),
        "Display must not quote the file's secret: {error}"
    );
    assert!(
        !format!("{error:?}").contains("ldb_REAL_SECRET"),
        "Debug must not quote the file's secret: {error:?}"
    );
    assert!(
        error.to_string().contains(&path.display().to_string()),
        "error should still name the unparseable file: {error}"
    );
}

#[test]
fn read_path_warning_does_not_leak_secret_from_file_contents() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(
        &dir,
        r#"{"version":1,"credentials":{"http://localhost:7700":"ldb_REAL_SECRET"}}"#,
    );

    // `load_file_for_read` collapses this to a default and prints
    // `read_path_warning(&error)` on stderr; drive that function directly
    // with the same failure instead of capturing the process's stderr.
    let Err(error) = load_file_for_write(&path) else {
        panic!("this credentials file must fail to load");
    };
    let warning = read_path_warning(&error);

    assert!(
        !warning.contains("ldb_REAL_SECRET"),
        "the read-path warning must not quote the file's secret: {warning}"
    );
    assert!(
        warning.contains(&path.display().to_string()),
        "the warning should still name the unparseable file: {warning}"
    );
}

#[test]
fn write_entry_on_unreadable_directory_path_fails_rather_than_overwriting() {
    // A credentials_file path that is itself a directory can't be read as a
    // file; this must surface as an error, not be treated as "missing".
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("credentials.json");
    std::fs::create_dir(&path).unwrap();

    let result = write_entry(&path, "http://x", CredentialEntry::default());
    assert!(result.is_err());
}

#[test]
fn ensure_loadable_for_write_succeeds_on_missing_file() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("credentials.json");
    assert!(ensure_loadable_for_write(&path).is_ok());
}

#[test]
fn ensure_loadable_for_write_succeeds_on_well_formed_file() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(
        &dir,
        r#"{"version":1,"credentials":{"http://127.0.0.1:7700":{"secret":"ldb_cached"}}}"#,
    );
    assert!(ensure_loadable_for_write(&path).is_ok());
}

#[test]
fn ensure_loadable_for_write_fails_on_malformed_file_and_names_it() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(&dir, "not json at all");

    let error = ensure_loadable_for_write(&path).unwrap_err();
    assert!(
        error.to_string().contains(&path.display().to_string()),
        "error should name the unparseable file: {error}"
    );
}

// -----------------------------------------------------------------
// Temp-file handling: a failed write must never leave the predictable
// final path, or any temp file, behind.
// -----------------------------------------------------------------

#[test]
fn write_file_removes_temp_file_when_rename_fails() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("credentials.json");
    // Occupy the destination with a directory so the final rename fails
    // (a regular file can never be renamed onto an existing directory).
    std::fs::create_dir(&path).unwrap();

    let result = write_file(&path, &CredentialsFile::default());

    assert!(result.is_err());
    let leftover: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
        .collect();
    assert!(
        leftover.is_empty(),
        "a failed rename must not leave a temp file behind: {leftover:?}"
    );
}

// -----------------------------------------------------------------
// Writer, login-token shape, atomicity, permissions
// -----------------------------------------------------------------

#[test]
fn write_entry_then_lookup_round_trips_access_token() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("credentials.json");
    let entry = CredentialEntry {
        secret: None,
        access_token: Some("ldb_access".to_string()),
        refresh_token: Some("ldb_refresh".to_string()),
        access_expires_at: Some("2026-07-07T13:00:00Z".to_string()),
    };
    write_entry(&path, "http://127.0.0.1:7700", entry.clone()).unwrap();

    let found = lookup_entry(&path, "http://127.0.0.1:7700").unwrap();
    assert_eq!(found, entry);
    assert_eq!(
        lookup_secret(&path, "http://127.0.0.1:7700").as_deref(),
        Some("ldb_access"),
        "access_token is preferred over secret when both could apply"
    );
}

#[test]
fn write_entry_preserves_other_base_urls() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("credentials.json");
    write_entry(
        &path,
        "http://127.0.0.1:7700",
        CredentialEntry {
            secret: Some("ldb_one".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    write_entry(
        &path,
        "http://127.0.0.1:7701",
        CredentialEntry {
            secret: Some("ldb_two".to_string()),
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(
        lookup_secret(&path, "http://127.0.0.1:7700").as_deref(),
        Some("ldb_one")
    );
    assert_eq!(
        lookup_secret(&path, "http://127.0.0.1:7701").as_deref(),
        Some("ldb_two")
    );
}

#[test]
fn write_entry_overwrites_same_base_url() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("credentials.json");
    write_entry(
        &path,
        "http://127.0.0.1:7700",
        CredentialEntry {
            secret: Some("ldb_old".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    write_entry(
        &path,
        "http://127.0.0.1:7700",
        CredentialEntry {
            access_token: Some("ldb_new".to_string()),
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(
        lookup_secret(&path, "http://127.0.0.1:7700").as_deref(),
        Some("ldb_new")
    );
}

#[test]
fn write_entry_sets_0600_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("credentials.json");
    write_entry(
        &path,
        "http://127.0.0.1:7700",
        CredentialEntry {
            secret: Some("ldb_secret".to_string()),
            ..Default::default()
        },
    )
    .unwrap();

    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "credentials.json must be 0600, got {mode:o}");
}

#[test]
fn write_entry_leaves_no_leftover_tmp_file() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("credentials.json");
    write_entry(
        &path,
        "http://127.0.0.1:7700",
        CredentialEntry {
            secret: Some("ldb_secret".to_string()),
            ..Default::default()
        },
    )
    .unwrap();

    let leftover: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
        .collect();
    assert!(
        leftover.is_empty(),
        "no temp file should remain after an atomic write: {leftover:?}"
    );
    assert!(path.exists(), "the final credentials.json must exist");
}

#[test]
fn remove_entry_removes_only_the_named_base_url() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("credentials.json");
    write_entry(
        &path,
        "http://127.0.0.1:7700",
        CredentialEntry {
            secret: Some("ldb_one".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    write_entry(
        &path,
        "http://127.0.0.1:7701",
        CredentialEntry {
            secret: Some("ldb_two".to_string()),
            ..Default::default()
        },
    )
    .unwrap();

    let removed = remove_entry(&path, "http://127.0.0.1:7700").unwrap();
    assert!(removed);
    assert!(lookup_entry(&path, "http://127.0.0.1:7700").is_none());
    assert!(lookup_entry(&path, "http://127.0.0.1:7701").is_some());
}

#[test]
fn remove_entry_missing_returns_false() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("credentials.json");
    assert!(!remove_entry(&path, "http://127.0.0.1:7700").unwrap());
}

#[test]
fn legacy_secret_only_file_still_reads_via_lookup_entry() {
    // Backward compatibility: an entry with only `secret` (the legacy shape,
    // or an API key a human pasted in by hand) must still round-trip
    // through the richer `CredentialEntry` struct.
    let dir = TempDir::new().unwrap();
    let path = write_credentials(
        &dir,
        r#"{"version":1,"credentials":{"http://127.0.0.1:7700":{"secret":"ldb_legacy"}}}"#,
    );
    let entry = lookup_entry(&path, "http://127.0.0.1:7700").unwrap();
    assert_eq!(entry.secret.as_deref(), Some("ldb_legacy"));
    assert!(entry.access_token.is_none());
}

// -----------------------------------------------------------------
// A credential belongs to exactly one daemon base URL.
// -----------------------------------------------------------------

#[test]
fn an_origin_entry_is_not_used_for_a_daemon_served_under_a_path_of_it() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(
        &dir,
        r#"{"version":1,"credentials":{"https://gw.example":{"secret":"ldb_root"}}}"#,
    );
    assert!(
        lookup_entry(&path, "https://gw.example/team").is_none(),
        "a daemon at a path under the origin may be a different daemon"
    );
    assert!(
        lookup_secret(&path, "https://gw.example").as_deref() == Some("ldb_root"),
        "the exact base URL still finds its entry"
    );
}

#[test]
fn a_path_prefixed_daemon_finds_only_its_own_entry() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(
        &dir,
        concat!(
            r#"{"version":1,"credentials":{"#,
            r#""https://gw.example":{"secret":"ldb_root"},"#,
            r#""https://gw.example/team/":{"secret":"ldb_team"}"#,
            r#"}}"#
        ),
    );
    assert!(
        lookup_secret(&path, "https://gw.example/team").as_deref() == Some("ldb_team"),
        "a stored trailing slash is insignificant"
    );
    assert!(
        lookup_secret(&path, "https://gw.example/team/").as_deref() == Some("ldb_team"),
        "a trailing slash on the lookup is insignificant"
    );
    assert!(lookup_entry(&path, "https://gw.example/teamX").is_none());
}

#[test]
fn lookup_prefers_canonical_entry_when_both_spellings_stored() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(
        &dir,
        concat!(
            r#"{"version":1,"credentials":{"#,
            r#""https://example.com/team":{"secret":"ldb_canonical"},"#,
            r#""https://example.com/team/":{"secret":"ldb_slash"}"#,
            r#"}}"#
        ),
    );
    assert_eq!(
        lookup_secret(&path, "https://example.com/team").as_deref(),
        Some("ldb_canonical"),
        "when both spellings of a key are stored, the already-canonical entry wins deterministically"
    );
}

#[test]
fn write_entry_canonicalizes_a_pre_existing_legacy_trailing_slash_key() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(
        &dir,
        r#"{"version":1,"credentials":{"https://example.com/team/":{"secret":"ldb_team"}}}"#,
    );
    write_entry(
        &path,
        "https://other.example",
        CredentialEntry {
            secret: Some("ldb_other".to_string()),
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(
        lookup_secret(&path, "https://example.com/team").as_deref(),
        Some("ldb_team"),
        "an unrelated write canonicalizes every stored key, including one it didn't touch"
    );
}

#[tokio::test]
async fn locked_mutations_preserve_concurrent_origins_and_release_on_drop() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("credentials.json");
    let held = CredentialLock::acquire(&path).await.unwrap();
    let other_path = path.clone();
    let waiting = tokio::spawn(async move {
        let lock = CredentialLock::acquire(&other_path).await.unwrap();
        lock.write(
            "https://second.example",
            CredentialEntry {
                secret: Some("second".into()),
                ..Default::default()
            },
        )
        .unwrap();
    });
    held.write(
        "https://first.example",
        CredentialEntry {
            secret: Some("first".into()),
            ..Default::default()
        },
    )
    .unwrap();
    tokio::task::yield_now().await;
    assert!(!waiting.is_finished());
    drop(held);
    tokio::time::timeout(std::time::Duration::from_secs(2), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        lookup_secret(&path, "https://first.example").as_deref(),
        Some("first")
    );
    assert_eq!(
        lookup_secret(&path, "https://second.example").as_deref(),
        Some("second")
    );
}

#[test]
fn credential_entry_debug_redacts_every_secret() {
    let entry = CredentialEntry {
        secret: Some("ldb_SENTINEL-api-key".to_string()),
        access_token: Some("ldb_SENTINEL-access".to_string()),
        refresh_token: Some("ldb_SENTINEL-refresh".to_string()),
        access_expires_at: Some("2030-01-01T00:00:00Z".to_string()),
    };
    let debug = format!("{entry:?}");
    assert!(
        !debug.contains("SENTINEL"),
        "Debug output carried a cached credential"
    );
    assert!(debug.contains("2030-01-01T00:00:00Z"));
}

// -----------------------------------------------------------------
// Refusing files that are not private, or not a version this reads.
// -----------------------------------------------------------------

const ONE_ENTRY: &str =
    r#"{"version":1,"credentials":{"http://127.0.0.1:7700":{"secret":"ldb_cached"}}}"#;

#[cfg(unix)]
#[test]
fn a_group_or_world_readable_file_is_refused_with_the_chmod_fix() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(&dir, ONE_ENTRY);
    set_mode(&path, 0o644);

    let error = ensure_loadable_for_write(&path).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    let message = error.to_string();
    assert!(message.contains("chmod 600"), "{message}");
    assert!(message.contains(&path.display().to_string()), "{message}");
    assert!(
        lookup_entry(&path, "http://127.0.0.1:7700").is_none(),
        "a read must not use the secrets of an exposed file"
    );
    assert!(write_entry(&path, "https://other.example", CredentialEntry::default()).is_err());
    assert!(
        std::fs::read_to_string(&path).unwrap() == ONE_ENTRY,
        "a refused file is left untouched"
    );
}

#[test]
fn an_unsupported_version_is_refused_before_any_mutation() {
    let dir = TempDir::new().unwrap();
    let body = r#"{"version":2,"credentials":{"http://127.0.0.1:7700":{"secret":"ldb_cached"}}}"#;
    let path = write_credentials(&dir, body);

    let error = write_entry(&path, "https://other.example", CredentialEntry::default())
        .expect_err("a newer file must not be rewritten");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("version 2"), "{error}");
    assert!(remove_entry(&path, "http://127.0.0.1:7700").is_err());
    assert!(lookup_entry(&path, "http://127.0.0.1:7700").is_none());
    assert!(
        std::fs::read_to_string(&path).unwrap() == body,
        "a refused file is left untouched"
    );
}

#[test]
fn removing_an_absent_entry_leaves_the_file_untouched() {
    let dir = TempDir::new().unwrap();
    let path = write_credentials(&dir, ONE_ENTRY);

    assert!(!remove_entry(&path, "https://absent.example").unwrap());
    assert!(
        std::fs::read_to_string(&path).unwrap() == ONE_ENTRY,
        "a removal that changes nothing must not rewrite the file"
    );
}
