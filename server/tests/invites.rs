//! Integration tests: invite create/list/revoke, closed-mode access
//! request approve/deny, and the public redeem/poll surface — via
//! `tower::ServiceExt::oneshot` against the full `build_router` router, the
//! same shape `admin_management.rs`/`oauth.rs` use.

mod common;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use tower::ServiceExt;

use localdb_core::auth::{AuthStore as _, Role};

use common::invites::{
    body_string, create_invite, form_encode, get, post_form, redeem_invite,
    request_with_bearer_and_host,
};
use common::{
    create_store_as, json_body, make_app_with_mode_and_public_url, make_enforced_app,
    request_with_bearer, seed_user_with_key,
};
use server::AuthMode;

async fn poll_request(app: Router, request_id: &str, secret: &str) -> (StatusCode, Value) {
    poll_request_raw(app, request_id, Some(json!({ "secret": secret }))).await
}

/// Like [`poll_request`], but takes an arbitrary (possibly absent) JSON
/// body, so tests can drive the missing-secret case `poll_request`'s fixed
/// shape can't express.
async fn poll_request_raw(
    app: Router,
    request_id: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(format!("/v1/invites/requests/{request_id}/poll"));
    let request_body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let resp = app
        .oneshot(builder.body(request_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    (status, json_body(resp.into_body()).await)
}

// ---------------------------------------------------------------------------
// Admin CRUD + 403-for-member
// ---------------------------------------------------------------------------

#[tokio::test]
async fn admin_invite_create_list_revoke_happy_path() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "root-admin", Role::Admin).await;
    create_store_as(app.clone(), "docs", "shared", Some(&admin_secret)).await;

    let created = create_invite(app.clone(), &admin_secret, "open", &["docs"], 1).await;
    assert_eq!(created["mode"], "open");
    let docs_id = state.store_row("docs").await.unwrap().id;
    assert_eq!(
        created["store_grants"],
        json!([{ "id": docs_id, "name": "docs" }])
    );
    assert!(created["token"].as_str().unwrap().starts_with("ldb_"));
    assert!(created["consent_url"]
        .as_str()
        .unwrap()
        .contains("/join?invite="));
    let invite_id = created["id"].as_str().unwrap().to_string();

    // List: no secrets present.
    let resp = request_with_bearer(
        app.clone(),
        Method::GET,
        "/v1/invites",
        None,
        Some(&admin_secret),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp.into_body()).await;
    let arr = body.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"], invite_id);
    assert_eq!(arr[0]["store_grants"], created["store_grants"]);
    assert!(
        arr[0].get("token").is_none(),
        "list must never carry the secret"
    );
    assert!(arr[0].get("token_hash").is_none());

    // Revoke.
    let resp = request_with_bearer(
        app.clone(),
        Method::DELETE,
        &format!("/v1/invites/{invite_id}"),
        None,
        Some(&admin_secret),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    // Revoking again is a clean 4xx, not a panic.
    let resp = request_with_bearer(
        app.clone(),
        Method::DELETE,
        &format!("/v1/invites/{invite_id}"),
        None,
        Some(&admin_secret),
    )
    .await;
    assert!(resp.status().is_client_error());
}

/// A store named twice in one create request is granted once, and the
/// create response reports it once — the same refs the listing shows.
#[tokio::test]
async fn invite_create_with_a_repeated_store_reports_it_once() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "root-admin", Role::Admin).await;
    create_store_as(app.clone(), "docs", "shared", Some(&admin_secret)).await;

    let created = create_invite(app.clone(), &admin_secret, "open", &["docs", "docs"], 1).await;
    let docs_id = state.store_row("docs").await.unwrap().id;
    assert_eq!(
        created["store_grants"],
        json!([{ "id": docs_id, "name": "docs" }])
    );

    let resp =
        request_with_bearer(app, Method::GET, "/v1/invites", None, Some(&admin_secret)).await;
    let listed = json_body(resp.into_body()).await;
    assert_eq!(listed[0]["store_grants"], created["store_grants"]);
}

