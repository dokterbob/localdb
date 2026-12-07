// This module is compiled once per integration-test binary, and no binary
// uses every helper — silence per-binary dead-code noise wholesale.
#![allow(dead_code)]

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use localdb_core::config::schema::{
    DefaultsConfig, EmbeddingPolicy, IndexingPolicyConfig, RawConfig,
};
use serde_json::{json, Value};
use server::{build_router, AppState, AuthMode, JobQueue, UrlRefreshScheduler};
use tempfile::TempDir;
use tower::ServiceExt;

pub(crate) mod invites;

pub(crate) async fn make_app() -> (TempDir, Router) {
    let (dir, _state, router) = make_app_with_mode(AuthMode::Open).await;
    (dir, router)
}

/// Like `make_app`, but with an explicit auth mode, also returning the
/// `AppState` so tests can seed users/keys through `state.auth()` against
/// the same database the router serves.
pub(crate) async fn make_enforced_app() -> (TempDir, AppState, Router) {
    make_app_with_mode(AuthMode::Enforced).await
}

pub(crate) async fn make_app_with_mode(mode: AuthMode) -> (TempDir, AppState, Router) {
    make_app_with_mode_and_public_url(mode, None).await
}

/// Like `make_app_with_mode`, but with an explicit `server.public_url`
/// (discovery base-URL resolution — `server::auth::base_url`).
pub(crate) async fn make_app_with_mode_and_public_url(
    mode: AuthMode,
    public_url: Option<&str>,
) -> (TempDir, AppState, Router) {
    let dir = tempfile::tempdir().expect("tempdir is created for isolated server API test");
    let queue = JobQueue::new();
    let mut yaml_config = fake_yaml_config();
    yaml_config.server.public_url = public_url.map(|s| s.to_string());
    let state = AppState::new(
        yaml_config,
        dir.path().to_path_buf(),
        dir.path().join("models"),
        queue.clone(),
        UrlRefreshScheduler::new(queue),
        mode,
    )
    .await
    .expect("fake daemon state should open a temp libsql database");

    let router = build_router(
        state.clone(),
        std::sync::Arc::new(server::mcp_bridge::AppStateStoreProvider::new(
            state.clone(),
        )),
        // Dimension must match `fake_yaml_config`'s embedding policy
        // (provider "fake", model "default" -> 128-dim, see
        // `embed::infer_dim_encoding`/`SHAPES`) — this is the dimension the
        // libsql backend's vector index was actually created with, so an
        // MCP `search` tool call against a real store needs its query
        // embedder to agree, or every call fails with a vector-dimension
        // mismatch regardless of authorization outcome.
        std::sync::Arc::new(localdb_core::FakeEmbedder::new(128)),
        vec![],
    );
    (dir, state, router)
}

/// Like `make_app_with_mode`, but with an explicit `server.abuse_limits` —
/// the registration-cap/TTL and rate-limit tests
/// (`server/tests/abuse_limits.rs`) need a tiny burst/cap to assert
/// deterministically, rather than every other call site's generous
/// defaults.
pub(crate) async fn make_app_with_abuse_limits(
    abuse_limits: localdb_core::config::schema::AbuseLimitsConfig,
) -> (TempDir, AppState, Router) {
    make_app_with_mode_and_abuse_limits(AuthMode::Open, abuse_limits).await
}

/// Like `make_app_with_abuse_limits`, with an explicit auth mode.
pub(crate) async fn make_app_with_mode_and_abuse_limits(
    mode: AuthMode,
    abuse_limits: localdb_core::config::schema::AbuseLimitsConfig,
) -> (TempDir, AppState, Router) {
    let dir = tempfile::tempdir().expect("tempdir is created for isolated server API test");
    let queue = JobQueue::new();
    let mut yaml_config = fake_yaml_config();
    yaml_config.server.abuse_limits = abuse_limits;
    let state = AppState::new(
        yaml_config,
        dir.path().to_path_buf(),
        dir.path().join("models"),
        queue.clone(),
        UrlRefreshScheduler::new(queue),
        mode,
    )
    .await
    .expect("fake daemon state should open a temp libsql database");

    let router = build_router(
        state.clone(),
        std::sync::Arc::new(server::mcp_bridge::AppStateStoreProvider::new(
            state.clone(),
        )),
        std::sync::Arc::new(localdb_core::FakeEmbedder::new(128)),
        vec![],
    );
    (dir, state, router)
}

