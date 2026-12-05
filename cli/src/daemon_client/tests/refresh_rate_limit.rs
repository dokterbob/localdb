//! A reactive refresh that `/token` rate-limits is "retry later" (exit 5),
//! not "log in again": the refresh token was never looked at.

use super::super::*;

use tempfile::TempDir;

#[tokio::test]
async fn a_rate_limited_refresh_after_a_401_is_rate_limited_not_unauthorized() {
    let app = axum::Router::new()
        .route(
            "/v1/status",
            axum::routing::get(|| async { axum::http::StatusCode::UNAUTHORIZED }),
        )
        .route(
            "/token",
            axum::routing::post(|| async {
                (
                    axum::http::StatusCode::TOO_MANY_REQUESTS,
                    [("retry-after", "30")],
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = TempDir::new().unwrap();
    let config_file = dir.path().join("config.yaml");
    std::fs::write(&config_file, "version: 1\n").unwrap();
    let credentials_file = crate::credentials::credentials_path(&config_file);
    let entry = crate::credentials::CredentialEntry {
        access_token: Some("ldb_rejected-access".to_string()),
        refresh_token: Some("ldb_unspent-refresh".to_string()),
        ..Default::default()
    };
    crate::credentials::write_entry(&credentials_file, &base_url, entry.clone()).unwrap();
    let ctx = CliContext {
        config: Some(config_file),
        json: false,
        stores: vec![],
        yes: false,
        daemon_url: None,
        config_env: None,
        api_key: None,
    };

    let error = daemon_request_async(
        &ctx,
        &base_url,
        reqwest::Method::GET,
        &format!("{base_url}/v1/status"),
        None,
    )
    .await
    .expect_err("the request was rejected and its refresh rate-limited");

    assert!(matches!(error, Error::RateLimited { .. }), "{error}");
    assert_eq!(error.exit_code(), 5);
    assert!(
        crate::credentials::lookup_entry(&credentials_file, &base_url) == Some(entry),
        "the unspent session stays cached for the retry"
    );
}
