use super::token::internal_token_error;
use super::*;
use localdb_core::auth::{AuthService, FakeAuthStore, RegistrationPolicy};
use std::sync::Arc;

/// A permissive policy for tests that aren't exercising the registration
/// cap/TTL behavior themselves.
fn test_registration_policy() -> RegistrationPolicy {
    RegistrationPolicy::Limited {
        max_dynamic_clients: 1000,
        unused_client_ttl_secs: 86400,
    }
}

/// A fresh in-memory `AuthService` — recognizes the built-in
/// `localdb-cli` client purely (no DB row needed) plus whatever
/// callers register on it, mirroring `core::auth::service`'s own test
/// helper.
fn fake_auth() -> AuthService<FakeAuthStore> {
    AuthService::new(Arc::new(FakeAuthStore::new()))
}

/// Like [`fake_auth`], but also hands back the underlying `FakeAuthStore` so
/// a test can poison it (e.g. `poison_next_find_oauth_client`) — `AuthService`
/// itself keeps no accessor to its store, so the test must retain its own
/// `Arc` clone from before the service is built.
fn fake_auth_with_store() -> (AuthService<FakeAuthStore>, Arc<FakeAuthStore>) {
    let store = Arc::new(FakeAuthStore::new());
    (AuthService::new(store.clone()), store)
}

// -----------------------------------------------------------------
// Internal-class token-issuance/rotation failures must map
// to 500, not 400 `server_error`/`invalid_grant`. `AuthService`'s
// `FakeAuthStore` has no seam to make `issue_access_token`/
// `issue_refresh_token`/`rotate_refresh_token` return a store-layer
// error (its only poison hook, `poison_next_revoke`, makes
// `revoke_token` report a lost race — which `rotate_refresh_token`
// already turns into `Error::Unauthorized`, not an internal error), so
// this test covers the classification directly at the
// classification-helper level rather than end-to-end through a real
// store fault.
// -----------------------------------------------------------------

#[test]
fn internal_class_errors_are_classified_internal() {
    let internal_errors = [
        CoreError::Internal {
            message: "bug".into(),
            correlation_id: "x".into(),
        },
        CoreError::RuntimeStateLocked,
        CoreError::DaemonRunning,
        CoreError::IndexInProgress,
        CoreError::DaemonUnreachable,
        CoreError::ProviderUnavailable {
            message: "down".into(),
        },
        CoreError::ModelMissing {
            message: "missing".into(),
        },
    ];
    for err in internal_errors {
        assert!(
            crate::auth::is_internal_class_error(&err),
            "{err:?} should be classified internal"
        );
    }
}

#[test]
fn client_input_errors_are_not_classified_internal() {
    let client_errors = [
        CoreError::Unauthorized {
            message: "bad token".into(),
        },
        CoreError::InvalidRequest {
            message: "bad request".into(),
        },
        CoreError::Forbidden {
            message: "no access".into(),
        },
        CoreError::StoreNotFound { id: "x".into() },
    ];
    for err in client_errors {
        assert!(
            !crate::auth::is_internal_class_error(&err),
            "{err:?} should not be classified internal"
        );
    }
}

