//! A `3xx` from `/token` or `/revoke` is a failure, never followed: it comes
//! from something in front of the daemon (an SSO gateway, say), and a
//! followed `302` to a `200` sign-in page would otherwise read as success.

use super::*;

/// A stand-in gateway: `/token` and `/revoke` redirect to `/signin`, which
/// answers `200` to any method. Returns its base URL and how many requests
/// reached `/signin`.
async fn redirecting_gateway() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    let followed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = followed.clone();
    let signin = move || {
        let counter = counter.clone();
        async move {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            (axum::http::StatusCode::OK, "sign in")
        }
    };
    let app = axum::Router::new()
        .route(
            "/token",
            axum::routing::post(|| async { axum::response::Redirect::temporary("/signin") }),
        )
        .route(
            "/revoke",
            axum::routing::post(|| async { axum::response::Redirect::to("/signin") }),
        )
        .route("/signin", axum::routing::any(signin));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (base_url, followed)
}

#[tokio::test]
async fn a_redirected_revocation_fails_the_logout_and_keeps_the_cache() {
    let (base_url, followed) = redirecting_gateway().await;
    let dir = TempDir::new().unwrap();
    let path = crate::credentials::credentials_path(&dir.path().join("config.yaml"));
    crate::credentials::write_entry(
        &path,
        &base_url,
        CredentialEntry {
            refresh_token: Some("ldb_redirect-refresh".to_string()),
            ..Default::default()
        },
    )
    .unwrap();

    let result = revoke_and_remove(&path, &base_url).await;

    assert!(
        matches!(&result, Err(Error::Internal { correlation_id, .. }) if correlation_id == "logout_revoke"),
        "a redirected /revoke must fail the logout with the cache retained"
    );
    assert!(crate::credentials::lookup_entry(&path, &base_url).is_some());
    assert_eq!(followed.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_redirected_token_exchange_fails_without_following() {
    let (base_url, followed) = redirecting_gateway().await;

    let result = flow::exchange_code_for_tokens(
        &base_url,
        "code",
        "http://127.0.0.1:1/callback",
        "verifier",
        tokio::time::Instant::now() + std::time::Duration::from_secs(10),
    )
    .await;

    assert!(
        matches!(result, Err(flow::ExchangeError::Failed(_))),
        "a redirected /token must end the exchange"
    );
    assert_eq!(followed.load(std::sync::atomic::Ordering::SeqCst), 0);
}
