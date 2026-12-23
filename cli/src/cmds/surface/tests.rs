use super::*;

use mcp::proxy::BearerSource as _;
use tempfile::TempDir;

fn ctx_with_config(config_file: &std::path::Path) -> CliContext {
    CliContext {
        config: Some(config_file.to_path_buf()),
        json: false,
        stores: vec![],
        yes: false,
        daemon_url: None,
        config_env: None,
        api_key: None,
    }
}

/// A mock `/token` endpoint answering every `grant_type=refresh_token` POST
/// that names the `localdb-cli` client with a fixed rotated pair,
/// regardless of which refresh token was sent — enough to exercise
/// `CliBearerSource` without reproducing `daemon_client`'s own
/// refresh-grant mock. A POST without that `client_id` gets
/// `invalid_grant`, as the daemon answers it.
async fn start_mock_token_endpoint() -> (u16, tokio::task::JoinHandle<()>) {
    let app = axum::Router::new().route(
        "/token",
        axum::routing::post(|body: String| async move {
            if body.contains("grant_type=refresh_token") && body.contains("client_id=localdb-cli") {
                (
                    axum::http::StatusCode::OK,
                    axum::Json(serde_json::json!({
                        "access_token": "new_access",
                        "refresh_token": "new_refresh",
                        "expires_in": 3600
                    })),
                )
            } else {
                (
                    axum::http::StatusCode::BAD_REQUEST,
                    axum::Json(serde_json::json!({"error": "invalid_grant"})),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (port, server)
}

#[tokio::test]
async fn current_refreshes_an_expired_cached_access_token() {
    let (port, server) = start_mock_token_endpoint().await;
    let base_url = format!("http://127.0.0.1:{port}");

    let dir = TempDir::new().unwrap();
    let config_file = dir.path().join("config.yaml");
    std::fs::write(&config_file, "version: 1\n").unwrap();
    let credentials_file = crate::credentials::credentials_path(&config_file);
    crate::credentials::write_entry(
        &credentials_file,
        &base_url,
        crate::credentials::CredentialEntry {
            secret: None,
            access_token: Some("old_access".to_string()),
            refresh_token: Some("old_refresh".to_string()),
            access_expires_at: Some(localdb_core::auth::rfc3339_from_now(-10)),
        },
    )
    .unwrap();

    let source = CliBearerSource {
        ctx: ctx_with_config(&config_file),
        base_url: base_url.clone(),
    };

    assert!(
        source.current().await.as_deref() == Some("new_access"),
        "an expired cached token must be replaced by the refreshed one"
    );
    let entry = crate::credentials::lookup_entry(&credentials_file, &base_url)
        .expect("the credential entry is still stored");
    assert!(
        entry.access_token.as_deref() == Some("new_access"),
        "the rotated pair must be persisted back to credentials.json"
    );

    server.abort();
}

#[tokio::test]
async fn refresh_forces_a_new_token_even_when_the_cached_one_has_not_expired() {
    let (port, server) = start_mock_token_endpoint().await;
    let base_url = format!("http://127.0.0.1:{port}");

    let dir = TempDir::new().unwrap();
    let config_file = dir.path().join("config.yaml");
    std::fs::write(&config_file, "version: 1\n").unwrap();
    let credentials_file = crate::credentials::credentials_path(&config_file);
    crate::credentials::write_entry(
        &credentials_file,
        &base_url,
        crate::credentials::CredentialEntry {
            secret: None,
            access_token: Some("rejected_access".to_string()),
            refresh_token: Some("old_refresh".to_string()),
            // Unexpired: only `refresh`'s explicit `rejected` match should
            // trigger a refresh here, not the proactive expiry check.
            access_expires_at: Some(localdb_core::auth::rfc3339_from_now(3600)),
        },
    )
    .unwrap();

    let source = CliBearerSource {
        ctx: ctx_with_config(&config_file),
        base_url,
    };

    assert!(
        source.refresh("rejected_access").await == Ok(Some("new_access".to_string())),
        "the refresh must hand back the rotated access token"
    );

    server.abort();
}

/// Drive `CliBearerSource::refresh` against a stand-in `/token` answering
/// every request with `status` and, when given, `Retry-After: retry_after`.
async fn refresh_against_token_answering(
    status: axum::http::StatusCode,
    retry_after: Option<&'static str>,
) -> Result<Option<String>, mcp::proxy::RefreshRateLimited> {
    let app = axum::Router::new().route(
        "/token",
        axum::routing::post(move || async move {
            let mut headers = axum::http::HeaderMap::new();
            if let Some(value) = retry_after {
                headers.insert(
                    axum::http::header::RETRY_AFTER,
                    axum::http::HeaderValue::from_static(value),
                );
            }
            (status, headers)
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = TempDir::new().unwrap();
    let config_file = dir.path().join("config.yaml");
    std::fs::write(&config_file, "version: 1\n").unwrap();
    crate::credentials::write_entry(
        &crate::credentials::credentials_path(&config_file),
        &base_url,
        crate::credentials::CredentialEntry {
            secret: None,
            access_token: Some("rejected_access".to_string()),
            refresh_token: Some("old_refresh".to_string()),
            access_expires_at: Some(localdb_core::auth::rfc3339_from_now(3600)),
        },
    )
    .unwrap();

    let source = CliBearerSource {
        ctx: ctx_with_config(&config_file),
        base_url,
    };
    let outcome = source.refresh("rejected_access").await;
    server.abort();
    outcome
}

/// A `/token` that rate-limits the refresh is reported as such, not as "no
/// replacement": the proxy must not tell the user to log in again.
#[tokio::test]
async fn refresh_reports_a_rate_limited_token_endpoint() {
    let outcome =
        refresh_against_token_answering(axum::http::StatusCode::TOO_MANY_REQUESTS, Some("1")).await;
    assert!(
        outcome == Err(mcp::proxy::RefreshRateLimited),
        "a rate-limited refresh must surface as RefreshRateLimited"
    );
}

/// The daemon's in-flight cap answers `503` with `Retry-After`: the refresh
/// token was never looked at, exactly as for a `429`.
#[tokio::test]
async fn refresh_reports_an_overloaded_token_endpoint_as_rate_limited() {
    let outcome =
        refresh_against_token_answering(axum::http::StatusCode::SERVICE_UNAVAILABLE, Some("1"))
            .await;
    assert!(
        outcome == Err(mcp::proxy::RefreshRateLimited),
        "a 503 with Retry-After must surface as RefreshRateLimited"
    );
}

/// A `503` without `Retry-After` is an ordinary failure: no replacement.
#[tokio::test]
async fn refresh_treats_a_bare_503_as_an_ordinary_failure() {
    let outcome =
        refresh_against_token_answering(axum::http::StatusCode::SERVICE_UNAVAILABLE, None).await;
    assert!(
        outcome == Ok(None),
        "a 503 without Retry-After must read as no replacement"
    );
}

#[tokio::test]
async fn current_does_not_use_an_origin_credential_for_a_daemon_under_a_path() {
    // A credential belongs to the exact daemon base URL it was stored
    // under: an entry for the bare origin must not be sent to a daemon
    // served under a path of it, which may be a different daemon.
    let dir = TempDir::new().unwrap();
    let config_file = dir.path().join("config.yaml");
    std::fs::write(&config_file, "version: 1\n").unwrap();
    let credentials_file = crate::credentials::credentials_path(&config_file);
    crate::credentials::write_entry(
        &credentials_file,
        "https://example.com",
        crate::credentials::CredentialEntry {
            secret: Some("ldb_root".to_string()),
            ..Default::default()
        },
    )
    .unwrap();

    let team = CliBearerSource {
        ctx: ctx_with_config(&config_file),
        base_url: "https://example.com/team".to_string(),
    };
    assert!(
        team.current().await.is_none(),
        "a daemon under a path must not get the origin's credential"
    );

    let root = CliBearerSource {
        ctx: ctx_with_config(&config_file),
        base_url: "https://example.com/".to_string(),
    };
    assert!(
        root.current().await.as_deref() == Some("ldb_root"),
        "the origin's own daemon still gets the origin's credential"
    );
}

/// The daemon side of a `logout` that lands while a scoped connect's
/// `list_stores` is in flight.
#[derive(Clone)]
struct LogoutMidRequest {
    credentials_file: std::path::PathBuf,
    base_url: String,
    /// Signalled when an event-stream GET arrives without a bearer.
    anonymous_get: std::sync::Arc<tokio::sync::Notify>,
    /// Whether `list_stores` carried a bearer and was answered only after
    /// such a GET.
    interleaved: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Rejects `list_stores` with a `401`, but first removes the credential it
/// carried and waits (at most 10s) for the background event stream to ask
/// again without one. Every authenticated GET gets a stream that ends at
/// once, so the client keeps re-requesting it and each request looks the
/// credential up afresh.
async fn logout_during_list_stores(
    axum::extract::State(daemon): axum::extract::State<LogoutMidRequest>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::{
        http::{header, Method, StatusCode},
        response::IntoResponse as _,
    };

    let unauthorized = || {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response()
    };
    let authenticated = request.headers().contains_key(header::AUTHORIZATION);
    if request.method() == Method::GET {
        if authenticated {
            return (
                [(header::CONTENT_TYPE, "text/event-stream")],
                "retry: 10\n\n",
            )
                .into_response();
        }
        daemon.anonymous_get.notify_one();
        return unauthorized();
    }
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    if String::from_utf8_lossy(&bytes).contains("tools/call") {
        crate::credentials::remove_entry(&daemon.credentials_file, &daemon.base_url).unwrap();
        let signalled = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            daemon.anonymous_get.notified(),
        )
        .await
        .is_ok();
        daemon.interleaved.store(
            authenticated && signalled,
            std::sync::atomic::Ordering::SeqCst,
        );
        return unauthorized();
    }
    next.run(axum::extract::Request::from_parts(parts, bytes.into()))
        .await
}

/// `localdb -s notes mcp` whose `list_stores` is rejected reports on the
/// credential that request carried, even when the background event stream
/// has since been requested without one.
#[tokio::test]
async fn a_rejected_scoped_connect_reports_the_credential_its_own_request_sent() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let dir = TempDir::new().unwrap();
    let config_file = dir.path().join("config.yaml");
    std::fs::write(&config_file, "version: 1\n").unwrap();
    let credentials_file = crate::credentials::credentials_path(&config_file);
    crate::credentials::write_entry(
        &credentials_file,
        &base_url,
        crate::credentials::CredentialEntry {
            access_token: Some("ldb_cached".to_string()),
            ..Default::default()
        },
    )
    .unwrap();

    let daemon = LogoutMidRequest {
        credentials_file,
        base_url: base_url.clone(),
        anonymous_get: Default::default(),
        interleaved: Default::default(),
    };
    let service = mcp::build_streamable_http_service(
        std::sync::Arc::new(mcp::StaticStoreProvider::new(vec![])),
        std::sync::Arc::new(mcp::tools::StoresBackend::new(&[])),
        std::sync::Arc::new(localdb_core::FakeEmbedder::new(1)),
        vec![],
        Some(localdb_core::auth::Principal::local_trust()),
    );
    let app = axum::Router::new().nest_service("/mcp", service).layer(
        axum::middleware::from_fn_with_state(daemon.clone(), logout_during_list_stores),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ctx = CliContext {
        stores: vec!["notes".to_string()],
        ..ctx_with_config(&config_file)
    };
    let error = connect_proxy(&ctx, &base_url)
        .await
        .err()
        .expect("the daemon rejects list_stores");
    server.abort();

    assert!(
        daemon.interleaved.load(std::sync::atomic::Ordering::SeqCst),
        "test setup: an anonymous GET must land while an authenticated list_stores is in flight"
    );
    assert_eq!(error.exit_code(), 6, "{error}");
    assert!(
        error
            .to_string()
            .contains("credentials rejected or expired"),
        "list_stores carried a credential, got: {error}"
    );
}
