//! Integration tests for how `POST /token` ties a session to the
//! authorization that created it: refresh rotation and reuse detection, the
//! refresh grant's client binding (`client_id` required, and only the client
//! that obtained the session may refresh it), and the revocation of a
//! session whose authorization code is replayed. Driven through the full
//! `build_router` router, auth layer included.

mod common;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use localdb_core::auth::{AuthCodeRow, AuthStore as _, Role};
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
    exchange_as(app, code, verifier, CLIENT_ID).await
}

async fn exchange_as(
    app: Router,
    code: &str,
    verifier: &str,
    client_id: &str,
) -> axum::response::Response {
    post_form(
        app,
        "/token",
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", REDIRECT_URI),
            ("client_id", client_id),
            ("code_verifier", verifier),
        ],
    )
    .await
}

async fn error_of(resp: axum::response::Response) -> (StatusCode, String) {
    let status = resp.status();
    let body = json_body(resp.into_body()).await;
    (
        status,
        body["error"].as_str().unwrap_or_default().to_string(),
    )
}

/// Status, headers (the volatile `date` excepted, sorted) and body bytes
/// of `resp`, for comparing two responses whole.
async fn response_parts(
    resp: axum::response::Response,
) -> (StatusCode, Vec<(String, Vec<u8>)>, axum::body::Bytes) {
    let status = resp.status();
    let mut headers: Vec<_> = resp
        .headers()
        .iter()
        .filter(|(name, _)| *name != "date")
        .map(|(name, value)| (name.as_str().to_string(), value.as_bytes().to_vec()))
        .collect();
    headers.sort();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("response body should be readable");
    (status, headers, body)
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
    error_of(post_form(app, "/token", &pairs).await).await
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

#[tokio::test]
async fn refresh_grant_rotates_and_reuse_revokes_family() {
    let (_dir, state, app) = make_enforced_app().await;
    let user = state
        .auth()
        .create_user("frank", Role::Admin)
        .await
        .unwrap();
    let issued = state
        .auth()
        .issue_refresh_token(&user.id, CLIENT_ID)
        .await
        .unwrap();

    let resp = post_form(
        app.clone(),
        "/token",
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", issued.secret.as_str()),
            ("client_id", CLIENT_ID),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp.into_body()).await;
    let new_refresh = body["refresh_token"].as_str().unwrap().to_string();
    assert!(
        new_refresh != issued.secret,
        "rotation must hand back a new refresh token"
    );

    // Reuse of the OLD (rotated-away) refresh secret is theft — must fail
    // and burn the whole family, including the freshly rotated replacement.
    let reuse = post_form(
        app.clone(),
        "/token",
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", issued.secret.as_str()),
            ("client_id", CLIENT_ID),
        ],
    )
    .await;
    assert_eq!(reuse.status(), StatusCode::BAD_REQUEST);

    let new_attempt = post_form(
        app,
        "/token",
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &new_refresh),
            ("client_id", CLIENT_ID),
        ],
    )
    .await;
    assert_eq!(
        new_attempt.status(),
        StatusCode::BAD_REQUEST,
        "reuse detection must revoke the whole family, including the newer replacement"
    );
}

