//! Integration tests for the OAuth redirect policy at `/authorize`,
//! `/register` and `/token`, via `tower::ServiceExt::oneshot` against the
//! full `build_router` router: the out-of-band redirect
//! (`urn:ietf:wg:oauth:2.0:oob`) is accepted nowhere — not in a new
//! request, and not from a client row or an authorization code persisted
//! under an older, looser policy.

mod common;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use localdb_core::auth::{AuthCodeRow, AuthStore as _, OAuthClientRow, Role};
use tower::ServiceExt;

use common::{json_body, make_enforced_app};

const CLIENT_ID: &str = "localdb-cli";
const OOB_REDIRECT: &str = "urn:ietf:wg:oauth:2.0:oob";

fn form_encode(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

async fn get(app: Router, uri: &str) -> axum::response::Response {
    app.oneshot(
        Request::builder()
            .method(Method::GET)
            .uri(uri)
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap()
}

async fn post_form(app: Router, uri: &str, pairs: &[(&str, &str)]) -> axum::response::Response {
    app.oneshot(
        Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(form_encode(pairs)))
            .unwrap(),
    )
    .await
    .unwrap()
}

async fn body_string(body: Body) -> String {
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

async fn seed_admin_with_key(state: &server::AppState, name: &str) -> String {
    let user = state.auth().create_user(name, Role::Admin).await.unwrap();
    state.auth().issue_api_key(&user.id).await.unwrap().secret
}

fn authorize_query_for(
    client_id: &str,
    state_param: &str,
    challenge: &str,
    redirect_uri: &str,
) -> String {
    format!(
        "/authorize?{}",
        form_encode(&[
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", redirect_uri),
            ("state", state_param),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
        ])
    )
}

fn authorize_query(state_param: &str, challenge: &str, redirect_uri: &str) -> String {
    authorize_query_for(CLIENT_ID, state_param, challenge, redirect_uri)
}

/// The out-of-band sentinel is not a redirect URI any client may use: a
/// first-party client that cannot receive the redirect has the user paste
/// it back, still against its loopback URI.
#[tokio::test]
async fn authorize_rejects_the_oob_redirect() {
    let (_dir, state, app) = make_enforced_app().await;
    let secret = seed_admin_with_key(&state, "oob-user").await;
    let (_verifier, challenge) = localdb_core::auth::generate_pkce_pair();

    let resp = get(app.clone(), &authorize_query("s", &challenge, OOB_REDIRECT)).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = body_string(resp.into_body()).await;
    assert!(
        !body.contains("<form"),
        "an OOB authorize request must not get a consent form: {body}"
    );

    let resp = post_form(
        app,
        "/authorize",
        &[
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", OOB_REDIRECT),
            ("state", "s"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("credential", &secret),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(
        resp.headers().get("location").is_none(),
        "no code may be issued for an OOB redirect"
    );
    let body = body_string(resp.into_body()).await;
    assert!(
        !body.contains("ldb_"),
        "no code may be rendered (body len {})",
        body.len()
    );
}

#[tokio::test]
async fn register_rejects_the_oob_redirect() {
    let (_dir, _state, app) = make_enforced_app().await;
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/register")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({ "redirect_uris": [OOB_REDIRECT] }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = json_body(resp.into_body()).await;
    assert_eq!(body["error"], "invalid_redirect_uri");
}

/// A registered client row persisted under an older, looser policy — one
/// listing the OOB sentinel among its redirects — cannot use that redirect:
/// `/authorize` re-checks the stored redirect against the registration
/// policy, and issues no code for it. Its other, valid redirect still works.
#[tokio::test]
async fn authorize_rejects_a_stored_client_oob_redirect() {
    let (_dir, state, app) = make_enforced_app().await;
    let secret = seed_admin_with_key(&state, "legacy-client-user").await;
    let client = OAuthClientRow {
        id: "legacy-oob-client".to_string(),
        client_name: Some("legacy".to_string()),
        redirect_uris: vec![
            OOB_REDIRECT.to_string(),
            "https://app.example.com/cb".to_string(),
        ],
        created_at: localdb_core::auth::rfc3339_from_now(-60),
    };
    state
        .auth_store()
        .create_oauth_client(&client)
        .await
        .unwrap();
    let (_verifier, challenge) = localdb_core::auth::generate_pkce_pair();

    let resp = get(
        app.clone(),
        &authorize_query_for(&client.id, "s", &challenge, OOB_REDIRECT),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = body_string(resp.into_body()).await;
    assert!(!body.contains("<form"), "no consent form for OOB: {body}");

    let resp = post_form(
        app.clone(),
        "/authorize",
        &[
            ("response_type", "code"),
            ("client_id", &client.id),
            ("redirect_uri", OOB_REDIRECT),
            ("state", "s"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("credential", &secret),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(
        resp.headers().get("location").is_none(),
        "no code may be issued for a stored OOB redirect"
    );

    let resp = get(
        app,
        &authorize_query_for(&client.id, "s", &challenge, "https://app.example.com/cb"),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "the client's valid redirect still renders the consent page"
    );
}

/// An unexpired authorization code bound to the OOB sentinel, persisted
/// before that redirect was removed, is not redeemable at `/token`.
#[tokio::test]
async fn token_rejects_a_stored_oob_authorization_code() {
    let (_dir, state, app) = make_enforced_app().await;
    let user = state
        .auth()
        .create_user("legacy-code-user", Role::Admin)
        .await
        .unwrap();
    let (verifier, challenge) = localdb_core::auth::generate_pkce_pair();
    let minted = localdb_core::auth::mint_secret();
    let row = AuthCodeRow {
        id: "legacy-oob-code".to_string(),
        client_id: CLIENT_ID.to_string(),
        user_id: user.id.clone(),
        code_hash: minted.hash.clone(),
        code_challenge: challenge,
        code_challenge_method: "S256".to_string(),
        redirect_uri: OOB_REDIRECT.to_string(),
        expires_at: localdb_core::auth::rfc3339_from_now(300),
        consumed_at: None,
        created_at: localdb_core::auth::rfc3339_from_now(-10),
        minted_by_family: None,
        issued_family_id: None,
    };
    state.auth_store().create_auth_code(&row).await.unwrap();

    let resp = post_form(
        app,
        "/token",
        &[
            ("grant_type", "authorization_code"),
            ("code", &minted.secret),
            ("redirect_uri", OOB_REDIRECT),
            ("client_id", CLIENT_ID),
            ("code_verifier", &verifier),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = json_body(resp.into_body()).await;
    assert_eq!(body["error"], "invalid_grant");
    assert!(
        body.get("access_token").is_none(),
        "an error response must carry no access token"
    );
}