/// An unknown store name fails the create with 404 `store_not_found`, even
/// when it follows a known name repeated in the same request, and no
/// invite is minted.
#[tokio::test]
async fn invite_create_with_an_unknown_store_is_store_not_found() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "root-admin", Role::Admin).await;
    create_store_as(app.clone(), "docs", "shared", Some(&admin_secret)).await;

    let stores = ["docs", "docs", "no-such-store"];
    let resp = request_with_bearer_and_host(
        app.clone(),
        Method::POST,
        "/v1/invites",
        Some(json!({ "mode": "open", "stores": stores, "max_uses": 1 })),
        Some(&admin_secret),
        Some("127.0.0.1:7700"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(json_body(resp.into_body()).await["code"], "store_not_found");

    let resp =
        request_with_bearer(app, Method::GET, "/v1/invites", None, Some(&admin_secret)).await;
    let listed = json_body(resp.into_body()).await;
    assert_eq!(listed, json!([]));
}

// ---------------------------------------------------------------------------
// consent_url base resolution: `server.public_url` when
// configured, else the sanitized `Host` header, else 400 — matching
// `server::auth::base_url::resolve_base_url` and how discovery.rs already
// tests it against the `.well-known` endpoints.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn consent_url_uses_configured_public_url_over_host_header() {
    let (_dir, state, app) =
        make_app_with_mode_and_public_url(AuthMode::Enforced, Some("https://db.example.com/"))
            .await;
    let admin_secret = seed_user_with_key(&state, "root-admin-pub", Role::Admin).await;
    create_store_as(app.clone(), "docs", "shared", Some(&admin_secret)).await;

    // Even with a hostile/irrelevant internal Host header, the configured
    // public_url must win — never a downgraded/internal-hostname link.
    let resp = request_with_bearer_and_host(
        app,
        Method::POST,
        "/v1/invites",
        Some(json!({ "mode": "open", "stores": ["docs"], "max_uses": 1 })),
        Some(&admin_secret),
        Some("10.0.0.5:7700"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created = json_body(resp.into_body()).await;
    let consent_url = created["consent_url"].as_str().unwrap();
    // The URL carries the invite token: the failure message is fixed and
    // never quotes any part of it.
    assert!(
        consent_url.starts_with("https://db.example.com/join?invite="),
        "expected the configured public_url as the base of a /join?invite= URL"
    );
}

#[tokio::test]
async fn consent_url_falls_back_to_sanitized_host_header_without_public_url() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "root-admin-host", Role::Admin).await;
    create_store_as(app.clone(), "docs", "shared", Some(&admin_secret)).await;

    let resp = request_with_bearer_and_host(
        app,
        Method::POST,
        "/v1/invites",
        Some(json!({ "mode": "open", "stores": ["docs"], "max_uses": 1 })),
        Some(&admin_secret),
        Some("192.168.1.50:8080"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created = json_body(resp.into_body()).await;
    let consent_url = created["consent_url"].as_str().unwrap();
    // The URL carries the invite token: the failure message is fixed and
    // never quotes any part of it.
    assert!(
        consent_url.starts_with("http://192.168.1.50:8080/join?invite="),
        "expected the sanitized Host header as the base of a /join?invite= URL"
    );
}

#[tokio::test]
async fn consent_url_rejects_hostile_host_header_without_public_url() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "root-admin-hostile", Role::Admin).await;
    create_store_as(app.clone(), "docs", "shared", Some(&admin_secret)).await;

    let resp = request_with_bearer_and_host(
        app,
        Method::POST,
        "/v1/invites",
        Some(json!({ "mode": "open", "stores": ["docs"], "max_uses": 1 })),
        Some(&admin_secret),
        Some("evil.com/../../etc/passwd"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = json_body(resp.into_body()).await;
    let text = body.to_string();
    assert!(
        !text.contains("evil.com"),
        "the hostile Host header must never be echoed back unsanitized: {text}"
    );
}

#[tokio::test]
async fn member_gets_403_on_every_invite_admin_route() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    let member_secret = seed_user_with_key(&state, "member1", Role::Member).await;
    create_store_as(app.clone(), "docs", "shared", Some(&admin_secret)).await;
    let created = create_invite(app.clone(), &admin_secret, "open", &["docs"], 1).await;
    let invite_id = created["id"].as_str().unwrap().to_string();

    for (method, uri) in [
        (Method::GET, "/v1/invites".to_string()),
        (Method::POST, "/v1/invites".to_string()),
        (Method::DELETE, format!("/v1/invites/{invite_id}")),
        (Method::GET, "/v1/invites/requests".to_string()),
        (
            Method::POST,
            format!("/v1/invites/requests/{invite_id}/approve"),
        ),
        (
            Method::POST,
            format!("/v1/invites/requests/{invite_id}/deny"),
        ),
    ] {
        let resp = request_with_bearer(
            app.clone(),
            method.clone(),
            &uri,
            Some(json!({ "mode": "open" })),
            Some(&member_secret),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "member should get 403 on {method} {uri}"
        );
    }
}

/// Naming a `private` store fails the create with 403 `forbidden`, and no
/// invite is minted. The request carries a `Host` header so the base-URL
/// resolution that runs first succeeds and the store check is what refuses.
#[tokio::test]
async fn create_invite_on_private_store_is_rejected() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    create_store_as(app.clone(), "secret-store", "private", Some(&admin_secret)).await;

    let resp = request_with_bearer_and_host(
        app.clone(),
        Method::POST,
        "/v1/invites",
        Some(json!({ "mode": "open", "stores": ["secret-store"], "max_uses": 1 })),
        Some(&admin_secret),
        Some("127.0.0.1:7700"),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "granting a private store via invite must be refused"
    );
    assert_eq!(json_body(resp.into_body()).await["code"], "forbidden");

    let resp =
        request_with_bearer(app, Method::GET, "/v1/invites", None, Some(&admin_secret)).await;
    let listed = json_body(resp.into_body()).await;
    assert_eq!(listed, json!([]));
}

