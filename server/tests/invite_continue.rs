//! A closed-invite join started by a third-party OAuth client
//! (specs/05-surfaces.md §3.1.1): the waiting page shows the approved key
//! once, and only the user's own "Continue sign-in" resumes the original
//! authorization. A client evicted under the registration cap or pruned as
//! unused while approval was pending gets a page telling the user to sign in
//! again with the saved key, never a redirect; a fresh sign-in with that key
//! then succeeds.

mod common;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use localdb_core::auth::{AuthStore as _, InviteMode, OAuthClientRow, Role};
use localdb_core::config::schema::AbuseLimitsConfig;
use serde_json::{json, Value};
use server::{AppState, AuthMode};
use tower::ServiceExt;

use common::{json_body, make_app_with_mode_and_abuse_limits, request, request_with_bearer};

const REQUESTER: &str = "harness-user";

fn limits(max_dynamic_clients: u64) -> AbuseLimitsConfig {
    AbuseLimitsConfig {
        enable: true,
        max_dynamic_clients,
        unused_client_ttl_secs: 86400,
        requests_per_second: 1000,
        burst: 1000,
        trusted_proxies: Vec::new(),
    }
}

async fn app(max_dynamic_clients: u64) -> (tempfile::TempDir, AppState, Router) {
    make_app_with_mode_and_abuse_limits(AuthMode::Enforced, limits(max_dynamic_clients)).await
}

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

