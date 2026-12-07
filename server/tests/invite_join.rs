//! Integration tests for the invitee's browser and raw-HTTP edges: the
//! standalone join page (`GET/POST /join`), and the public redeem/poll
//! routes' handling of malformed bodies, which must never echo a secret —
//! via `tower::ServiceExt::oneshot` against the full `build_router` router.

mod common;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use serde_json::Value;
use tower::ServiceExt;

use localdb_core::auth::Role;

use common::invites::{body_string, create_invite, get, post_form, redeem_invite};
use common::{
    create_store_as, json_body, make_enforced_app, request_with_bearer, seed_user_with_key,
};

/// Sends a raw, pre-serialized (and possibly not even valid JSON) body to
/// `uri`, with an explicit `Content-Type` header or none at all when
/// `content_type` is `None` — the shape the malformed-body tests below need
/// and the `Option<Value>`-based helpers above, which always serialize a
/// well-formed JSON value, can't express.
async fn post_raw_body(
    app: Router,
    uri: &str,
    content_type: Option<&str>,
    body: &str,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(Method::POST).uri(uri);
    if let Some(ct) = content_type {
        builder = builder.header("content-type", ct);
    }
    let resp = app
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    (status, json_body(resp.into_body()).await)
}

/// Stands in for a real secret (an invite token or a poll `request_secret`)
/// in the malformed-body tests below — any response that contains this
/// string indicates a leak.
const SENTINEL_SECRET: &str = "ldb_SENTINEL_DO_NOT_LEAK_6f2a9c";

// ---------------------------------------------------------------------------
// Standalone join page (`GET/POST /join`): a browser-only invitee path for
// someone with no OAuth client and no CLI running.
// ---------------------------------------------------------------------------