/// Reuse of a superseded refresh token is theft whichever client presents
/// it: the reuse check runs before the client binding, so naming another
/// client — registered or not — still revokes the session.
#[tokio::test]
async fn superseded_refresh_token_presented_by_another_client_still_revokes_the_session() {
    let (_dir, state, app) = make_enforced_app().await;
    let (_access, superseded) = login(app.clone(), &state, "binding-superseded").await;
    let resp = post_form(
        app.clone(),
        "/token",
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", superseded.as_str()),
            ("client_id", CLIENT_ID),
        ],
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp.into_body()).await;
    let access = body["access_token"].as_str().unwrap().to_string();
    let current = body["refresh_token"].as_str().unwrap().to_string();

    let (status, error) = refresh(app.clone(), &superseded, Some("some-other-client")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error, "invalid_grant");

    assert_eq!(
        me_status(app.clone(), &access).await,
        StatusCode::UNAUTHORIZED,
        "reuse under another client must revoke the session"
    );
    let (status, _) = refresh(app, &current, Some(CLIENT_ID)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// An explicitly empty `client_id` is a missing one (RFC 6749 §3.2): the
/// refresh grant answers `invalid_request` and spends nothing.
#[tokio::test]
async fn refresh_with_an_empty_client_id_is_invalid_request_and_spends_nothing() {
    let (_dir, state, app) = make_enforced_app().await;
    let (_access, refresh_token) = login(app.clone(), &state, "binding-empty").await;

    let (status, error) = refresh(app.clone(), &refresh_token, Some("")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error, "invalid_request");

    let (status, _) = refresh(app, &refresh_token, Some(CLIENT_ID)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a refresh refused for an empty client_id must leave the token usable"
    );
}

/// The authorization-code grant treats an empty parameter as a missing
/// one too: `invalid_request`, and the code stays redeemable.
#[tokio::test]
async fn code_exchange_with_an_empty_parameter_is_invalid_request_and_spends_nothing() {
    let (_dir, state, app) = make_enforced_app().await;
    let (code, verifier) = authorize(app.clone(), &state, "exchange-empty").await;

    let (status, error) = error_of(exchange_as(app.clone(), &code, &verifier, "").await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error, "invalid_request");

    let (status, error) = error_of(exchange(app.clone(), &code, "").await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error, "invalid_request");

    assert_eq!(
        exchange(app, &code, &verifier).await.status(),
        StatusCode::OK
    );
}

/// A replay naming an unregistered client is still a replay: `client_id`
/// is public, so an unknown one must not route around the sweep. The
/// session minted from the code is revoked, yet the answer is the same
/// `invalid_client` any unknown client gets, so it does not reveal that
/// the code was redeemed.
#[tokio::test]
async fn replayed_code_naming_an_unknown_client_is_invalid_client_and_revokes_the_session() {
    let (_dir, state, app) = make_enforced_app().await;
    let (code, verifier) = authorize(app.clone(), &state, "replay-unknown-client").await;
    let first = exchange(app.clone(), &code, &verifier).await;
    assert_eq!(first.status(), StatusCode::OK);
    let body = json_body(first.into_body()).await;
    let access = body["access_token"].as_str().unwrap().to_string();
    let refresh_token = body["refresh_token"].as_str().unwrap().to_string();

    let (status, error) =
        error_of(exchange_as(app.clone(), &code, &verifier, "never-registered").await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error, "invalid_client");

    assert_eq!(
        me_status(app.clone(), &access).await,
        StatusCode::UNAUTHORIZED,
        "a replay naming an unknown client must revoke the session minted from the code"
    );
    let (status, _) = refresh(app, &refresh_token, Some(CLIENT_ID)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// A consumed code that has since expired is a stale credential, not a
/// leak: presented by an unknown client it is the same `invalid_client`,
/// and the session it was redeemed into survives.
#[tokio::test]
async fn expired_consumed_code_naming_an_unknown_client_is_invalid_client_without_sweep() {
    let (_dir, state, app) = make_enforced_app().await;
    let user = state
        .auth()
        .create_user("unknown-client-expired", Role::Admin)
        .await
        .unwrap();
    let (access, _refresh) = state
        .auth()
        .issue_session(&user.id, CLIENT_ID, None)
        .await
        .unwrap();
    let (verifier, challenge) = localdb_core::auth::generate_pkce_pair();
    let minted = localdb_core::auth::mint_secret();
    state
        .auth_store()
        .create_auth_code(&AuthCodeRow {
            id: "unknown-client-expired-code".to_string(),
            client_id: CLIENT_ID.to_string(),
            user_id: user.id.clone(),
            code_hash: minted.hash.clone(),
            code_challenge: challenge,
            code_challenge_method: "S256".to_string(),
            redirect_uri: REDIRECT_URI.to_string(),
            expires_at: localdb_core::auth::rfc3339_from_now(-60),
            consumed_at: Some(localdb_core::auth::rfc3339_from_now(-120)),
            created_at: localdb_core::auth::rfc3339_from_now(-180),
            minted_by_family: None,
            issued_family_id: access.row.family_id.clone(),
        })
        .await
        .unwrap();

    let (status, error) =
        error_of(exchange_as(app.clone(), &minted.secret, &verifier, "never-registered").await)
            .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error, "invalid_client");

    assert_eq!(
        me_status(app, &access.secret).await,
        StatusCode::OK,
        "an expired code's replay must not revoke the session it was redeemed into"
    );
}

/// An unknown client presenting a code that was never redeemed is plain
/// `invalid_client`, and the code stays redeemable by its own client.
#[tokio::test]
async fn unknown_client_with_an_unredeemed_code_is_invalid_client_and_spends_nothing() {
    let (_dir, state, app) = make_enforced_app().await;
    let (code, verifier) = authorize(app.clone(), &state, "unknown-client-fresh").await;

    let (status, error) =
        error_of(exchange_as(app.clone(), &code, &verifier, "never-registered").await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error, "invalid_client");

    assert_eq!(
        exchange(app, &code, &verifier).await.status(),
        StatusCode::OK
    );
}

/// A replay whose sweep fails inside the store is still the fixed
/// `invalid_client`: only a consumed code reaches the sweep's write, so a
/// distinct answer for its failure would tell an unknown client that the
/// code was redeemed.
#[tokio::test]
async fn unknown_client_replay_whose_sweep_fails_is_still_invalid_client() {
    let (dir, state, app) = make_enforced_app().await;
    let (code, verifier) = authorize(app.clone(), &state, "unknown-client-sweep-fails").await;
    assert_eq!(
        exchange(app.clone(), &code, &verifier).await.status(),
        StatusCode::OK
    );
    let conn = libsql::Builder::new_local(dir.path().join("localdb.db"))
        .build()
        .await
        .unwrap()
        .connect()
        .unwrap();
    conn.execute(
        "CREATE TRIGGER fail_compromise BEFORE INSERT ON auth_compromised_families \
         BEGIN SELECT RAISE(FAIL, 'simulated store failure'); END",
        (),
    )
    .await
    .unwrap();

    let ordinary = response_parts(
        exchange_as(
            app.clone(),
            &localdb_core::auth::mint_secret().secret,
            &verifier,
            "never-registered",
        )
        .await,
    )
    .await;
    assert_eq!(ordinary.0, StatusCode::UNAUTHORIZED);
    let ordinary_body: serde_json::Value =
        serde_json::from_slice(&ordinary.2).expect("the refusal body must be JSON");
    assert_eq!(ordinary_body["error"], "invalid_client");
    let replay = response_parts(exchange_as(app, &code, &verifier, "never-registered").await).await;
    assert!(
        replay.0 == ordinary.0,
        "the failed sweep's status must match an ordinary unknown-client refusal"
    );
    assert!(
        replay.1 == ordinary.1,
        "the failed sweep's headers must match an ordinary unknown-client refusal"
    );
    assert!(
        replay.2 == ordinary.2,
        "the failed sweep's body must match an ordinary unknown-client refusal"
    );
}
