//! HTTP integration via `build_router`.

use std::sync::Arc;

use localdb_core::config::schema::RawConfig;

use crate::daemon::build_router;
use crate::job_queue::JobQueue;
use crate::scheduler::UrlRefreshScheduler;
use crate::state::AppState;

// --- HTTP integration via build_router ---

#[tokio::test]
async fn router_serves_status_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let yaml_config = RawConfig::default();
    let queue = JobQueue::new();
    let state = AppState::new(
        yaml_config,
        dir.path().to_path_buf(),
        dir.path().join("models"),
        queue.clone(),
        UrlRefreshScheduler::new(queue),
        crate::auth::AuthMode::Open,
    )
    .await
    .unwrap();
    // `vec![]` disables the Host check entirely (see `mcp_allowed_hosts`);
    // this test only drives `/v1/status` via `oneshot`, never `/mcp`.
    let app = build_router(
        state.clone(),
        std::sync::Arc::new(crate::mcp_bridge::AppStateStoreProvider::new(state)),
        Arc::new(localdb_core::FakeEmbedder::new(1)),
        vec![],
    );

    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    let resp = app
        .oneshot(
            Request::builder()
                .uri("/v1/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
}

/// An `/mcp` request through a Host-preserving reverse proxy carries the
/// `public_url` host; the Host check must let it through (the bare `GET`
/// then fails rmcp's later checks, but never with the Host check's 403),
/// while an unrelated host is still refused with that 403. Open mode, so no
/// bearer check answers first.
#[tokio::test]
async fn mcp_accepts_the_public_url_host() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let public_url = "https://localdb.example.com";
    let dir = tempfile::tempdir().unwrap();
    let mut yaml_config = RawConfig::default();
    yaml_config.server.public_url = Some(public_url.to_string());
    let queue = JobQueue::new();
    let state = AppState::new(
        yaml_config,
        dir.path().to_path_buf(),
        dir.path().join("models"),
        queue.clone(),
        UrlRefreshScheduler::new(queue),
        crate::auth::AuthMode::Open,
    )
    .await
    .unwrap();
    let app = build_router(
        state.clone(),
        std::sync::Arc::new(crate::mcp_bridge::AppStateStoreProvider::new(state)),
        Arc::new(localdb_core::FakeEmbedder::new(1)),
        crate::daemon::mcp_allowed_hosts("127.0.0.1:7700".parse().unwrap(), Some(public_url)),
    );
    let mcp_get = |host: &str| {
        Request::builder()
            .method("GET")
            .uri("/mcp")
            .header("host", host)
            .header("MCP-Protocol-Version", "not-a-real-version")
            .body(Body::empty())
            .unwrap()
    };

    let allowed = app
        .clone()
        .oneshot(mcp_get("localdb.example.com"))
        .await
        .unwrap();
    assert_ne!(
        allowed.status(),
        StatusCode::FORBIDDEN,
        "the public_url host must pass the /mcp Host check"
    );

    let refused = app.oneshot(mcp_get("evil.example")).await.unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
}
