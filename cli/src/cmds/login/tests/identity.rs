use super::*;

// -----------------------------------------------------------------
// `GET /v1/auth/me` identity fetch (login success reports identity)
// -----------------------------------------------------------------

#[tokio::test]
async fn fetch_identity_returns_name_and_role_for_a_valid_bearer() {
    let (_dir, state, base_url) = spawn_test_daemon().await;
    let user = state
        .auth()
        .create_user("identity-admin", Role::Admin)
        .await
        .unwrap();
    let api_key = state.auth().issue_api_key(&user.id).await.unwrap().secret;

    let (name, role) = fetch_identity(&base_url, &api_key).await.unwrap();
    assert_eq!(name, "identity-admin");
    assert_eq!(role, "admin");
}

#[tokio::test]
async fn fetch_identity_fails_for_an_invalid_bearer() {
    let (_dir, _state, base_url) = spawn_test_daemon().await;
    let result = fetch_identity(&base_url, "ldb_not-a-real-key").await;
    assert!(result.is_err());
}

/// A login's identity lookup is best-effort: the credential is already
/// persisted by the time it runs, so a failure (here: an invalid bearer,
/// standing in for a timeout/error status/malformed body) must surface as
/// "no identity" rather than an error the caller would have to propagate
/// into a non-zero exit. Drives `build_login_result` — the function
/// `report_login_success` actually calls — rather than the lower-level
/// `resolve_identity_best_effort`, so this would fail if the result
/// building ever made a missing identity fatal.
#[tokio::test]
async fn identity_lookup_failure_after_persisted_login_yields_no_identity_not_an_error() {
    let (dir, _state, base_url) = spawn_test_daemon().await;
    let ctx = ctx_for(&dir);
    let result = build_login_result(&ctx, &base_url, "ldb_not-a-real-key").await;
    assert_eq!(result.base_url, base_url);
    assert!(
        result.name.is_none() && result.role.is_none(),
        "a failed identity lookup must not be treated as a fatal error, and must not report a name/role it could not confirm"
    );
}

/// The identity reported after login must reflect the bearer the login
/// flow itself just obtained — never a different credential sitting in
/// `ctx.api_key` (the CLI's stand-in for `LOCALDB_API_KEY`/`--api-key`).
/// Logging in as one user while a *different* user's key is set in the
/// environment must still report the user who just logged in. Drives
/// `build_login_result` directly (the same function the invite login path
/// also reaches, via `report_login_success`) so this would fail if the
/// result building ever went back to resolving identity through
/// `ctx.api_key` instead of the login's own bearer.
#[tokio::test]
async fn login_bearer_is_used_for_identity_not_an_unrelated_env_api_key() {
    let (dir, state, base_url) = spawn_test_daemon().await;
    let alice = state
        .auth()
        .create_user("alice-just-logged-in", Role::Admin)
        .await
        .unwrap();
    let alice_key = state.auth().issue_api_key(&alice.id).await.unwrap().secret;

    let bob = state
        .auth()
        .create_user("bob-env-key", Role::Member)
        .await
        .unwrap();
    let bob_key = state.auth().issue_api_key(&bob.id).await.unwrap().secret;

    let mut ctx = ctx_for(&dir);
    ctx.api_key = Some(bob_key);

    let opener = fake_browser_opener(alice_key);
    let bearer = perform_login(
        &ctx,
        &base_url,
        false,
        opener,
        None,
        std::time::Duration::from_secs(10),
    )
    .await
    .expect("login as alice should succeed even with bob's key set as ctx.api_key");

    let result = build_login_result(&ctx, &base_url, &bearer).await;
    assert_eq!(
        result.name.as_deref(),
        Some("alice-just-logged-in"),
        "identity must reflect the bearer login just obtained, not ctx.api_key"
    );
    assert_eq!(result.role.as_deref(), Some("admin"));
}