// ---------------------------------------------------------------------------
// Public redeem: open mode
// ---------------------------------------------------------------------------

#[tokio::test]
async fn public_redeem_open_invite_201_shape_and_grants_work() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    create_store_as(app.clone(), "docs", "shared", Some(&admin_secret)).await;
    let created = create_invite(app.clone(), &admin_secret, "open", &["docs"], 1).await;
    let token = created["token"].as_str().unwrap().to_string();

    let (status, body) = redeem_invite(app.clone(), &token, "newbie").await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["user"]["name"], "newbie");
    let docs_id = state.store_row("docs").await.unwrap().id;
    assert_eq!(
        body["granted_stores"],
        json!([{ "id": docs_id, "name": "docs" }])
    );
    let api_key = body["api_key"].as_str().unwrap().to_string();
    assert!(api_key.starts_with("ldb_"));

    // The secret is present exactly once in the response (a single field).
    let occurrences = body
        .as_object()
        .unwrap()
        .values()
        .filter(|v| v.as_str() == Some(api_key.as_str()))
        .count();
    assert_eq!(occurrences, 1);

    // The credential actually authenticates and can read the granted store.
    let resp = request_with_bearer(
        app.clone(),
        Method::GET,
        "/v1/stores/docs",
        None,
        Some(&api_key),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn redeem_max_uses_one_double_redeem_is_4xx() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    let created = create_invite(app.clone(), &admin_secret, "open", &[], 1).await;
    let token = created["token"].as_str().unwrap().to_string();

    let (status, _) = redeem_invite(app.clone(), &token, "first").await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _) = redeem_invite(app.clone(), &token, "second").await;
    assert!(status.is_client_error());
}

#[tokio::test]
async fn redeem_revoked_invite_is_4xx() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    let created = create_invite(app.clone(), &admin_secret, "open", &[], 1).await;
    let invite_id = created["id"].as_str().unwrap().to_string();
    let token = created["token"].as_str().unwrap().to_string();

    let resp = request_with_bearer(
        app.clone(),
        Method::DELETE,
        &format!("/v1/invites/{invite_id}"),
        None,
        Some(&admin_secret),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let (status, _) = redeem_invite(app.clone(), &token, "someone").await;
    assert!(status.is_client_error());
}

#[tokio::test]
async fn redeem_unknown_token_is_4xx() {
    let (_dir, _state, app) = make_enforced_app().await;
    let (status, _) = redeem_invite(app, "ldb_totally-unknown", "someone").await;
    assert!(status.is_client_error());
}

// ---------------------------------------------------------------------------
// Public redeem + poll: closed mode
// ---------------------------------------------------------------------------

#[tokio::test]
async fn redeem_closed_invite_poll_hint_carries_no_secret() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    let created = create_invite(app.clone(), &admin_secret, "closed", &[], 1).await;
    let token = created["token"].as_str().unwrap().to_string();

    let (status, body) = redeem_invite(app.clone(), &token, "requester").await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let request_id = body["request_id"].as_str().unwrap().to_string();
    let request_secret = body["request_secret"].as_str().unwrap().to_string();
    let poll = body["poll"].as_str().unwrap();

    assert!(
        poll == format!("/v1/invites/requests/{request_id}/poll"),
        "the poll hint must be the request's bare poll path"
    );
    assert!(
        !poll.contains(&request_secret),
        "the poll hint must carry no secret"
    );
    assert!(
        !poll.contains('?'),
        "the poll hint must carry no query string"
    );
}