/// A request with an explicit `ConnectInfo<SocketAddr>` extension, standing
/// in for what `into_make_service_with_connect_info` would set from a real
/// TCP accept — `oneshot()`-driven tests never go through that, so the
/// rate-limit middleware (`server::auth::rate_limit::limit_abuse`) sees no
/// peer address at all unless a test sets one explicitly.
pub(crate) async fn request_from(
    app: Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    peer: std::net::SocketAddr,
) -> axum::response::Response {
    request_from_with_headers(app, method, uri, body, peer, &[]).await
}

/// Like `request_from`, additionally attaching each `(name, value)` header
/// — used to send `X-Forwarded-For` for the trusted-proxy tests
/// (`server/tests/abuse_limits.rs`). A header may be given more than once
/// (repeated `X-Forwarded-For` lines are concatenated by
/// `server::auth::rate_limit::forwarded_for_header_values`).
pub(crate) async fn request_from_with_headers(
    app: Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    peer: std::net::SocketAddr,
    headers: &[(&str, &str)],
) -> axum::response::Response {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request_body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let mut req = builder
        .body(request_body)
        .expect("test request should be constructible");
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(peer));
    app.oneshot(req)
        .await
        .expect("router should answer test request")
}

fn fake_yaml_config() -> RawConfig {
    RawConfig {
        defaults: DefaultsConfig {
            indexing: IndexingPolicyConfig {
                chunking: Default::default(),
                embedding: EmbeddingPolicy {
                    provider: "fake".to_string(),
                    model: "default".to_string(),
                },
                ..Default::default()
            },
        },
        ..Default::default()
    }
}

pub(crate) async fn json_body(body: Body) -> Value {
    let bytes = axum::body::to_bytes(body, usize::MAX)
        .await
        .expect("response body should be readable");
    serde_json::from_slice(&bytes).expect("response body should be valid JSON")
}

pub(crate) async fn request(
    app: Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> axum::response::Response {
    request_with_bearer(app, method, uri, body, None).await
}

/// Like `request`, optionally attaching `Authorization: Bearer <secret>`.
pub(crate) async fn request_with_bearer(
    app: Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    bearer: Option<&str>,
) -> axum::response::Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(secret) = bearer {
        builder = builder.header("authorization", format!("Bearer {secret}"));
    }
    let request_body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };

    app.oneshot(
        builder
            .body(request_body)
            .expect("test request should be constructible"),
    )
    .await
    .expect("router should answer test request")
}

/// Seed a user and mint an API key through the state's own `AuthService` —
/// the same persistent database the router serves. Shared by
/// `auth_middleware.rs`, `admin_management.rs`, and `mcp_route.rs`.
pub(crate) async fn seed_user_with_key(
    state: &AppState,
    name: &str,
    role: localdb_core::auth::Role,
) -> String {
    let user = state
        .auth()
        .create_user(name, role)
        .await
        .expect("seeding a user must succeed");
    state
        .auth()
        .issue_api_key(&user.id)
        .await
        .expect("minting an api key must succeed")
        .secret
}

pub(crate) async fn create_store(app: Router, name: &str) -> Value {
    let resp = request(
        app,
        Method::POST,
        "/v1/stores",
        Some(json!({ "name": name })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    json_body(resp.into_body()).await
}

/// Like `create_store`, but with an explicit `visibility` and an optional
/// bearer — needed against an enforced-mode app, where `POST /v1/stores` is
/// admin-only (D7 write routes).
pub(crate) async fn create_store_as(
    app: Router,
    name: &str,
    visibility: &str,
    bearer: Option<&str>,
) -> Value {
    let resp = request_with_bearer(
        app,
        Method::POST,
        "/v1/stores",
        Some(json!({ "name": name, "visibility": visibility })),
        bearer,
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::CREATED,
        "store creation should succeed"
    );
    json_body(resp.into_body()).await
}
