use super::*;

// -----------------------------------------------------------------
// `localdb login --invite <token>`
// -----------------------------------------------------------------

#[tokio::test]
async fn perform_invite_login_open_mode_persists_api_key_and_creates_user() {
    let (dir, state, base_url) = spawn_test_daemon().await;
    let admin = state
        .auth()
        .create_user("admin", Role::Admin)
        .await
        .unwrap();
    let issued = state
        .auth()
        .create_invite(
            localdb_core::auth::InviteMode::Open,
            &[],
            1,
            None,
            &admin.id,
        )
        .await
        .unwrap();
    let ctx = ctx_for(&dir);

    let result = perform_invite_login(
        &ctx,
        &base_url,
        &issued.secret,
        Some("newbie"),
        std::time::Duration::from_millis(10),
    )
    .await;
    assert!(
        result.is_ok(),
        "open-mode invite login should succeed: {:?}",
        result.err()
    );
    let (joined_name, bearer) = result.unwrap();
    assert_eq!(joined_name, "newbie");
    assert!(
        !bearer.is_empty(),
        "the login's own bearer must be returned"
    );

    let credentials_file = crate::credentials::credentials_path(&dir.path().join("config.yaml"));
    let entry = crate::credentials::lookup_entry(&credentials_file, &base_url)
        .expect("credentials.json must have an entry after invite login");
    assert!(entry.secret.unwrap().starts_with("ldb_"));
    assert!(
        entry.access_token.is_none(),
        "an invite-redeemed API key has no expiry, unlike the OAuth access-token shape"
    );

    let user = state.auth_store().get_user_by_name("newbie").await.unwrap();
    assert!(
        user.is_some(),
        "the invite redemption must have created the user"
    );
}

/// A blank `--name` is refused before the redeem request, so the one-use
/// invite stays unspent and no user is created: the same invite then
/// redeems under a valid name.
#[tokio::test]
async fn perform_invite_login_with_a_blank_name_spends_nothing() {
    let (dir, state, base_url) = spawn_test_daemon().await;
    let admin = state
        .auth()
        .create_user("admin", Role::Admin)
        .await
        .unwrap();
    let issued = state
        .auth()
        .create_invite(
            localdb_core::auth::InviteMode::Open,
            &[],
            1,
            None,
            &admin.id,
        )
        .await
        .unwrap();
    let ctx = ctx_for(&dir);
    let users_before = state.auth_store().list_users().await.unwrap().len();

    let result = perform_invite_login(
        &ctx,
        &base_url,
        &issued.secret,
        Some("   "),
        std::time::Duration::from_millis(10),
    )
    .await;
    assert!(
        matches!(result, Err(Error::InvalidRequest { .. })),
        "a blank explicit name must be a usage error"
    );
    assert!(
        state.auth_store().list_users().await.unwrap().len() == users_before,
        "a refused name must create no user"
    );

    let retry = perform_invite_login(
        &ctx,
        &base_url,
        &issued.secret,
        Some("newbie"),
        std::time::Duration::from_millis(10),
    )
    .await;
    assert!(
        retry.is_ok(),
        "the one-use invite must still be unspent after the refused name"
    );
}

#[tokio::test]
async fn perform_invite_login_open_mode_wrong_token_fails() {
    let (dir, _state, base_url) = spawn_test_daemon().await;
    let ctx = ctx_for(&dir);

    let result = perform_invite_login(
        &ctx,
        &base_url,
        "ldb_not-a-real-invite",
        Some("someone"),
        std::time::Duration::from_millis(10),
    )
    .await;
    assert!(result.is_err(), "an unknown invite token must fail");
}

