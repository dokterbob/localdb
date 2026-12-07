use super::*;
use axum::response::IntoResponse;
use localdb_core::auth::{AccessRequestState, AuthStore as _, Role};
use localdb_core::config::schema::{
    DefaultsConfig, EmbeddingPolicy, IndexingPolicyConfig, RawConfig,
};
use server::{AppState, AuthMode, JobQueue, UrlRefreshScheduler};
use std::sync::Arc;
use tempfile::TempDir;

/// Build a real, in-process enforced daemon router on an ephemeral TCP
/// port, returning its base URL and `AppState` (so tests can seed
/// users/setup codes through the same live database the router serves).
pub(super) async fn spawn_test_daemon() -> (TempDir, AppState, String) {
    let dir = TempDir::new().unwrap();
    let mut yaml_config = RawConfig {
        version: 1,
        server: Default::default(),
        paths: Default::default(),
        defaults: DefaultsConfig {
            indexing: IndexingPolicyConfig {
                embedding: EmbeddingPolicy {
                    provider: "fake".to_string(),
                    model: "default".to_string(),
                },
                ..Default::default()
            },
        },
        providers: vec![],
        ..Default::default()
    };
    yaml_config.version = 1;
    let queue = JobQueue::new();
    let state = AppState::new(
        yaml_config,
        dir.path().to_path_buf(),
        dir.path().to_path_buf().join("models"),
        queue.clone(),
        UrlRefreshScheduler::new(queue),
        AuthMode::Enforced,
    )
    .await
    .unwrap();

    let router = server::build_router(
        state.clone(),
        std::sync::Arc::new(server::mcp_bridge::AppStateStoreProvider::new(
            state.clone(),
        )),
        Arc::new(localdb_core::FakeEmbedder::new(1)),
        vec![],
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    // Give the server a moment to start accepting connections.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    (dir, state, base_url)
}

pub(super) fn ctx_for(dir: &TempDir) -> CliContext {
    CliContext {
        config: Some(dir.path().join("config.yaml")),
        json: false,
        stores: vec![],
        yes: false,
        daemon_url: None,
        config_env: None,
        api_key: None,
    }
}

/// A fake "browser": parses the query params off the authorize URL,
/// submits the consent form with `credential` over a real HTTP POST.
/// Because `reqwest` follows redirects by default, the daemon's 303
/// response lands on our own ephemeral loopback listener exactly as a
/// real browser's navigation would — no mocking of the OAuth flow
/// itself, just of the "open a browser window" step.
pub(super) fn fake_browser_opener(credential: String) -> impl Fn(&str) -> bool + Send + 'static {
    move |authorize_url: &str| {
        let authorize_url = authorize_url.to_string();
        let credential = credential.clone();
        tokio::spawn(async move {
            let parsed = reqwest::Url::parse(&authorize_url).unwrap();
            let mut pairs: Vec<(String, String)> = parsed.query_pairs().into_owned().collect();
            pairs.push(("credential".to_string(), credential));
            let client = reqwest::Client::new();
            let base = format!(
                "{}://{}",
                parsed.scheme(),
                parsed
                    .host_str()
                    .map(|h| format!("{h}:{}", parsed.port().unwrap_or(80)))
                    .unwrap()
            );
            let _ = client
                .post(format!("{base}/authorize"))
                .form(&pairs)
                .send()
                .await;
        });
        true
    }
}

#[tokio::test]
async fn perform_login_happy_path_persists_credentials() {
    let (dir, state, base_url) = spawn_test_daemon().await;
    let user = state
        .auth()
        .create_user("alice", Role::Admin)
        .await
        .unwrap();
    let api_key = state.auth().issue_api_key(&user.id).await.unwrap().secret;
    let ctx = ctx_for(&dir);

    let opener = fake_browser_opener(api_key);
    let result = perform_login(
        &ctx,
        &base_url,
        false,
        opener,
        None,
        std::time::Duration::from_secs(10),
    )
    .await;
    assert!(result.is_ok(), "login should succeed: {:?}", result.err());

    let credentials_file = crate::credentials::credentials_path(&dir.path().join("config.yaml"));
    let entry = crate::credentials::lookup_entry(&credentials_file, &base_url)
        .expect("credentials.json must have an entry for the daemon's base URL");
    assert!(entry.access_token.unwrap().starts_with("ldb_"));
    assert!(entry.refresh_token.unwrap().starts_with("ldb_"));
    assert!(entry.access_expires_at.is_some());
}

#[tokio::test]
async fn perform_login_wrong_credential_fails() {
    let (dir, _state, base_url) = spawn_test_daemon().await;
    let ctx = ctx_for(&dir);

    let opener = fake_browser_opener("ldb_not-a-real-key".to_string());
    let result = perform_login(
        &ctx,
        &base_url,
        false,
        opener,
        None,
        std::time::Duration::from_millis(500),
    )
    .await;
    assert!(result.is_err(), "login with a bogus credential must fail");
}

#[tokio::test]
async fn logout_clears_cached_entry_and_revokes() {
    let (dir, state, base_url) = spawn_test_daemon().await;
    let user = state.auth().create_user("bob", Role::Admin).await.unwrap();
    let api_key = state.auth().issue_api_key(&user.id).await.unwrap().secret;
    let ctx = ctx_for(&dir);

    let opener = fake_browser_opener(api_key);
    // 45s, not the 10s the sibling happy-path test uses: this is a
    // liveness budget, not an assertion. The spawn-daemon + browser-login
    // round trip measures ~8s idle but ~15s on a loaded machine, so a 10s
    // budget turns CPU contention into a spurious "timed out waiting for
    // the browser to complete login" failure. Nothing here asserts on
    // elapsed time; raising the ceiling only stops the test giving up early.
    perform_login(
        &ctx,
        &base_url,
        false,
        opener,
        None,
        std::time::Duration::from_secs(45),
    )
    .await
    .unwrap();

    let credentials_file = crate::credentials::credentials_path(&dir.path().join("config.yaml"));
    assert!(crate::credentials::lookup_entry(&credentials_file, &base_url).is_some());

    run_logout_async(&ctx, Some(&base_url)).await;

    assert!(
        crate::credentials::lookup_entry(&credentials_file, &base_url).is_none(),
        "logout must clear the cached entry"
    );
}

#[tokio::test]
async fn failed_logout_keeps_cache_for_retry() {
    let dir = TempDir::new().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app =
        axum::Router::new().fallback(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR });
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let path = dir.path().join("credentials.json");
    write_credential(
        &path,
        &base,
        CredentialEntry {
            secret: Some("key".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(revoke_and_remove(&path, &base).await.is_err());
    assert_eq!(
        crate::credentials::lookup_secret(&path, &base).as_deref(),
        Some("key")
    );
    server.abort();
    assert!(revoke_and_remove(&path, &base).await.is_err());
    assert!(crate::credentials::lookup_entry(&path, &base).is_some());
}

mod identity;
mod input;
mod invite;
mod paste;
mod preflight;
mod redirect;