#[tokio::test]
async fn closed_invite_full_round_trip_pending_approve_poll_once_collected() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    create_store_as(app.clone(), "docs", "shared", Some(&admin_secret)).await;
    let created = create_invite(app.clone(), &admin_secret, "closed", &["docs"], 1).await;
    let token = created["token"].as_str().unwrap().to_string();

    let (status, body) = redeem_invite(app.clone(), &token, "requester").await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let request_id = body["request_id"].as_str().unwrap().to_string();
    let request_secret = body["request_secret"].as_str().unwrap().to_string();

    // Poll while pending.
    let (status, body) = poll_request(app.clone(), &request_id, &request_secret).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "pending");

    // Admin lists and approves.
    let resp = request_with_bearer(
        app.clone(),
        Method::GET,
        "/v1/invites/requests",
        None,
        Some(&admin_secret),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let list = json_body(resp.into_body()).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["state"], "pending");

    let resp = request_with_bearer(
        app.clone(),
        Method::POST,
        &format!("/v1/invites/requests/{request_id}/approve"),
        None,
        Some(&admin_secret),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let approved_user = json_body(resp.into_body()).await;
    assert_eq!(approved_user["name"], "requester");

    // First poll after approval: a freshly minted credential is handed back.
    let (status, body) = poll_request(app.clone(), &request_id, &request_secret).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "approved");
    let api_key = body["api_key"].as_str().unwrap().to_string();
    assert!(
        api_key != request_secret,
        "the poll-only request secret must never become the live API key"
    );

    // The request secret itself must never authenticate — it is poll-only.
    let resp = request_with_bearer(
        app.clone(),
        Method::GET,
        "/v1/stores/docs",
        None,
        Some(&request_secret),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // The freshly minted credential authenticates and can read the granted store.
    let resp = request_with_bearer(
        app.clone(),
        Method::GET,
        "/v1/stores/docs",
        None,
        Some(&api_key),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    // Second poll: terminal "collected" state, not the secret again.
    let (status, body) = poll_request(app.clone(), &request_id, &request_secret).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "collected");
    assert!(body.get("api_key").is_none());
}

#[tokio::test]
async fn closed_invite_deny_then_poll_denied() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    let created = create_invite(app.clone(), &admin_secret, "closed", &[], 1).await;
    let token = created["token"].as_str().unwrap().to_string();

    let (_status, body) = redeem_invite(app.clone(), &token, "requester").await;
    let request_id = body["request_id"].as_str().unwrap().to_string();
    let request_secret = body["request_secret"].as_str().unwrap().to_string();

    let resp = request_with_bearer(
        app.clone(),
        Method::POST,
        &format!("/v1/invites/requests/{request_id}/deny"),
        None,
        Some(&admin_secret),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let (status, body) = poll_request(app.clone(), &request_id, &request_secret).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "denied");
}

#[tokio::test]
async fn poll_unknown_id_wrong_secret_and_missing_secret_are_indistinguishable_over_http() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    let created = create_invite(app.clone(), &admin_secret, "closed", &[], 1).await;
    let token = created["token"].as_str().unwrap().to_string();
    let (_status, body) = redeem_invite(app.clone(), &token, "requester").await;
    let request_id = body["request_id"].as_str().unwrap().to_string();

    let (unknown_status, unknown_body) =
        poll_request(app.clone(), "totally-unknown-id", "ldb_whatever").await;
    let (wrong_secret_status, wrong_secret_body) =
        poll_request(app.clone(), &request_id, "ldb_wrong-secret").await;
    // A body with `secret` entirely absent, and one with `secret: ""`, must
    // both collapse to the same unauthorized shape as an unknown id or a
    // wrong secret — none of the four is distinguishable from the others.
    let (missing_field_status, missing_field_body) =
        poll_request_raw(app.clone(), &request_id, Some(json!({}))).await;
    let (empty_secret_status, empty_secret_body) = poll_request(app.clone(), &request_id, "").await;

    for (status, body) in [
        (unknown_status, &unknown_body),
        (wrong_secret_status, &wrong_secret_body),
        (missing_field_status, &missing_field_body),
        (empty_secret_status, &empty_secret_body),
    ] {
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["message"], unknown_body["message"]);
        assert_eq!(body["code"], unknown_body["code"]);
    }
}