#[tokio::test]
async fn perform_invite_login_closed_mode_polls_until_admin_approves() {
    let (dir, state, base_url) = spawn_test_daemon().await;
    let admin = state
        .auth()
        .create_user("admin2", Role::Admin)
        .await
        .unwrap();
    let issued = state
        .auth()
        .create_invite(
            localdb_core::auth::InviteMode::Closed,
            &[],
            1,
            None,
            &admin.id,
        )
        .await
        .unwrap();
    let ctx = ctx_for(&dir);

    // Drive the poll loop with a short interval so this test exercises
    // several real iterations (not just one) before the approval lands.
    let login_task = tokio::spawn({
        let ctx = ctx.clone();
        let base_url = base_url.clone();
        let token = issued.secret.clone();
        async move {
            perform_invite_login(
                &ctx,
                &base_url,
                &token,
                Some("closed-newbie"),
                std::time::Duration::from_millis(20),
            )
            .await
        }
    });

    // Wait for the access request to appear, failing fast (rather than
    // hanging) if the login task exits before it does — that would mean the
    // request was never created, not that we should keep waiting.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let request_id = loop {
        if login_task.is_finished() {
            let result = login_task.await;
            panic!(
                "login task finished before its access request appeared (succeeded: {})",
                matches!(result, Ok(Ok(_)))
            );
        }
        let reqs = state.auth_store().list_access_requests().await.unwrap();
        if let Some(r) = reqs.iter().find(|r| r.requested_name == "closed-newbie") {
            break r.id.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for the access request to appear"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    };

    // Let the poll loop run a few real iterations before approving: observe
    // the request actually staying `Pending` (and the login task still
    // running) across a few poll_interval-spaced checks, instead of
    // sleeping a fixed, arbitrary duration.
    for _ in 0..3 {
        if login_task.is_finished() {
            let result = login_task.await;
            panic!(
                "login task finished before approval (succeeded: {})",
                matches!(result, Ok(Ok(_)))
            );
        }
        let reqs = state.auth_store().list_access_requests().await.unwrap();
        let still_pending = reqs
            .iter()
            .any(|r| r.id == request_id && r.state == AccessRequestState::Pending);
        assert!(
            still_pending,
            "access request should still be pending before approval"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    state.auth().approve_request(&request_id).await.unwrap();

    let result = login_task.await.unwrap();
    assert!(
        result.is_ok(),
        "closed-mode invite login should eventually succeed once approved: {:?}",
        result.err()
    );

    let credentials_file = crate::credentials::credentials_path(&dir.path().join("config.yaml"));
    let entry = crate::credentials::lookup_entry(&credentials_file, &base_url)
        .expect("credentials.json must have an entry after approval");
    assert!(entry.secret.unwrap().starts_with("ldb_"));
}

#[tokio::test]
async fn perform_invite_login_closed_mode_denied_fails_with_clear_error() {
    let (dir, state, base_url) = spawn_test_daemon().await;
    let admin = state
        .auth()
        .create_user("admin3", Role::Admin)
        .await
        .unwrap();
    let issued = state
        .auth()
        .create_invite(
            localdb_core::auth::InviteMode::Closed,
            &[],
            1,
            None,
            &admin.id,
        )
        .await
        .unwrap();
    let ctx = ctx_for(&dir);

    let login_task = tokio::spawn({
        let ctx = ctx.clone();
        let base_url = base_url.clone();
        let token = issued.secret.clone();
        async move {
            perform_invite_login(
                &ctx,
                &base_url,
                &token,
                Some("denied-newbie"),
                std::time::Duration::from_millis(10),
            )
            .await
        }
    });

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let request_id = loop {
        if login_task.is_finished() {
            let result = login_task.await;
            panic!(
                "login task finished before its access request appeared (succeeded: {})",
                matches!(result, Ok(Ok(_)))
            );
        }
        let reqs = state.auth_store().list_access_requests().await.unwrap();
        if let Some(r) = reqs.iter().find(|r| r.requested_name == "denied-newbie") {
            break r.id.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for the access request to appear"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    };
    state.auth().deny_request(&request_id).await.unwrap();

    let result = login_task.await.unwrap();
    let Err(err) = result else {
        panic!("a denied request must surface as an error");
    };
    assert!(matches!(err, Error::Unauthorized { .. }));
}

#[tokio::test]
async fn invite_duplicate_name_preserves_invalid_request() {
    let (dir, state, base) = spawn_test_daemon().await;
    state
        .auth()
        .create_user("taken", Role::Member)
        .await
        .unwrap();
    let invite = state
        .auth()
        .create_invite(localdb_core::auth::InviteMode::Open, &[], 1, None, "admin")
        .await
        .unwrap();
    let Err(error) = perform_invite_login(
        &ctx_for(&dir),
        &base,
        &invite.secret,
        Some("taken"),
        std::time::Duration::from_millis(1),
    )
    .await
    else {
        panic!("a duplicate name must fail the invite login");
    };
    assert!(matches!(error, Error::InvalidRequest { .. }), "{error:?}");
}

#[tokio::test]
async fn polling_stops_on_http_errors_and_malformed_success() {
    for (status, body) in [
        (
            400,
            serde_json::json!({"code":"invalid_request","message":"bad request"}),
        ),
        (
            500,
            serde_json::json!({"code":"internal","message":"unavailable"}),
        ),
        (200, serde_json::json!({"unexpected":true})),
    ] {
        let app = axum::Router::new().fallback(move || async move {
            (
                axum::http::StatusCode::from_u16(status).unwrap(),
                axum::Json(body),
            )
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            poll_until_decided(
                &reqwest::Client::new(),
                &base,
                "id",
                "secret",
                std::time::Duration::from_millis(1),
            ),
        )
        .await
        .expect("poll must terminate");
        assert!(result.is_err());
        server.abort();
    }
}

#[tokio::test]
async fn poll_until_decided_sends_the_secret_in_the_json_body_not_the_url() {
    let recorded: Arc<std::sync::Mutex<Option<(String, String)>>> =
        Arc::new(std::sync::Mutex::new(None));
    let recorded_clone = recorded.clone();

    let app = axum::Router::new().route(
        "/v1/invites/requests/{id}/poll",
        axum::routing::post(move |uri: axum::http::Uri, body: axum::body::Bytes| {
            let recorded = recorded_clone.clone();
            async move {
                *recorded.lock().unwrap() =
                    Some((uri.to_string(), String::from_utf8_lossy(&body).into_owned()));
                axum::Json(serde_json::json!({ "state": "approved", "api_key": "ldb_minted" }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    // A request id with a space, to prove it's percent-encoded as a path
    // segment rather than dropped into the URL raw.
    let result = poll_until_decided(
        &reqwest::Client::new(),
        &base,
        "req id",
        "ldb_topsecret",
        std::time::Duration::from_millis(1),
    )
    .await;
    assert_eq!(result.unwrap(), "ldb_minted");

    let (uri, body) = recorded
        .lock()
        .unwrap()
        .clone()
        .expect("the mock daemon must have recorded exactly one poll request");
    assert!(
        !uri.contains('?'),
        "the poll request's URI must carry no query string"
    );
    assert!(
        !uri.contains("ldb_topsecret"),
        "the secret must never appear in the URI"
    );
    assert!(
        uri.contains("req%20id"),
        "the request id must be percent-encoded as a path segment"
    );

    let json_body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json_body["secret"], "ldb_topsecret");

    server.abort();
}

/// A `429` from the daemon's per-IP rate limiter (specs/05-surfaces.md
/// §3.1) must not end the poll loop as a failure — `poll_until_decided`
/// sleeps the given `Retry-After` and keeps polling, so a login that
/// happens to collide with another concurrent login sharing the same IP
/// still completes.
#[tokio::test]
async fn poll_until_decided_survives_a_429_and_keeps_polling() {
    let call_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let call_count_clone = call_count.clone();

    let app = axum::Router::new().route(
        "/v1/invites/requests/{id}/poll",
        axum::routing::post(move |_body: axum::body::Bytes| {
            let call_count = call_count_clone.clone();
            async move {
                let n = call_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n == 0 {
                    (
                        axum::http::StatusCode::TOO_MANY_REQUESTS,
                        [("retry-after", "0")],
                        axum::Json(serde_json::json!({
                            "code": "rate_limited",
                            "message": "too many requests"
                        })),
                    )
                        .into_response()
                } else {
                    axum::Json(serde_json::json!({ "state": "approved", "api_key": "ldb_minted" }))
                        .into_response()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        poll_until_decided(
            &reqwest::Client::new(),
            &base,
            "req-id",
            "ldb_topsecret",
            std::time::Duration::from_millis(1),
        ),
    )
    .await
    .expect("poll must terminate");

    assert_eq!(
        result.unwrap(),
        "ldb_minted",
        "the loop must survive the 429 and collect the key on the next poll"
    );
    assert_eq!(
        call_count.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "exactly one 429 then one success"
    );

    server.abort();
}

/// A proxy can send a `429`'s status line and headers promptly while the
/// body itself stalls indefinitely (e.g. a broken upstream it is still
/// waiting on). `poll_until_decided` must not read that body — the decision
/// to wait and retry comes from the status and `Retry-After` alone — so the
/// loop moves on to the next request instead of hanging on it. This runs on
/// real time against a real socket (no `start_paused`, no elapsed-time
/// equality assertion): the outer `timeout` is a generous hang guard, not a
/// timing assertion, and only fires if the regression this test pins comes
/// back.
#[tokio::test]
async fn poll_until_decided_does_not_wait_on_a_stalled_429_body() {
    let call_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let call_count_clone = call_count.clone();

    let app = axum::Router::new().route(
        "/v1/invites/requests/{id}/poll",
        axum::routing::post(move |_body: axum::body::Bytes| {
            let call_count = call_count_clone.clone();
            async move {
                let n = call_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n == 0 {
                    // Headers (status + Retry-After) go out immediately;
                    // the body is a stream that never yields and never
                    // ends, standing in for a proxy whose body never
                    // arrives.
                    axum::response::Response::builder()
                        .status(axum::http::StatusCode::TOO_MANY_REQUESTS)
                        .header("retry-after", "0")
                        .body(axum::body::Body::from_stream(futures::stream::pending::<
                            Result<axum::body::Bytes, std::io::Error>,
                        >()))
                        .unwrap()
                } else {
                    axum::Json(serde_json::json!({ "state": "approved", "api_key": "ldb_minted" }))
                        .into_response()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        poll_until_decided(
            &reqwest::Client::new(),
            &base,
            "req-id",
            "ldb_topsecret",
            std::time::Duration::from_millis(1),
        ),
    )
    .await
    .expect(
        "the poll must move on to the next request promptly, not hang reading the stalled \
         429 body",
    );

    assert_eq!(
        result.unwrap(),
        "ldb_minted",
        "the loop must survive the stalled 429 and collect the key on the next poll"
    );
    assert_eq!(
        call_count.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "exactly one stalled 429 then one success"
    );

    server.abort();
}

// -----------------------------------------------------------------
// Bounding `poll_until_decided`'s handling of a `429`'s `Retry-After` (a
// hostile or merely broken value must not stall login indefinitely, nor
// hot-loop, and repeated `429`s must eventually give up) is covered by the
// pure, table-driven `next_poll_step`/`retry_after_duration` tests in
// `rate_limit_tests.rs` — no socket or clock involved there. The end-to-end
// test just above (`poll_until_decided_survives_a_429_and_keeps_polling`)
// is the one test of the real HTTP path, on real time with a tiny poll
// interval and a hang-guard timeout; it asserts on the outcome, not on
// elapsed time, so it carries no dependence on wall-clock timing or
// machine load.
// -----------------------------------------------------------------
