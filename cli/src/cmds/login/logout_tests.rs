//! `revoke_and_remove` against a stand-in `/revoke` on a loopback socket,
//! on a live clock: a rate-limited revocation is resent after its
//! `Retry-After`, within [`LOGOUT_REVOKE_DEADLINE`], and one still
//! rate-limited at the deadline is `RateLimited`; any other failure ends
//! the logout at once with the cache retained.

use super::*;
use axum::response::IntoResponse;
use std::sync::{Arc, Mutex};

const ACCESS: &str = "ldb_logout-test-access";
const REFRESH: &str = "ldb_logout-test-refresh";

/// What the stand-in `/revoke` answers for the `n`th request (1-based).
type Script = fn(usize) -> axum::response::Response;

/// A stand-in daemon whose `/revoke` answers per `script`. Returns its base
/// URL and the `token` of every request, in order.
async fn revoke_endpoint(script: Script) -> (String, Arc<Mutex<Vec<String>>>) {
    let tokens = Arc::new(Mutex::new(Vec::new()));
    let recorded = tokens.clone();
    let app = axum::Router::new().route(
        "/revoke",
        axum::routing::post(
            move |axum::Form(form): axum::Form<std::collections::HashMap<String, String>>| {
                let recorded = recorded.clone();
                async move {
                    let n = {
                        let mut tokens = recorded.lock().unwrap();
                        tokens.push(form.get("token").cloned().unwrap_or_default());
                        tokens.len()
                    };
                    script(n)
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (base_url, tokens)
}

fn rate_limited(retry_after: &'static str) -> axum::response::Response {
    (
        axum::http::StatusCode::TOO_MANY_REQUESTS,
        [("retry-after", retry_after)],
    )
        .into_response()
}

/// A credentials file holding an OAuth session (access + refresh token) for
/// `base_url`.
fn cached_session(dir: &tempfile::TempDir, base_url: &str) -> std::path::PathBuf {
    let path = crate::credentials::credentials_path(&dir.path().join("config.yaml"));
    crate::credentials::write_entry(
        &path,
        base_url,
        CredentialEntry {
            secret: None,
            access_token: Some(ACCESS.to_string()),
            refresh_token: Some(REFRESH.to_string()),
            access_expires_at: None,
        },
    )
    .unwrap();
    path
}

fn is_cache_retained_error(result: &Result<bool, Error>) -> bool {
    matches!(
        result,
        Err(Error::Internal { correlation_id, .. }) if correlation_id == "logout_revoke"
    )
}

#[tokio::test]
async fn a_rate_limited_revocation_is_resent_after_its_retry_after() {
    let (base_url, tokens) = revoke_endpoint(|n| match n {
        2 => rate_limited("1"),
        _ => axum::http::StatusCode::OK.into_response(),
    })
    .await;
    let dir = tempfile::TempDir::new().unwrap();
    let path = cached_session(&dir, &base_url);

    let result = revoke_and_remove(&path, &base_url).await;

    assert!(
        matches!(result, Ok(true)),
        "logout must succeed once the rate-limited revocation is resent"
    );
    assert!(
        crate::credentials::lookup_entry(&path, &base_url).is_none(),
        "the entry is removed once every secret is revoked"
    );
    let tokens = tokens.lock().unwrap();
    assert_eq!(tokens.len(), 3, "refresh, access (429), access again");
    assert!(
        tokens[0] == REFRESH,
        "the refresh token is revoked first, taking its family with it"
    );
    assert_eq!(
        tokens.iter().filter(|sent| *sent == ACCESS).count(),
        2,
        "the rate-limited secret is sent exactly twice"
    );
    assert_eq!(
        tokens.iter().filter(|sent| *sent == REFRESH).count(),
        1,
        "an already-revoked secret is not sent again"
    );
}

/// The daemon never stops answering `429`. Each request runs on a live
/// clock: a clock paused while a loopback request is pending would
/// auto-advance to the HTTP client's timeout. Only once logout has created
/// its backoff sleep is the clock paused and jumped past the whole logout
/// deadline, so the test does not wait the deadline out in real time.
#[tokio::test]
async fn a_revocation_still_rate_limited_at_the_deadline_keeps_the_cache() {
    let (base_url, tokens) = revoke_endpoint(|_| rate_limited("10")).await;
    let dir = tempfile::TempDir::new().unwrap();
    let path = cached_session(&dir, &base_url);
    let sleeping = Arc::new(tokio::sync::Notify::new());
    let entered_sleep = sleeping.clone();
    tokio::spawn(async move {
        entered_sleep.notified().await;
        tokio::time::pause();
        tokio::time::advance(LOGOUT_REVOKE_DEADLINE + std::time::Duration::from_secs(1)).await;
    });

    let result = RATE_LIMIT_RETRY_SLEEPING
        .scope(sleeping, revoke_and_remove(&path, &base_url))
        .await;

    assert!(
        matches!(&result, Err(e @ Error::RateLimited { .. }) if e.exit_code() == 5),
        "a logout still rate-limited at its deadline is rate-limited (exit 5), cache retained"
    );
    assert!(
        crate::credentials::lookup_entry(&path, &base_url).is_some(),
        "the entry stays so a later logout can retry"
    );
    assert_eq!(
        tokens.lock().unwrap().len(),
        1,
        "nothing is resent once the deadline has passed"
    );
}

#[tokio::test]
async fn a_failed_revocation_ends_logout_at_once_without_retrying() {
    let (base_url, tokens) =
        revoke_endpoint(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response()).await;
    let dir = tempfile::TempDir::new().unwrap();
    let path = cached_session(&dir, &base_url);

    let result = revoke_and_remove(&path, &base_url).await;

    assert!(
        is_cache_retained_error(&result),
        "a 500 must fail the logout with the cache retained"
    );
    assert!(
        crate::credentials::lookup_entry(&path, &base_url).is_some(),
        "the entry stays so a later logout can retry"
    );
    assert_eq!(tokens.lock().unwrap().len(), 1, "a 500 is not retried");
}

/// The refresh revocation succeeds and the access revocation fails: logout
/// fails with the cache retained, but the retained entry no longer holds the
/// refresh token the daemon already revoked.
#[tokio::test]
async fn a_failure_after_the_refresh_revocation_drops_the_refresh_token_from_the_cache() {
    let (base_url, tokens) = revoke_endpoint(|n| match n {
        1 => axum::http::StatusCode::OK.into_response(),
        _ => axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    })
    .await;
    let dir = tempfile::TempDir::new().unwrap();
    let path = cached_session(&dir, &base_url);

    let result = revoke_and_remove(&path, &base_url).await;

    assert!(
        is_cache_retained_error(&result),
        "a 500 on the access revocation must fail the logout with the cache retained"
    );
    let entry = crate::credentials::lookup_entry(&path, &base_url)
        .expect("the entry stays so a later logout can retry");
    assert!(
        entry.refresh_token.is_none(),
        "the already-revoked refresh token must be dropped from the cache"
    );
    assert!(
        entry.access_token.is_some(),
        "the unrevoked access token stays cached for the retry"
    );
    assert_eq!(tokens.lock().unwrap().len(), 2, "refresh, then access");
}

/// A `/revoke` that never answers is abandoned at the logout deadline, not
/// left to the HTTP client's own (longer) timeout. Live clock throughout:
/// the deadline is short, so nothing is paused while a request is in flight.
#[tokio::test]
async fn a_revocation_still_unanswered_at_the_deadline_keeps_the_cache() {
    let app = axum::Router::new().route(
        "/revoke",
        axum::routing::post(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            axum::http::StatusCode::OK
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let dir = tempfile::TempDir::new().unwrap();
    let path = cached_session(&dir, &base_url);
    let started = std::time::Instant::now();

    let result =
        revoke_and_remove_within(&path, &base_url, std::time::Duration::from_millis(300)).await;

    assert!(
        is_cache_retained_error(&result),
        "an unanswered revocation must fail the logout with the cache retained"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "the deadline, not the client timeout, must end the wait"
    );
    let entry = crate::credentials::lookup_entry(&path, &base_url).unwrap();
    assert!(
        entry.refresh_token.is_some(),
        "nothing was confirmed revoked"
    );
}
