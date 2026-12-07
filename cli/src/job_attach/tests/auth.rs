use super::*;

#[tokio::test]
async fn sse_and_polling_use_the_same_credentials() {
    for sse_available in [true, false] {
        let dir = TempDir::new().unwrap();
        let mut ctx = test_ctx();
        ctx.config = Some(dir.path().join("config.yaml"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        crate::credentials::write_entry(
            &crate::credentials::credentials_path(ctx.config.as_ref().unwrap()),
            &base,
            crate::credentials::CredentialEntry {
                access_token: Some("cached-token".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let app = Router::new()
            .route(
                "/v1/jobs/{id}/events",
                get(move |headers: axum::http::HeaderMap| async move {
                    assert_eq!(headers["authorization"], "Bearer cached-token");
                    if sse_available {
                        (
                            StatusCode::OK,
                            format!(
                                "event: job\ndata: {}\n\n",
                                serde_json::to_string(&sample_job("job-auth", IndexJobState::Done))
                                    .unwrap()
                            ),
                        )
                    } else {
                        (StatusCode::NOT_FOUND, String::new())
                    }
                }),
            )
            .route(
                "/v1/jobs/{id}",
                get(|headers: axum::http::HeaderMap| async move {
                    assert_eq!(headers["authorization"], "Bearer cached-token");
                    axum::Json(sample_job("job-auth", IndexJobState::Done))
                }),
            );
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let job = attach_daemon_job(&ctx, &base, "job-auth", false, None)
            .await
            .unwrap();
        assert_eq!(job.state, IndexJobState::Done);
        task.abort();
    }
}

/// A daemon served behind a path prefix gets only a credential stored under
/// its own base URL: one stored under the bare origin belongs to whatever
/// daemon serves the origin and must not reach the SSE attach request.
#[tokio::test]
async fn sse_path_does_not_send_an_origin_credential_to_a_daemon_under_a_path() {
    let dir = TempDir::new().unwrap();
    let mut ctx = test_ctx();
    ctx.config = Some(dir.path().join("config.yaml"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stored_key = format!("http://{addr}");
    let base = format!("http://{addr}/team");
    crate::credentials::write_entry(
        &crate::credentials::credentials_path(ctx.config.as_ref().unwrap()),
        &stored_key,
        crate::credentials::CredentialEntry {
            access_token: Some("origin-token".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let app = Router::new().route(
        "/team/v1/jobs/{id}/events",
        get(move |headers: axum::http::HeaderMap| async move {
            assert!(
                headers.get("authorization").is_none(),
                "the origin's credential must not be sent to /team"
            );
            (
                StatusCode::OK,
                format!(
                    "event: job\ndata: {}\n\n",
                    serde_json::to_string(&sample_job("job-prefix", IndexJobState::Done)).unwrap()
                ),
            )
        }),
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let job = attach_daemon_job(&ctx, &base, "job-prefix", false, None)
        .await
        .unwrap();
    assert_eq!(job.state, IndexJobState::Done);
    task.abort();
}

/// A redirect from the SSE route is a failure, never followed: a
/// same-origin redirect to another path prefix would otherwise carry the
/// bearer to whatever serves that path.
#[tokio::test]
async fn sse_attach_does_not_follow_a_redirect_with_the_bearer() {
    let dir = TempDir::new().unwrap();
    let mut ctx = test_ctx();
    ctx.config = Some(dir.path().join("config.yaml"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}/team");
    crate::credentials::write_entry(
        &crate::credentials::credentials_path(ctx.config.as_ref().unwrap()),
        &base,
        crate::credentials::CredentialEntry {
            access_token: Some("team-token".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let target_hit = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hit = target_hit.clone();
    let app = Router::new()
        .route(
            "/team/v1/jobs/{id}/events",
            get(|| async {
                (
                    StatusCode::TEMPORARY_REDIRECT,
                    [(axum::http::header::LOCATION, "/other/v1/jobs/job-r/events")],
                )
            }),
        )
        .route(
            "/other/v1/jobs/{id}/events",
            get(move || async move {
                hit.store(true, std::sync::atomic::Ordering::SeqCst);
                StatusCode::OK
            }),
        );
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let result = try_attach_via_sse(&ctx, &base, "job-r", None).await;
    assert!(
        matches!(result, Err(SseAttachError::Fallback)),
        "a redirect must fall back to polling"
    );
    assert!(
        !target_hit.load(std::sync::atomic::Ordering::SeqCst),
        "the redirect target must never be requested"
    );
    task.abort();
}
