//! Integration tests: the unauthenticated invite surfaces — the `/join`
//! page and the consent page's invite branch render a generic `500` for a
//! server-side fault instead of its raw text, and the JSON redeem response
//! carries the documented fields and a poll link that honours
//! `server.public_url`'s path prefix.

mod common;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use serde_json::json;
use tower::ServiceExt;

use localdb_core::auth::{InviteMode, LOCALDB_CLI_CLIENT_ID};

use common::{
    json_body, make_app_with_mode_and_public_url, make_enforced_app, request_with_bearer,
};
use server::{AppState, AuthMode};

async fn post_form(app: Router, uri: &str, pairs: &[(&str, &str)]) -> (StatusCode, String) {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish();
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(uri)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

/// An open invite whose redemption fails inside the store: a trigger makes
/// every user insert raise an error worded like a raw constraint failure —
/// an internal fault whose text must not reach the page.
async fn invite_whose_redemption_fails(dir: &tempfile::TempDir, state: &AppState) -> String {
    let invite = state
        .auth()
        .create_invite(InviteMode::Open, &[], 1, None, "pages-admin")
        .await
        .unwrap()
        .secret;
    let conn = libsql::Builder::new_local(dir.path().join("localdb.db"))
        .build()
        .await
        .unwrap()
        .connect()
        .unwrap();
    conn.execute(
        "CREATE TRIGGER fail_user BEFORE INSERT ON users \
         BEGIN SELECT RAISE(FAIL, 'FOREIGN KEY constraint failed'); END",
        (),
    )
    .await
    .unwrap();
    invite
}

fn assert_generic_server_error(status: StatusCode, html: &str) {
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(html.contains("Something went wrong on the server"));
    for leak in ["unified DB error", "FOREIGN KEY", "constraint"] {
        assert!(!html.contains(leak), "page leaked internal detail: {leak}");
    }
}

#[tokio::test]
async fn join_page_renders_a_generic_500_for_a_storage_failure() {
    let (dir, state, app) = make_enforced_app().await;
    let invite = invite_whose_redemption_fails(&dir, &state).await;

    let (status, html) = post_form(
        app,
        "/join",
        &[("invite", &invite), ("requested_name", "joiner")],
    )
    .await;

    assert_generic_server_error(status, &html);
}

#[tokio::test]
async fn consent_page_invite_branch_renders_a_generic_500_for_a_storage_failure() {
    let (dir, state, app) = make_enforced_app().await;
    let invite = invite_whose_redemption_fails(&dir, &state).await;
    let (_, challenge) = localdb_core::auth::generate_pkce_pair();

    let (status, html) = post_form(
        app,
        "/authorize",
        &[
            ("response_type", "code"),
            ("client_id", LOCALDB_CLI_CLIENT_ID),
            ("redirect_uri", "http://127.0.0.1:43210/callback"),
            ("state", "s"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("invite", &invite),
            ("requested_name", "consenter"),
        ],
    )
    .await;

    assert_generic_server_error(status, &html);
}

#[tokio::test]
async fn open_redeem_returns_the_users_created_at() {
    let (_dir, state, app) = make_enforced_app().await;
    let invite = state
        .auth()
        .create_invite(InviteMode::Open, &[], 1, None, "admin")
        .await
        .unwrap()
        .secret;

    let resp = request_with_bearer(
        app,
        Method::POST,
        "/v1/invites/redeem",
        Some(json!({ "token": invite, "requested_name": "stamped" })),
        None,
    )
    .await;

    assert_eq!(resp.status(), StatusCode::CREATED);
    let body = json_body(resp.into_body()).await;
    assert!(body["user"]["created_at"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
}

async fn closed_redeem_poll_link(public_url: Option<&str>) -> (String, String) {
    let (_dir, state, app) =
        make_app_with_mode_and_public_url(AuthMode::Enforced, public_url).await;
    let invite = state
        .auth()
        .create_invite(InviteMode::Closed, &[], 1, None, "admin")
        .await
        .unwrap()
        .secret;
    let resp = request_with_bearer(
        app,
        Method::POST,
        "/v1/invites/redeem",
        Some(json!({ "token": invite, "requested_name": "waiter" })),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let body = json_body(resp.into_body()).await;
    (
        body["poll"].as_str().unwrap().to_string(),
        body["request_id"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn closed_redeem_poll_link_carries_the_public_url_path_prefix() {
    let (poll, id) = closed_redeem_poll_link(Some("https://example.test/db/")).await;
    assert!(
        poll == format!("/db/v1/invites/requests/{id}/poll"),
        "the poll hint must carry the public URL path prefix"
    );

    let (poll, id) = closed_redeem_poll_link(Some("https://example.test")).await;
    assert!(
        poll == format!("/v1/invites/requests/{id}/poll"),
        "a prefix-less public URL must give the bare poll path"
    );

    let (poll, id) = closed_redeem_poll_link(None).await;
    assert!(
        poll == format!("/v1/invites/requests/{id}/poll"),
        "no public URL must give the bare poll path"
    );
}