async fn body_string(body: Body) -> String {
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// Register a dynamic client (`POST /register`) for `redirect_uri`.
async fn register(app: Router, redirect_uri: &str) -> String {
    let resp = request(
        app,
        Method::POST,
        "/register",
        Some(json!({ "redirect_uris": [redirect_uri] })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    json_body(resp.into_body()).await["client_id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// One client's sign-in attempt: its registration and its PKCE pair.
struct Attempt {
    client_id: String,
    redirect_uri: String,
    verifier: String,
    challenge: String,
}

impl Attempt {
    async fn register(app: Router, port: u16) -> Self {
        let redirect_uri = format!("http://127.0.0.1:{port}/callback");
        let client_id = register(app, &redirect_uri).await;
        let (verifier, challenge) = localdb_core::auth::generate_pkce_pair();
        Self {
            client_id,
            redirect_uri,
            verifier,
            challenge,
        }
    }

    fn oauth_params(&self) -> Vec<(&'static str, &str)> {
        vec![
            ("response_type", "code"),
            ("client_id", &self.client_id),
            ("redirect_uri", &self.redirect_uri),
            ("state", "xyz"),
            ("code_challenge", &self.challenge),
            ("code_challenge_method", "S256"),
        ]
    }
}

/// The value of attribute `attr` in `html`.
fn attr(html: &str, attr: &str) -> String {
    html.split(&format!("{attr}=\""))
        .nth(1)
        .and_then(|s| s.split('"').next())
        .unwrap_or_else(|| panic!("attribute {attr} must be present"))
        .to_string()
}

/// The `name`/`value` pairs of every hidden input in `html`, in order.
fn hidden_fields(html: &str) -> Vec<(String, String)> {
    html.split("<input type=\"hidden\" ")
        .skip(1)
        .map(|tag| {
            let tag = tag.split('>').next().unwrap();
            (attr(tag, "name"), attr(tag, "value").replace("&amp;", "&"))
        })
        .collect()
}

/// A closed-invite join waiting for approval: the served waiting page and
/// the request it polls.
struct Pending {
    html: String,
    request_id: String,
    request_secret: String,
}

/// Start a closed-invite join through `attempt`'s consent page.
async fn start_closed_join(app: Router, state: &AppState, attempt: &Attempt) -> Pending {
    let admin = state
        .auth()
        .create_user("admin", Role::Admin)
        .await
        .unwrap();
    let invite = state
        .auth()
        .create_invite(InviteMode::Closed, &[], 1, None, &admin.id)
        .await
        .unwrap();
    let mut pairs = attempt.oauth_params();
    pairs.push(("invite", &invite.secret));
    pairs.push(("requested_name", REQUESTER));
    let resp = post_form(app, "/authorize", &pairs).await;
    assert_eq!(resp.status(), StatusCode::OK, "a closed invite must wait");
    let html = body_string(resp.into_body()).await;
    Pending {
        request_id: attr(&html, "data-request-id"),
        request_secret: attr(&html, "data-request-secret"),
        html,
    }
}

async fn poll(app: Router, request_id: &str, secret: &str) -> (StatusCode, Value) {
    let resp = request(
        app,
        Method::POST,
        &format!("/v1/invites/requests/{request_id}/poll"),
        Some(json!({ "secret": secret })),
    )
    .await;
    let status = resp.status();
    (status, json_body(resp.into_body()).await)
}

/// Approve the request and collect its key, as the waiting page does.
async fn approve_and_collect(app: Router, state: &AppState, pending: &Pending) -> String {
    state
        .auth()
        .approve_request(&pending.request_id)
        .await
        .unwrap();
    let (status, body) = poll(app, &pending.request_id, &pending.request_secret).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "approved");
    body["api_key"]
        .as_str()
        .expect("the first collection carries the key")
        .to_string()
}

/// Submit the waiting page's hidden form with `key`, as its "Continue
/// sign-in" button does.
async fn continue_sign_in(app: Router, pending: &Pending, key: &str) -> axum::response::Response {
    let mut fields = hidden_fields(&pending.html);
    fields.push(("credential".to_string(), key.to_string()));
    let pairs: Vec<(&str, &str)> = fields
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    post_form(app, "/authorize", &pairs).await
}

/// Assert `resp` redirects to `attempt`'s registered URI with a code, and
/// redeem that code; returns the access token.
async fn redeem_redirect(app: Router, attempt: &Attempt, resp: axum::response::Response) -> String {
    assert_eq!(resp.status(), StatusCode::SEE_OTHER, "expected a redirect");
    let location = resp.headers()["location"].to_str().unwrap().to_string();
    let (target, query) = location.split_once('?').unwrap();
    assert!(
        target == attempt.redirect_uri,
        "the redirect must go to the client's registered URI"
    );
    let code = url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.into_owned())
        .expect("the redirect carries a code");
    let token = post_form(
        app,
        "/token",
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &attempt.redirect_uri),
            ("client_id", &attempt.client_id),
            ("code_verifier", &attempt.verifier),
        ],
    )
    .await;
    assert_eq!(token.status(), StatusCode::OK, "the code must redeem");
    json_body(token.into_body()).await["access_token"]
        .as_str()
        .unwrap()
        .to_string()
}

/// A fresh sign-in, as the app starts after its first one expired: a new
/// consent-page submission with the saved key.
async fn fresh_sign_in(app: Router, attempt: &Attempt, key: &str) -> String {
    let mut pairs = attempt.oauth_params();
    pairs.push(("credential", key));
    let resp = post_form(app.clone(), "/authorize", &pairs).await;
    redeem_redirect(app, attempt, resp).await
}

async fn assert_signed_in_as_requester(app: Router, access_token: &str) {
    let resp = request_with_bearer(app, Method::GET, "/v1/auth/me", None, Some(access_token)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(json_body(resp.into_body()).await["name"], REQUESTER);
}

/// The friendly page for an expired client: HTML telling the user to sign
/// in again with the saved key, never a redirect or the bare OAuth code.
async fn assert_expired_client_page(resp: axum::response::Response) {
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(
        resp.headers().get("location").is_none(),
        "an unknown client is never redirected to"
    );
    let html = body_string(resp.into_body()).await;
    assert!(html.contains("Start sign-in again in your app"));
    assert!(html.contains("paste the API key you saved"));
    assert!(!html.contains("unauthorized_client"));
}

#[tokio::test]
async fn approval_shows_the_key_once_and_a_second_collect_discloses_nothing() {
    let (_dir, state, app) = app(1000).await;
    let attempt = Attempt::register(app.clone(), 40001).await;
    let pending = start_closed_join(app.clone(), &state, &attempt).await;

    let key = approve_and_collect(app.clone(), &state, &pending).await;
    assert!(key.starts_with("ldb_"));

    let (status, body) = poll(app, &pending.request_id, &pending.request_secret).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "collected");
    assert!(
        body.get("api_key").is_none(),
        "the key is disclosed only once"
    );
    assert!(
        !body.to_string().contains(&key),
        "the key is disclosed only once"
    );
}

#[tokio::test]
async fn continue_with_a_surviving_client_issues_a_code() {
    let (_dir, state, app) = app(1000).await;
    let attempt = Attempt::register(app.clone(), 40002).await;
    let pending = start_closed_join(app.clone(), &state, &attempt).await;
    let key = approve_and_collect(app.clone(), &state, &pending).await;

    let resp = continue_sign_in(app.clone(), &pending, &key).await;
    let access_token = redeem_redirect(app.clone(), &attempt, resp).await;
    assert_signed_in_as_requester(app, &access_token).await;
}

#[tokio::test]
async fn a_client_evicted_by_the_cap_while_pending_gets_the_expired_page() {
    let (_dir, state, app) = app(1).await;
    let attempt = Attempt::register(app.clone(), 40003).await;
    let pending = start_closed_join(app.clone(), &state, &attempt).await;

    // Another registration under a cap of one evicts the waiting client,
    // which has had no authorization code issued yet.
    let _other = Attempt::register(app.clone(), 40004).await;
    assert!(!state
        .auth()
        .is_known_client(&attempt.client_id)
        .await
        .unwrap());

    let key = approve_and_collect(app.clone(), &state, &pending).await;
    assert_expired_client_page(continue_sign_in(app.clone(), &pending, &key).await).await;

    // The app signs in again (registering afresh, which evicts `_other`)
    // and the saved key completes it.
    let fresh = Attempt::register(app.clone(), 40005).await;
    let access_token = fresh_sign_in(app.clone(), &fresh, &key).await;
    assert_signed_in_as_requester(app, &access_token).await;
}

#[tokio::test]
async fn a_client_pruned_as_unused_while_pending_gets_the_expired_page() {
    let (_dir, state, app) = app(1000).await;
    // A client registered longer than `unused_client_ttl_secs` ago.
    let (verifier, challenge) = localdb_core::auth::generate_pkce_pair();
    let attempt = Attempt {
        client_id: "long-waiting-client".to_string(),
        redirect_uri: "http://127.0.0.1:40006/callback".to_string(),
        verifier,
        challenge,
    };
    state
        .auth_store()
        .create_oauth_client(&OAuthClientRow {
            id: attempt.client_id.clone(),
            client_name: None,
            redirect_uris: vec![attempt.redirect_uri.clone()],
            created_at: "2000-01-01T00:00:00Z".to_string(),
        })
        .await
        .unwrap();
    let pending = start_closed_join(app.clone(), &state, &attempt).await;

    // Any later registration prunes it: it is past the TTL and unused.
    let fresh = Attempt::register(app.clone(), 40007).await;
    assert!(!state
        .auth()
        .is_known_client(&attempt.client_id)
        .await
        .unwrap());

    let key = approve_and_collect(app.clone(), &state, &pending).await;
    assert_expired_client_page(continue_sign_in(app.clone(), &pending, &key).await).await;

    let access_token = fresh_sign_in(app.clone(), &fresh, &key).await;
    assert_signed_in_as_requester(app, &access_token).await;
}

#[tokio::test]
async fn a_client_evicted_between_collection_and_continue_gets_the_expired_page() {
    let (_dir, state, app) = app(1).await;
    let attempt = Attempt::register(app.clone(), 40008).await;
    let pending = start_closed_join(app.clone(), &state, &attempt).await;
    let key = approve_and_collect(app.clone(), &state, &pending).await;

    // Evicted after the key was shown, before the user pressed Continue.
    let fresh = Attempt::register(app.clone(), 40009).await;
    assert!(!state
        .auth()
        .is_known_client(&attempt.client_id)
        .await
        .unwrap());

    assert_expired_client_page(continue_sign_in(app.clone(), &pending, &key).await).await;
    let access_token = fresh_sign_in(app.clone(), &fresh, &key).await;
    assert_signed_in_as_requester(app, &access_token).await;
}

#[tokio::test]
async fn a_wrong_request_secret_discloses_nothing() {
    let (_dir, state, app) = app(1000).await;
    let attempt = Attempt::register(app.clone(), 40010).await;
    let pending = start_closed_join(app.clone(), &state, &attempt).await;
    state
        .auth()
        .approve_request(&pending.request_id)
        .await
        .unwrap();

    let (status, body) = poll(app.clone(), &pending.request_id, "ldb_wrong-secret").await;
    assert!(!status.is_success(), "a wrong secret must be refused");
    assert!(
        body.get("api_key").is_none(),
        "a wrong secret discloses no key"
    );
    assert!(
        body.get("state").is_none(),
        "a wrong secret discloses no state"
    );

    // The refused poll consumed nothing: the right secret still collects.
    let key = approve_and_collect_after_approval(app, &pending).await;
    assert!(key.starts_with("ldb_"));
}

async fn approve_and_collect_after_approval(app: Router, pending: &Pending) -> String {
    let (status, body) = poll(app, &pending.request_id, &pending.request_secret).await;
    assert_eq!(status, StatusCode::OK);
    body["api_key"]
        .as_str()
        .expect("the right secret still collects the key")
        .to_string()
}

/// The app's loopback listener and PKCE verifier are gone by the time the
/// request is approved: Continue's redirect reaches nobody and its code is
/// never redeemed. The app's next sign-in, with the saved key pasted on the
/// consent page, succeeds.
#[tokio::test]
async fn after_the_harness_listener_died_a_fresh_sign_in_with_the_saved_key_succeeds() {
    let (_dir, state, app) = app(1000).await;
    let attempt = Attempt::register(app.clone(), 40011).await;
    let pending = start_closed_join(app.clone(), &state, &attempt).await;
    let key = approve_and_collect(app.clone(), &state, &pending).await;

    let resp = continue_sign_in(app.clone(), &pending, &key).await;
    assert_eq!(
        resp.status(),
        StatusCode::SEE_OTHER,
        "the redirect is issued, but nothing listens for it"
    );

    let restarted = Attempt::register(app.clone(), 40012).await;
    let access_token = fresh_sign_in(app.clone(), &restarted, &key).await;
    assert_signed_in_as_requester(app, &access_token).await;
}

#[tokio::test]
async fn an_unknown_client_without_the_continue_marker_is_still_unauthorized_client() {
    let (_dir, state, app) = app(1000).await;
    let user = state
        .auth()
        .create_user("someone", Role::Member)
        .await
        .unwrap();
    let key = state.auth().issue_api_key(&user.id).await.unwrap().secret;
    let (_, challenge) = localdb_core::auth::generate_pkce_pair();
    let mut pairs = vec![
        ("response_type", "code"),
        ("client_id", "never-registered"),
        ("redirect_uri", "http://127.0.0.1:40013/callback"),
        ("state", "xyz"),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("credential", key.as_str()),
    ];

    let resp = post_form(app.clone(), "/authorize", &pairs).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(resp.headers().get("location").is_none());
    let html = body_string(resp.into_body()).await;
    assert!(html.contains("unauthorized_client"));
    assert!(!html.contains("Start sign-in again"));

    pairs.push(("invite_continue", "1"));
    assert_expired_client_page(post_form(app, "/authorize", &pairs).await).await;
}

#[tokio::test]
async fn the_oauth_waiting_page_never_submits_by_itself() {
    let (_dir, state, app) = app(1000).await;
    let attempt = Attempt::register(app.clone(), 40014).await;
    let html = start_closed_join(app, &state, &attempt).await.html;

    assert!(html.contains(r#"data-on-approve="submit""#));
    // The authorization form is submitted only by the Continue button,
    // which starts disabled behind the "I've saved this key" checkbox.
    assert!(html.contains(r#"<form hidden id="authorize-form" method="post""#));
    assert!(html.contains(r#"<button id="continue" type="submit" form="authorize-form" disabled>"#));
    assert!(html.contains(r#"<input type="checkbox" id="saved-key">"#));
    assert!(html.contains("I've saved this key"));
    assert!(html.contains(r#"<button id="copy-key" type="button">Copy</button>"#));
    assert!(html.contains("paste the key on the consent page"));
    assert!(
        hidden_fields(&html)
            .iter()
            .any(|(name, value)| name == "invite_continue" && value == "1"),
        "the form carries the continue marker"
    );
    for auto_submit in [".submit(", "requestSubmit", "dispatchEvent", ".click("] {
        assert!(
            !html.contains(auto_submit),
            "the waiting page must not submit by itself ({auto_submit})"
        );
    }
    // Polling backs off on a 429 and never runs faster than every 3 s.
    assert!(html.contains("const POLL_INTERVAL_MS = 3000;"));
    assert!(html.contains("response.status === 429"));
    assert!(html.contains("Retry-After"));
}
