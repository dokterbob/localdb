//! What a `401` tells the user depends on the credential the request
//! carried: none at all, a cached login, or `LOCALDB_API_KEY`.

use super::super::*;

use tempfile::TempDir;

/// [`rejected_request_with_body`] for the body the daemon itself sends.
async fn rejected_request(
    cached: Option<crate::credentials::CredentialEntry>,
    api_key: Option<&str>,
) -> Error {
    let body = r#"{"code":"unauthorized","message":"the daemon's own wording"}"#;
    rejected_request_with_body(cached, api_key, body).await
}

/// Issue a request to a daemon that answers every one with a `401` and
/// `body`, with `cached` stored as the daemon's credential and `api_key` as
/// `LOCALDB_API_KEY`. `/token` hands out a fresh access token, so a cached
/// refresh token leads to a retry that is rejected as well.
async fn rejected_request_with_body(
    cached: Option<crate::credentials::CredentialEntry>,
    api_key: Option<&str>,
    body: &'static str,
) -> Error {
    let app = axum::Router::new()
        .route(
            "/v1/status",
            axum::routing::get(move || async move { (axum::http::StatusCode::UNAUTHORIZED, body) }),
        )
        .route(
            "/token",
            axum::routing::post(|| async {
                axum::Json(serde_json::json!({"access_token": "ldb_new", "expires_in": 3600}))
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
    if let Some(entry) = cached {
        let credentials_file = crate::credentials::credentials_path(&config_file);
        crate::credentials::write_entry(&credentials_file, &base_url, entry).unwrap();
    }
    let ctx = CliContext {
        config: Some(config_file),
        json: false,
        stores: vec![],
        yes: false,
        daemon_url: None,
        config_env: None,
        api_key: api_key.map(str::to_string),
    };

    let error = daemon_request_async(
        &ctx,
        &base_url,
        reqwest::Method::GET,
        &format!("{base_url}/v1/status"),
        None,
    )
    .await
    .expect_err("the daemon rejects every request");
    server.abort();
    assert_eq!(error.exit_code(), 6, "{error}");
    error
}

fn cached_login(refresh_token: Option<&str>) -> crate::credentials::CredentialEntry {
    crate::credentials::CredentialEntry {
        access_token: Some("ldb_old".to_string()),
        refresh_token: refresh_token.map(str::to_string),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_401_without_any_credential_says_not_authenticated() {
    // An empty LOCALDB_API_KEY counts as unset: no bearer is sent for it.
    for api_key in [None, Some("")] {
        let message = rejected_request(None, api_key).await.to_string();
        assert!(
            message.contains("not authenticated; run `localdb login` or set LOCALDB_API_KEY"),
            "{message}"
        );
    }
}

#[tokio::test]
async fn a_401_for_a_cached_login_says_credentials_rejected() {
    // With a refresh token, the refreshed bearer is rejected in turn.
    for refresh_token in [None, Some("ldb_refresh")] {
        let message = rejected_request(Some(cached_login(refresh_token)), None)
            .await
            .to_string();
        assert!(
            message.contains(
                "credentials rejected or expired; run `localdb login` to re-authenticate"
            ),
            "{message}"
        );
    }
}

/// The status alone makes a `401` unauthorized: a body that is not the
/// daemon's error JSON (a gateway's page, an unknown code) does not turn it
/// into an internal error, whether or not a refreshed token was tried.
#[tokio::test]
async fn a_401_with_an_unexpected_body_is_still_unauthorized() {
    for body in ["", "<html>denied</html>", r#"{"code":"brand_new"}"#] {
        for refresh_token in [None, Some("ldb_refresh")] {
            let error =
                rejected_request_with_body(Some(cached_login(refresh_token)), None, body).await;
            assert!(
                matches!(&error, Error::Unauthorized { message }
                    if message.contains("credentials rejected or expired")),
                "{body:?}: {error}"
            );
        }
    }
}

/// `localdb login` alone cannot fix a rejected `LOCALDB_API_KEY`: the
/// variable keeps overriding whatever login caches.
#[tokio::test]
async fn a_401_for_an_api_key_names_the_variable() {
    let message = rejected_request(Some(cached_login(Some("ldb_refresh"))), Some("ldb_wrong"))
        .await
        .to_string();
    assert!(
        message.contains(
            "LOCALDB_API_KEY rejected or expired; set a valid key, or unset it and run \
             `localdb login`"
        ),
        "{message}"
    );
}