/// `consent_url` resolves to a page that renders the join form, with the
/// name field the join flow expects. The OAuth `/authorize` endpoint would
/// reject a bare `?invite=` link with `unsupported_response_type`.
#[tokio::test]
async fn consent_url_path_renders_the_join_form() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin-join-repro", Role::Admin).await;
    create_store_as(app.clone(), "docs", "shared", Some(&admin_secret)).await;
    let created = create_invite(app.clone(), &admin_secret, "open", &["docs"], 1).await;
    let consent_url = created["consent_url"].as_str().unwrap();
    let parsed = url::Url::parse(consent_url).unwrap();
    let path = format!("{}?{}", parsed.path(), parsed.query().unwrap_or_default());

    let resp = get(app, &path).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let html = body_string(resp.into_body()).await;
    assert!(html.contains(r#"name="requested_name""#));
}

#[tokio::test]
async fn get_join_without_invite_is_400() {
    let (_dir, _state, app) = make_enforced_app().await;
    let resp = get(app, "/join").await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn post_join_open_mode_returns_a_working_api_key() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin-join-open", Role::Admin).await;
    create_store_as(app.clone(), "docs", "shared", Some(&admin_secret)).await;
    let created = create_invite(app.clone(), &admin_secret, "open", &["docs"], 1).await;
    let token = created["token"].as_str().unwrap().to_string();

    let resp = post_form(
        app.clone(),
        "/join",
        &[
            ("invite", token.as_str()),
            ("requested_name", "join-newbie"),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["cache-control"], "no-store");
    let html = body_string(resp.into_body()).await;
    let api_key = html
        .split("<code>")
        .nth(1)
        .and_then(|s| s.split("</code>").next())
        .expect("the page must carry the API key in a <code> block")
        .to_string();
    assert!(api_key.starts_with("ldb_"));

    let resp = request_with_bearer(app, Method::GET, "/v1/auth/me", None, Some(&api_key)).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn post_join_closed_mode_returns_a_waiting_page() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin-join-closed", Role::Admin).await;
    let created = create_invite(app.clone(), &admin_secret, "closed", &[], 1).await;
    let token = created["token"].as_str().unwrap().to_string();

    let resp = post_form(
        app,
        "/join",
        &[
            ("invite", token.as_str()),
            ("requested_name", "join-closed"),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let html = body_string(resp.into_body()).await;
    assert!(html.contains(r#"data-on-approve="show""#));
    assert!(html.contains("data-poll-url="));
    assert!(html.contains(r#"id="api-key""#));
    let poll_url = html
        .split("data-poll-url=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("data-poll-url attribute must be present");
    assert!(
        poll_url.ends_with("/poll") && !poll_url.contains('?'),
        "data-poll-url must end in /poll and carry no query string"
    );
}

#[tokio::test]
async fn post_join_bad_token_rerenders_form_with_error() {
    let (_dir, _state, app) = make_enforced_app().await;
    let resp = post_form(
        app,
        "/join",
        &[
            ("invite", "ldb_totally-unknown"),
            ("requested_name", "someone"),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["cache-control"], "no-store");
    let html = body_string(resp.into_body()).await;
    assert!(html.contains(r#"name="requested_name""#));
    assert!(html.contains("class=\"error\""));
}

#[tokio::test]
async fn redeem_malformed_body_never_echoes_the_token_and_is_identical_across_shapes() {
    let (_dir, _state, app) = make_enforced_app().await;

    let (bare_string_status, bare_string_body) = post_raw_body(
        app.clone(),
        "/v1/invites/redeem",
        Some("application/json"),
        &format!("\"{SENTINEL_SECRET}\""),
    )
    .await;
    let (not_json_status, not_json_body) = post_raw_body(
        app.clone(),
        "/v1/invites/redeem",
        Some("application/json"),
        &format!("this is not json at all {SENTINEL_SECRET}"),
    )
    .await;
    let (no_content_type_status, no_content_type_body) = post_raw_body(
        app.clone(),
        "/v1/invites/redeem",
        None,
        &format!("\"{SENTINEL_SECRET}\""),
    )
    .await;

    for body in [&bare_string_body, &not_json_body, &no_content_type_body] {
        assert!(
            !body.to_string().contains(SENTINEL_SECRET),
            "response body must never echo the request body: {body}"
        );
    }
    assert_eq!(bare_string_status, StatusCode::BAD_REQUEST);
    assert_eq!(not_json_status, StatusCode::BAD_REQUEST);
    assert_eq!(no_content_type_status, StatusCode::BAD_REQUEST);
    assert_eq!(bare_string_body, not_json_body);
    assert_eq!(bare_string_body, no_content_type_body);
    assert_eq!(bare_string_body["code"], "invalid_request");
}

#[tokio::test]
async fn poll_malformed_body_never_echoes_the_secret_and_is_identical_across_shapes() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    let created = create_invite(app.clone(), &admin_secret, "closed", &[], 1).await;
    let token = created["token"].as_str().unwrap().to_string();
    let (_status, body) = redeem_invite(app.clone(), &token, "requester").await;
    let request_id = body["request_id"].as_str().unwrap().to_string();
    let uri = format!("/v1/invites/requests/{request_id}/poll");

    let (bare_string_status, bare_string_body) = post_raw_body(
        app.clone(),
        &uri,
        Some("application/json"),
        &format!("\"{SENTINEL_SECRET}\""),
    )
    .await;
    let (not_json_status, not_json_body) = post_raw_body(
        app.clone(),
        &uri,
        Some("application/json"),
        &format!("this is not json at all {SENTINEL_SECRET}"),
    )
    .await;
    let (no_content_type_status, no_content_type_body) =
        post_raw_body(app.clone(), &uri, None, &format!("\"{SENTINEL_SECRET}\"")).await;

    for body in [&bare_string_body, &not_json_body, &no_content_type_body] {
        assert!(
            !body.to_string().contains(SENTINEL_SECRET),
            "response body must never echo the request body: {body}"
        );
    }
    assert_eq!(bare_string_status, StatusCode::BAD_REQUEST);
    assert_eq!(not_json_status, StatusCode::BAD_REQUEST);
    assert_eq!(no_content_type_status, StatusCode::BAD_REQUEST);
    assert_eq!(bare_string_body, not_json_body);
    assert_eq!(bare_string_body, no_content_type_body);
    assert_eq!(bare_string_body["code"], "invalid_request");
}
