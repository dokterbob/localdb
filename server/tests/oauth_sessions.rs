//! Integration tests for how `POST /token` ties a session to the
//! authorization that created it: the refresh grant's client binding
//! (`client_id` required, and only the client that obtained the session may
//! refresh it), and the revocation of a session whose authorization code is
//! replayed. Driven through the full `build_router` router, auth layer
//! included.

mod common;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use localdb_core::auth::Role;
use tower::ServiceExt;

use common::{json_body, make_enforced_app, request_with_bearer};

const CLIENT_ID: &str = "localdb-cli";
const REDIRECT_URI: &str = "http://127.0.0.1:9999/callback";

fn form_encode(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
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

/// Authorize as the built-in client with an admin's API key and return the
/// authorization code plus the PKCE verifier that redeems it.
async fn authorize(app: Router, state: &server::AppState, name: &str) -> (String, String) {
    let user = state.auth().create_user(name, Role::Admin).await.unwrap();
    let credential = state.auth().issue_api_key(&user.id).await.unwrap().secret;
    let (verifier, challenge) = localdb_core::auth::generate_pkce_pair();
    let resp = post_form(
        app,
        "/authorize",
        &[
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", REDIRECT_URI),
            ("state", "s"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("credential", &credential),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER, "expected a redirect");
    let location = resp
        .headers()
        .get("location")
        .expect("redirect must carry a Location header")
        .to_str()
        .unwrap()
        .to_string();
    let (_, query) = location.split_once('?').expect("Location carries a query");
    let code = url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.into_owned())
        .expect("Location must carry `code`");
    (code, verifier)
}

async fn exchange(app: Router, code: &str, verifier: &str) -> axum::response::Response {
    post_form(
        app,
        "/token",
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", REDIRECT_URI),
            ("client_id", CLIENT_ID),
            ("code_verifier", verifier),
        ],
    )
    .await
}

/// Log in through the full code flow and return `(access, refresh)`.
async fn login(app: Router, state: &server::AppState, name: &str) -> (String, String) {
    let (code, verifier) = authorize(app.clone(), state, name).await;
    let resp = exchange(app, &code, &verifier).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp.into_body()).await;
    (
        body["access_token"].as_str().unwrap().to_string(),
        body["refresh_token"].as_str().unwrap().to_string(),
    )
}

async fn me_status(app: Router, access: &str) -> StatusCode {
    request_with_bearer(app, Method::GET, "/v1/auth/me", None, Some(access))
        .await
        .status()
}

async fn refresh(
    app: Router,
    refresh_token: &str,
    client_id: Option<&str>,
) -> (StatusCode, String) {
    let mut pairs = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ];
    if let Some(client_id) = client_id {
        pairs.push(("client_id", client_id));
    }
    let resp = post_form(app, "/token", &pairs).await;
    let status = resp.status();
    let body = json_body(resp.into_body()).await;
    (
        status,
        body["error"].as_str().unwrap_or_default().to_string(),
    )
}

#[tokio::test]
async fn refresh_without_client_id_is_invalid_request_and_spends_nothing() {
    let (_dir, state, app) = make_enforced_app().await;
    let (_access, refresh_token) = login(app.clone(), &state, "binding-missing").await;

    let (status, error) = refresh(app.clone(), &refresh_token, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error, "invalid_request");

    let (status, _) = refresh(app, &refresh_token, Some(CLIENT_ID)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a refresh refused for a missing client_id must leave the token usable"
    );
}

#[tokio::test]
async fn refresh_as_another_client_is_invalid_grant_and_session_survives() {
    let (_dir, state, app) = make_enforced_app().await;
    let (access, refresh_token) = login(app.clone(), &state, "binding-mismatch").await;

    for other in ["someone-else", "another-unregistered-client"] {
        let (status, error) = refresh(app.clone(), &refresh_token, Some(other)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error, "invalid_grant");
    }

    assert_eq!(
        me_status(app.clone(), &access).await,
        StatusCode::OK,
        "a client mismatch must not revoke the session"
    );
    let (status, _) = refresh(app, &refresh_token, Some(CLIENT_ID)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn replayed_code_is_invalid_grant_and_revokes_the_session_it_minted() {
    let (_dir, state, app) = make_enforced_app().await;
    let (code, verifier) = authorize(app.clone(), &state, "replay-victim").await;
    let first = exchange(app.clone(), &code, &verifier).await;
    assert_eq!(first.status(), StatusCode::OK);
    let body = json_body(first.into_body()).await;
    let access = body["access_token"].as_str().unwrap().to_string();
    let refresh_token = body["refresh_token"].as_str().unwrap().to_string();
    assert_eq!(me_status(app.clone(), &access).await, StatusCode::OK);

    let replay = exchange(app.clone(), &code, &verifier).await;
    assert_eq!(replay.status(), StatusCode::BAD_REQUEST);
    let replay_body = json_body(replay.into_body()).await;
    assert_eq!(replay_body["error"], "invalid_grant");

    assert_eq!(
        me_status(app.clone(), &access).await,
        StatusCode::UNAUTHORIZED,
        "a replayed code must revoke the access token minted from it"
    );
    let (status, error) = refresh(app, &refresh_token, Some(CLIENT_ID)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error, "invalid_grant");
}