#[tokio::test]
async fn old_get_poll_route_is_gone_and_never_mints_a_key() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    let created = create_invite(app.clone(), &admin_secret, "closed", &[], 1).await;
    let token = created["token"].as_str().unwrap().to_string();
    let (_status, body) = redeem_invite(app.clone(), &token, "requester").await;
    let request_id = body["request_id"].as_str().unwrap().to_string();
    let request_secret = body["request_secret"].as_str().unwrap().to_string();

    state.auth().approve_request(&request_id).await.unwrap();

    // The old GET route with the secret in the query string must no longer
    // resolve to the poll handler at all. Checked with a *valid* admin
    // bearer attached, so the result is unambiguous: this router's
    // merged fallback answers any entirely unmatched path with "missing
    // bearer token" when no bearer is presented (a pre-existing property
    // of how `public`/`protected` are merged in `daemon::build_router`,
    // unrelated to this route specifically) — attaching a bearer rules
    // that out and leaves only axum's genuine "no route matched" 404.
    let resp = request_with_bearer(
        app.clone(),
        Method::GET,
        &format!("/v1/invites/requests/{request_id}?secret={request_secret}"),
        None,
        Some(&admin_secret),
    )
    .await;
    assert!(
        resp.status() == StatusCode::NOT_FOUND || resp.status() == StatusCode::METHOD_NOT_ALLOWED,
        "the old GET poll route must be gone, got {}",
        resp.status()
    );

    // The approved request is still collectible via the real route — the
    // GET attempt above must not have minted (and thus burned) the key.
    let (status, body) = poll_request(app.clone(), &request_id, &request_secret).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "approved");
    assert!(body["api_key"].as_str().unwrap().starts_with("ldb_"));
}

#[tokio::test]
async fn poll_route_works_without_a_bearer_when_auth_is_enforced() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    let created = create_invite(app.clone(), &admin_secret, "closed", &[], 1).await;
    let token = created["token"].as_str().unwrap().to_string();
    let (_status, body) = redeem_invite(app.clone(), &token, "requester").await;
    let request_id = body["request_id"].as_str().unwrap().to_string();
    let request_secret = body["request_secret"].as_str().unwrap().to_string();

    // No `Authorization` header anywhere in `poll_request` — this would
    // 401 with "missing bearer token" if the route were on the protected
    // router instead of the public one.
    let (status, resp_body) = poll_request(app.clone(), &request_id, &request_secret).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resp_body["state"], "pending");
}

// ---------------------------------------------------------------------------
// Consent page: open-mode issues an OAuth code as the new user;
// closed-mode shows a request-submitted page; hostile params are escaped.
// ---------------------------------------------------------------------------

const CLIENT_ID: &str = "localdb-cli";
const REDIRECT_URI: &str = "http://127.0.0.1:9999/callback";

fn authorize_query(invite_token: &str) -> String {
    form_encode(&[
        ("response_type", "code"),
        ("client_id", CLIENT_ID),
        ("redirect_uri", REDIRECT_URI),
        ("state", "xyz"),
        (
            "code_challenge",
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
        ),
        ("code_challenge_method", "S256"),
        ("invite", invite_token),
    ])
}