async fn response_body_json(resp: Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn token_error_for_failure_maps_internal_class_to_500_generic_body() {
    let err = CoreError::Internal {
        message: "raw sql error: table auth_tokens has no column named oops".into(),
        correlation_id: "abc123".into(),
    };
    let resp = token_error_for_failure(
        err,
        "the refresh token is invalid, expired, or already used",
    );
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = response_body_json(resp).await;
    assert_eq!(body["error"], "server_error");
    let description = body["error_description"].as_str().unwrap();
    assert!(
        !description.contains("auth_tokens") && !description.contains("abc123"),
        "internal error detail must not leak into the response: {description}"
    );
}

#[tokio::test]
async fn token_error_for_failure_keeps_client_class_at_400_invalid_grant() {
    let err = CoreError::Unauthorized {
        message: "refresh token has expired".to_string(),
    };
    let resp = token_error_for_failure(
        err,
        "the refresh token is invalid, expired, or already used",
    );
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = response_body_json(resp).await;
    assert_eq!(body["error"], "invalid_grant");
    assert_eq!(
        body["error_description"],
        "the refresh token is invalid, expired, or already used"
    );
}

// -----------------------------------------------------------------
// `handle_auth_code_grant`'s `redeem_auth_code` failure arm
// must classify the error the same way the issuance/refresh paths do
// (via `token_error_for_failure`), not collapse every failure to `400
// invalid_grant` unconditionally. `FakeAuthStore` has no seam to make
// `redeem_auth_code` itself return a store-layer error (its `auth_codes`
// vec has no poison hook), so this test pins the classification at this
// call site's exact description text rather than driving a real
// internal fault end-to-end through the HTTP route.
// -----------------------------------------------------------------

const AUTH_CODE_GRANT_FAILURE_DESCRIPTION: &str =
    "the authorization code is invalid, expired, already used, or does not match \
         this client/redirect_uri/code_verifier";

#[tokio::test]
async fn auth_code_grant_failure_maps_internal_class_error_to_500() {
    let err = CoreError::Internal {
        message: "raw sql error: database is locked".into(),
        correlation_id: "corr-1".into(),
    };
    let resp = token_error_for_failure(err, AUTH_CODE_GRANT_FAILURE_DESCRIPTION);
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = response_body_json(resp).await;
    assert_eq!(body["error"], "server_error");
    let description = body["error_description"].as_str().unwrap();
    assert!(
        !description.contains("database is locked") && !description.contains("corr-1"),
        "internal error detail must not leak into the response: {description}"
    );
}

#[tokio::test]
async fn auth_code_grant_failure_keeps_genuine_bad_code_at_400_invalid_grant() {
    let err = CoreError::Unauthorized {
        message: "authorization code already used".to_string(),
    };
    let resp = token_error_for_failure(err, AUTH_CODE_GRANT_FAILURE_DESCRIPTION);
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = response_body_json(resp).await;
    assert_eq!(body["error"], "invalid_grant");
    assert_eq!(
        body["error_description"],
        AUTH_CODE_GRANT_FAILURE_DESCRIPTION
    );
}

// -----------------------------------------------------------------
// Infrastructure errors reported as bad clients: an internal-class store
// failure behind `is_known_client`/`validate_client_redirect_uri` must
// become a generic `server_error`, never `unauthorized_client`/
// `invalid_request` (which would tell a client to stop retrying a merely
// transient fault, or an attacker that their guessed client_id is "merely
// unknown" rather than that the server tripped over itself).
// -----------------------------------------------------------------

#[test]
fn known_or_server_error_passes_through_ok_values() {
    assert!(known_or_server_error(Ok(true)).unwrap());
    assert!(!known_or_server_error(Ok(false)).unwrap());
}

#[test]
fn known_or_server_error_treats_internal_class_errors_as_server_error() {
    let err = known_or_server_error(Err(CoreError::Internal {
        message: "raw sql error: database is locked".into(),
        correlation_id: "corr-2".into(),
    }))
    .unwrap_err();
    assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(err.code, "server_error");
    assert_eq!(err.description, "internal error");
}

#[test]
fn known_or_server_error_treats_client_errors_as_unknown() {
    assert!(!known_or_server_error(Err(CoreError::StoreNotFound { id: "x".into() })).unwrap());
}

/// End-to-end through `validate_authorize_params`: a real store failure
/// behind `is_known_client` (simulated via `FakeAuthStore::
/// poison_next_find_oauth_client`) must surface as `server_error`/500, not
/// `unauthorized_client`/400.
#[tokio::test]
async fn validate_authorize_params_maps_is_known_client_store_error_to_server_error() {
    let (auth, store) = fake_auth_with_store();
    store.poison_next_find_oauth_client().await;
    let err = validate_authorize_params(
        &auth,
        Some("code"),
        Some("some-registered-client-id"),
        Some("http://127.0.0.1:1/callback"),
        None,
        Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"),
        Some("S256"),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(err.code, "server_error");
}

/// `oauth_error_page` must actually render the error's own status, not a
/// hardcoded 400 — regression guard for `server_error`'s 500.
#[test]
fn oauth_error_page_uses_the_error_s_own_status() {
    let resp = oauth_error_page(OAuthError::server_error());
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

/// Mirrors `register.rs`'s `internal_register_error_is_a_generic_500_with_no_leaked_detail`:
/// `/token`'s own generic-error body for an internal-class `is_known_client`
/// failure (`handle_auth_code_grant`) carries no storage detail.
#[tokio::test]
async fn internal_token_error_is_a_generic_500_with_no_leaked_detail() {
    let resp = internal_token_error();
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = response_body_json(resp).await;
    assert_eq!(body["error"], "server_error");
    assert_eq!(body["error_description"], "internal error");
}

#[test]
fn escape_html_neutralizes_script_tags() {
    let escaped = escape_html("<script>alert(1)</script>");
    assert!(!escaped.contains("<script>"));
    assert!(escaped.contains("&lt;script&gt;"));
}

#[tokio::test]
async fn validate_authorize_params_happy_path() {
    let auth = fake_auth();
    let params = validate_authorize_params(
        &auth,
        Some("code"),
        Some("localdb-cli"),
        Some("http://127.0.0.1:1234/callback"),
        Some("xyz"),
        Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"),
        Some("S256"),
    )
    .await
    .unwrap();
    assert_eq!(params.client_id, "localdb-cli");
    assert_eq!(params.state, "xyz");
}

#[tokio::test]
async fn validate_authorize_params_rejects_bad_redirect_uri() {
    let auth = fake_auth();
    let err = validate_authorize_params(
        &auth,
        Some("code"),
        Some("localdb-cli"),
        Some("http://evil.example.com/callback"),
        None,
        Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"),
        Some("S256"),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "invalid_request");
}

#[tokio::test]
async fn validate_authorize_params_rejects_missing_pkce() {
    let auth = fake_auth();
    let err = validate_authorize_params(
        &auth,
        Some("code"),
        Some("localdb-cli"),
        Some("http://127.0.0.1:1/callback"),
        None,
        None,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "invalid_request");
}

#[tokio::test]
async fn validate_authorize_params_rejects_plain_challenge_method() {
    let auth = fake_auth();
    let err = validate_authorize_params(
        &auth,
        Some("code"),
        Some("localdb-cli"),
        Some("http://127.0.0.1:1/callback"),
        None,
        Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"),
        Some("plain"),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "invalid_request");
}

#[tokio::test]
async fn validate_authorize_params_rejects_unknown_client() {
    let auth = fake_auth();
    let err = validate_authorize_params(
        &auth,
        Some("code"),
        Some("some-other-client"),
        Some("http://127.0.0.1:1/callback"),
        None,
        Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"),
        Some("S256"),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "unauthorized_client");
}

#[tokio::test]
async fn validate_authorize_params_accepts_registered_client_exact_redirect() {
    let auth = fake_auth();
    let row = auth
        .register_client(
            vec!["https://app.example.com/cb".to_string()],
            None,
            None,
            None,
            None,
            &test_registration_policy(),
        )
        .await
        .unwrap();
    let params = validate_authorize_params(
        &auth,
        Some("code"),
        Some(&row.id),
        Some("https://app.example.com/cb"),
        None,
        Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"),
        Some("S256"),
    )
    .await
    .unwrap();
    assert_eq!(params.client_id, row.id);
}

#[tokio::test]
async fn validate_authorize_params_rejects_registered_client_mismatched_redirect() {
    let auth = fake_auth();
    let row = auth
        .register_client(
            vec!["https://app.example.com/cb".to_string()],
            None,
            None,
            None,
            None,
            &test_registration_policy(),
        )
        .await
        .unwrap();
    // A different port/path than what was registered must be rejected —
    // registered clients get exact match only, no loopback-any-port
    // exception.
    let err = validate_authorize_params(
        &auth,
        Some("code"),
        Some(&row.id),
        Some("https://app.example.com/other-path"),
        None,
        Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"),
        Some("S256"),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "invalid_request");
}

/// The shared page shell (see `server::auth::page_shell`) must carry a
/// viewport meta tag so the consent page renders usably on a phone screen.
#[test]
fn consent_page_has_a_viewport_meta_tag() {
    let params = ValidParams {
        client_id: "localdb-cli".to_string(),
        redirect_uri: "http://127.0.0.1:1/cb".to_string(),
        state: "xyz".to_string(),
        code_challenge: "c".to_string(),
        client_name: None,
    };
    let html = render_consent_page(&params, None, None).0;
    assert!(
        html.contains(r#"<meta name="viewport" content="width=device-width, initial-scale=1">"#)
    );
}

#[test]
fn consent_page_escapes_hostile_state_and_client_id() {
    let params = ValidParams {
        client_id: "<script>alert(1)</script>".to_string(),
        redirect_uri: "http://127.0.0.1:1/cb".to_string(),
        state: "\"><script>alert(2)</script>".to_string(),
        code_challenge: "c".to_string(),
        client_name: None,
    };
    let html = render_consent_page(&params, None, None).0;
    assert!(
        !html.contains("<script>"),
        "raw script tag must never appear: {html}"
    );
}

fn registered_client_params(redirect_uri: &str, client_name: Option<&str>) -> ValidParams {
    ValidParams {
        client_id: "01JCLIENTULID0000000000000".to_string(),
        redirect_uri: redirect_uri.to_string(),
        state: "xyz".to_string(),
        code_challenge: "c".to_string(),
        client_name: client_name.map(str::to_string),
    }
}

#[test]
fn consent_page_shows_the_unverified_client_name_and_redirect_origin() {
    let params = registered_client_params("https://app.example:8443/cb?x=1", Some("Notes & Co"));
    let html = render_consent_page(&params, None, None).0;
    assert!(
        html.contains("self-reported by the application, not verified"),
        "the client name must be labelled unverified: {html}"
    );
    assert!(html.contains("<strong>Notes &amp; Co</strong>"), "{html}");
    assert!(
        html.contains("<strong>https://app.example:8443</strong>"),
        "the redirect origin must be shown: {html}"
    );
}

#[test]
fn consent_page_warns_about_an_external_redirect() {
    let params = registered_client_params("https://app.example/cb", None);
    let html = render_consent_page(&params, None, None).0;
    assert!(
        html.contains("will be sent to the external site"),
        "a non-loopback redirect must carry the warning: {html}"
    );
    assert!(html.contains("<em>none given</em>"), "{html}");
}

#[test]
fn consent_page_does_not_warn_about_a_loopback_redirect() {
    let params = registered_client_params("http://127.0.0.1:4711/cb", Some("Desktop app"));
    let html = render_consent_page(&params, None, None).0;
    assert!(
        html.contains("<strong>http://127.0.0.1:4711</strong>"),
        "{html}"
    );
    assert!(
        !html.contains("external site"),
        "a loopback redirect must not carry the warning: {html}"
    );
}

#[test]
fn consent_page_for_the_builtin_cli_client_stays_simple() {
    let params = ValidParams {
        client_id: "localdb-cli".to_string(),
        redirect_uri: "http://127.0.0.1:4711/cb".to_string(),
        state: "xyz".to_string(),
        code_challenge: "c".to_string(),
        client_name: None,
    };
    let html = render_consent_page(&params, None, None).0;
    assert!(!html.contains("self-reported"), "{html}");
    assert!(!html.contains("external site"), "{html}");
}

#[test]
fn consent_page_escapes_a_hostile_client_name() {
    let params =
        registered_client_params("https://app.example/cb", Some("<script>alert(1)</script>"));
    let html = render_consent_page(&params, None, None).0;
    assert!(
        !html.contains("<script>"),
        "raw script tag must never appear: {html}"
    );
    assert!(
        html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{html}"
    );
}

#[test]
fn append_query_preserves_existing_query_string() {
    let out = append_query(
        "http://127.0.0.1:1234/callback?foo=bar",
        &[("code", "abc"), ("state", "xyz")],
    );
    assert!(out.contains("foo=bar"));
    assert!(out.contains("code=abc"));
    assert!(out.contains("state=xyz"));
}

// -----------------------------------------------------------------
// A "Continue sign-in" submission whose client a concurrent
// registration evicts after the first lookup gets the expired-client
// page, whichever later step fails. `FakeAuthStore::
// evict_oauth_client_after_finds` removes the client at a chosen
// lookup; each test then runs the step that would fail and hands its
// real error to `authorize_error_page`, as `post_authorize` does.
// -----------------------------------------------------------------

const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const REGISTERED_REDIRECT: &str = "https://app.example.com/cb";

async fn register_test_client(auth: &AuthService<FakeAuthStore>) -> String {
    auth.register_client(
        vec![REGISTERED_REDIRECT.to_string()],
        None,
        None,
        None,
        None,
        &test_registration_policy(),
    )
    .await
    .unwrap()
    .id
}

async fn validate_for(
    auth: &AuthService<FakeAuthStore>,
    client_id: &str,
    redirect_uri: &str,
) -> Result<ValidParams, OAuthError> {
    validate_authorize_params(
        auth,
        Some("code"),
        Some(client_id),
        Some(redirect_uri),
        Some("xyz"),
        Some(CHALLENGE),
        Some("S256"),
    )
    .await
}

async fn response_body_text(resp: Response) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The response is the expired-client page, never a redirect.
async fn assert_expired_client_page(resp: Response) {
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(resp.headers().get("location").is_none());
    let html = response_body_text(resp).await;
    assert!(html.contains("Your app's sign-in expired"), "{html}");
}

/// The response is the ordinary OAuth error page for `code`.
async fn assert_oauth_error_page(resp: Response, code: &str) {
    let html = response_body_text(resp).await;
    assert!(html.contains("Authorization error"), "{html}");
    assert!(html.contains(&format!("<code>{code}</code>")), "{html}");
}

#[tokio::test]
async fn continued_sign_in_evicted_before_redirect_validation_gets_the_expired_page() {
    let (auth, store) = fake_auth_with_store();
    let client_id = register_test_client(&auth).await;
    store.evict_oauth_client_after_finds(&client_id, 1).await;

    let err = validate_for(&auth, &client_id, REGISTERED_REDIRECT)
        .await
        .unwrap_err();
    assert_eq!(err.code, "invalid_request");

    assert_expired_client_page(authorize_error_page(&auth, Some(&client_id), true, err).await)
        .await;
}

#[tokio::test]
async fn continued_sign_in_evicted_before_code_issuance_gets_the_expired_page() {
    let (auth, store) = fake_auth_with_store();
    let client_id = register_test_client(&auth).await;
    store.evict_oauth_client_after_finds(&client_id, 2).await;

    let params = validate_for(&auth, &client_id, REGISTERED_REDIRECT)
        .await
        .unwrap();
    let Err(err) = issue_code_and_continue(&auth, &params, "user-1", None).await else {
        panic!("issuing a code for an evicted client must fail");
    };
    assert_eq!(err.code, "server_error");

    assert_expired_client_page(authorize_error_page(&auth, Some(&client_id), true, err).await)
        .await;
}

#[tokio::test]
async fn an_unmarked_submission_keeps_the_error_when_its_client_is_evicted() {
    let (auth, store) = fake_auth_with_store();
    let client_id = register_test_client(&auth).await;
    store.evict_oauth_client_after_finds(&client_id, 1).await;
    let err = validate_for(&auth, &client_id, REGISTERED_REDIRECT)
        .await
        .unwrap_err();
    assert_oauth_error_page(
        authorize_error_page(&auth, Some(&client_id), false, err).await,
        "invalid_request",
    )
    .await;

    let (auth, store) = fake_auth_with_store();
    let client_id = register_test_client(&auth).await;
    store.evict_oauth_client_after_finds(&client_id, 2).await;
    let params = validate_for(&auth, &client_id, REGISTERED_REDIRECT)
        .await
        .unwrap();
    let Err(err) = issue_code_and_continue(&auth, &params, "user-1", None).await else {
        panic!("issuing a code for an evicted client must fail");
    };
    assert_oauth_error_page(
        authorize_error_page(&auth, Some(&client_id), false, err).await,
        "server_error",
    )
    .await;
}

#[tokio::test]
async fn a_continued_sign_in_whose_client_still_exists_keeps_the_error() {
    let auth = fake_auth();
    let client_id = register_test_client(&auth).await;
    let err = validate_for(&auth, &client_id, "https://app.example.com/other")
        .await
        .unwrap_err();
    assert_eq!(err.code, "invalid_request");

    assert_oauth_error_page(
        authorize_error_page(&auth, Some(&client_id), true, err).await,
        "invalid_request",
    )
    .await;
}

#[test]
fn a_storage_failure_issuing_a_code_is_a_generic_500_server_error() {
    let err = issue_code_error(CoreError::Internal {
        message: "unified DB error: SECRET-SQL-DETAIL".to_string(),
        correlation_id: "test".to_string(),
    });
    assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(err.code, "server_error");
    assert!(!err.description.contains("SECRET-SQL-DETAIL"));

    let refused = issue_code_error(CoreError::Unauthorized {
        message: "ancestry refused".to_string(),
    });
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(refused.code, "access_denied");
}

#[test]
fn a_storage_failure_resolving_a_credential_is_internal_not_a_wrong_credential() {
    let internal = CredentialError::classify(CoreError::RuntimeStateLocked, |_| {
        "invalid setup code or API key".to_string()
    });
    assert!(matches!(internal, CredentialError::Internal(_)));

    let wrong = CredentialError::classify(
        CoreError::Unauthorized {
            message: "unknown token".to_string(),
        },
        |_| "invalid setup code or API key".to_string(),
    );
    assert!(matches!(wrong, CredentialError::Rejected(m) if m == "invalid setup code or API key"));
}