#[tokio::test]
async fn consent_page_open_invite_issues_oauth_code_as_new_user() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    let created = create_invite(app.clone(), &admin_secret, "open", &[], 1).await;
    let token = created["token"].as_str().unwrap().to_string();

    // GET renders the invite-redemption variant of the form.
    let resp = get(
        app.clone(),
        &format!("/authorize?{}", authorize_query(&token)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let html = body_string(resp.into_body()).await;
    assert!(
        html.contains("requested_name"),
        "form should ask for a name"
    );
    assert!(
        html.contains(&token),
        "invite token should round-trip in a hidden field"
    );

    // POST with a chosen name redeems the invite and redirects with a code.
    let resp = post_form(
        app.clone(),
        "/authorize",
        &[
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", REDIRECT_URI),
            ("state", "xyz"),
            (
                "code_challenge",
                "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
            ),
            ("code_challenge_method", "S256"),
            ("invite", &token),
            ("requested_name", "browser-newbie"),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let location = resp
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(location.starts_with(REDIRECT_URI));
    let url = url::Url::parse(&location).unwrap();
    let code = url
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.to_string())
        .unwrap();

    // Exchange the code for tokens (RFC 6749 §4.1.3) — no PKCE verifier was
    // ever registered in this test, so use the plain flow only to confirm a
    // code was minted for a *new* user, not to complete the full exchange
    // (a genuine `code_verifier` wasn't generated here — the consent page
    // doesn't need one to redeem an invite, only `POST /token` does).
    let user = state
        .auth_store()
        .get_user_by_name("browser-newbie")
        .await
        .unwrap();
    assert!(
        user.is_some(),
        "the invite redemption must have created the user"
    );
    assert!(!code.is_empty());
}

#[tokio::test]
async fn consent_page_closed_invite_shows_request_submitted_page() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin1", Role::Admin).await;
    let created = create_invite(app.clone(), &admin_secret, "closed", &[], 1).await;
    let token = created["token"].as_str().unwrap().to_string();

    let resp = post_form(
        app.clone(),
        "/authorize",
        &[
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", REDIRECT_URI),
            ("state", "xyz"),
            (
                "code_challenge",
                "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
            ),
            ("code_challenge_method", "S256"),
            ("invite", &token),
            ("requested_name", "closed-requester"),
        ],
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "closed-mode invite must render a page, not redirect"
    );
    let html = body_string(resp.into_body()).await;
    assert!(html.contains("Waiting for an administrator"));
    assert!(html.contains("data-request-secret="));
    assert!(html.contains(r#"form="authorize-form""#));
    assert!(html.contains(r#"data-on-approve="submit""#));
    assert!(html.contains("data-poll-url="));
    let poll_url = html
        .split("data-poll-url=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("data-poll-url attribute must be present");
    assert!(
        poll_url.ends_with("/poll") && !poll_url.contains('?'),
        "data-poll-url must end in /poll and carry no query string"
    );

    // No user was created and no OAuth code issued.
    let user = state
        .auth_store()
        .get_user_by_name("closed-requester")
        .await
        .unwrap();
    assert!(user.is_none());
}

#[tokio::test]
async fn consent_page_escapes_hostile_invite_token() {
    let (_dir, _state, app) = make_enforced_app().await;
    let hostile = "<script>alert(1)</script>";

    let resp = get(
        app.clone(),
        &format!("/authorize?{}", authorize_query(hostile)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let html = body_string(resp.into_body()).await;
    assert!(
        !html.contains("<script>alert(1)</script>"),
        "hostile invite token must be HTML-escaped: {html}"
    );
    assert!(html.contains("&lt;script&gt;"));
}

#[tokio::test]
async fn browser_closed_invite_retains_secret_and_resumes_original_oauth_flow() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "admin", Role::Admin).await;
    let created = create_invite(app.clone(), &admin_secret, "closed", &[], 1).await;
    let token = created["token"].as_str().unwrap();
    let (verifier, challenge) = localdb_core::auth::generate_pkce_pair();
    let response = post_form(
        app.clone(),
        "/authorize",
        &[
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", REDIRECT_URI),
            ("state", "original-state"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("invite", token),
            ("requested_name", "browser-reader"),
        ],
    )
    .await;
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["referrer-policy"], "no-referrer");
    let html = body_string(response.into_body()).await;
    let attr = |name: &str| {
        html.split(&format!("{name}=\""))
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .to_string()
    };
    let request_id = attr("data-request-id");
    let secret = attr("data-request-secret");
    assert!(html.contains("original-state"));
    assert!(matches!(
        state
            .auth()
            .poll_request(&request_id, &secret)
            .await
            .unwrap(),
        localdb_core::auth::PollOutcome::Pending
    ));
    state.auth().approve_request(&request_id).await.unwrap();
    let poll = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v1/invites/requests/{request_id}/poll"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "secret": secret }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let credential = json_body(poll.into_body()).await;
    let response = post_form(
        app.clone(),
        "/authorize",
        &[
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", REDIRECT_URI),
            ("state", "original-state"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("credential", credential["api_key"].as_str().unwrap()),
        ],
    )
    .await;
    let redirect = url::Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
    let pairs: std::collections::HashMap<_, _> = redirect.query_pairs().into_owned().collect();
    assert_eq!(pairs["state"], "original-state");
    let response = post_form(
        app.clone(),
        "/token",
        &[
            ("grant_type", "authorization_code"),
            ("code", &pairs["code"]),
            ("redirect_uri", REDIRECT_URI),
            ("client_id", CLIENT_ID),
            ("code_verifier", &verifier),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(state.auth_store().list_users().await.unwrap().len(), 2);
}
