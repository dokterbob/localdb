use super::*;

#[tokio::test]
async fn is_known_client_recognizes_builtin_and_registered() {
    let svc = service();
    assert!(svc.is_known_client(LOCALDB_CLI_CLIENT_ID).await.unwrap());
    assert!(!svc.is_known_client("nonexistent").await.unwrap());

    let registered = svc
        .register_client(
            vec!["http://127.0.0.1:4000/cb".to_string()],
            Some("Test Client".to_string()),
            None,
            None,
            None,
            &test_registration_policy(),
        )
        .await
        .unwrap();
    assert!(svc.is_known_client(&registered.id).await.unwrap());
}

#[tokio::test]
async fn register_client_rejects_empty_redirect_uris() {
    let svc = service();
    let err = svc
        .register_client(vec![], None, None, None, None, &test_registration_policy())
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        RegisterClientError::Validation(RegistrationError::EmptyRedirectUris)
    ));
}

#[tokio::test]
async fn register_client_rejects_invalid_redirect_uri() {
    let svc = service();
    let err = svc
        .register_client(
            vec!["http://evil.com/cb".to_string()],
            None,
            None,
            None,
            None,
            &test_registration_policy(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        RegisterClientError::Validation(RegistrationError::InvalidRedirectUri(_))
    ));
}

#[tokio::test]
async fn register_client_accepts_https_and_loopback() {
    let svc = service();
    let row = svc
        .register_client(
            vec![
                "https://app.example.com/cb".to_string(),
                "http://127.0.0.1:9999/cb".to_string(),
            ],
            Some("Multi Redirect Client".to_string()),
            None,
            None,
            None,
            &test_registration_policy(),
        )
        .await
        .unwrap();
    assert_eq!(row.redirect_uris.len(), 2);
    assert!(!row.id.is_empty());
}

#[tokio::test]
async fn validate_client_redirect_uri_registered_client_exact_match_only() {
    let svc = service();
    let row = svc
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

    assert!(svc
        .validate_client_redirect_uri(&row.id, "https://app.example.com/cb")
        .await
        .unwrap());
    // A different path is a different registered URI — rejected, no
    // loopback-style leniency for registered clients.
    assert!(!svc
        .validate_client_redirect_uri(&row.id, "https://app.example.com/other")
        .await
        .unwrap());
}

#[tokio::test]
async fn validate_client_redirect_uri_unknown_client_is_false_not_error() {
    let svc = service();
    assert!(!svc
        .validate_client_redirect_uri("unknown-client", "https://app.example.com/cb")
        .await
        .unwrap());
}

#[tokio::test]
async fn validate_client_redirect_uri_builtin_keeps_loopback_any_port() {
    let svc = service();
    assert!(svc
        .validate_client_redirect_uri(LOCALDB_CLI_CLIENT_ID, "http://127.0.0.1:1/cb")
        .await
        .unwrap());
    assert!(svc
        .validate_client_redirect_uri(LOCALDB_CLI_CLIENT_ID, "http://127.0.0.1:65535/cb")
        .await
        .unwrap());
}

// -----------------------------------------------------------------
// `register_client`'s registration-cap policy (specs/05-surfaces.md §3.1):
// the store-layer behavior itself is covered directly against
// `FakeAuthStore`/`store-libsql` (`prune_and_create_oauth_client`); these
// two just prove `AuthService::register_client` wires its `policy`
// argument through and maps the outcome correctly.
// -----------------------------------------------------------------

#[tokio::test]
async fn register_client_evicts_the_oldest_unused_client_once_the_cap_is_hit() {
    let svc = service();
    let policy = crate::auth::client::RegistrationPolicy::Limited {
        max_dynamic_clients: 1,
        unused_client_ttl_secs: 86400,
    };
    let first = svc
        .register_client(
            vec!["https://app.example.com/cb".to_string()],
            None,
            None,
            None,
            None,
            &policy,
        )
        .await
        .expect("first registration should succeed under the cap");

    // The first client never completed an authorization, so the second
    // registration evicts it to make room rather than being refused.
    let second = svc
        .register_client(
            vec!["https://app2.example.com/cb".to_string()],
            None,
            None,
            None,
            None,
            &policy,
        )
        .await
        .expect("registering past the cap should evict the unused client, not refuse");
    assert!(!svc.is_known_client(&first.id).await.unwrap());
    assert!(svc.is_known_client(&second.id).await.unwrap());
}

#[tokio::test]
async fn register_client_errors_cap_reached_once_every_slot_is_used() {
    let svc = service();
    let user = svc.create_user("alice", Role::Member).await.unwrap();
    let policy = crate::auth::client::RegistrationPolicy::Limited {
        max_dynamic_clients: 1,
        unused_client_ttl_secs: 86400,
    };
    let first = svc
        .register_client(
            vec!["https://app.example.com/cb".to_string()],
            None,
            None,
            None,
            None,
            &policy,
        )
        .await
        .expect("first registration should succeed under the cap");
    // Give the first client a completed authorization — it is now "used"
    // and must never be evicted, even though it is the only dynamic client
    // and the cap is 1.
    svc.issue_auth_code(
        &first.id,
        &user.id,
        "https://app.example.com/cb",
        "challenge",
        None,
    )
    .await
    .unwrap();

    let err = svc
        .register_client(
            vec!["https://app2.example.com/cb".to_string()],
            None,
            None,
            None,
            None,
            &policy,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, RegisterClientError::CapReached));
    assert!(svc.is_known_client(&first.id).await.unwrap());
}

#[tokio::test]
async fn register_client_with_the_disabled_policy_never_prunes_or_caps() {
    let svc = service();
    let policy = crate::auth::client::RegistrationPolicy::Disabled;

    let old_client = svc
        .register_client(
            vec!["https://app0.example.com/cb".to_string()],
            None,
            None,
            None,
            None,
            &policy,
        )
        .await
        .expect("registration should succeed");

    // Tiny-cap-worth of further registrations must all succeed too — the
    // disabled policy has no cap to hit.
    for i in 1..5 {
        svc.register_client(
            vec![format!("https://app{i}.example.com/cb")],
            None,
            None,
            None,
            None,
            &policy,
        )
        .await
        .expect("the disabled policy must never refuse a registration");
    }

    // The first client is old and was never used, but the disabled policy
    // prunes and evicts nothing.
    assert!(svc.is_known_client(&old_client.id).await.unwrap());
}

/// `Disabled` must be a plain insert with no eviction condition at all —
/// not merely a `Limited` policy with an effectively infinite cap/TTL,
/// which would still run the prune query and could delete a row old enough
/// to predate even a 100-year TTL. This plants a client whose `created_at`
/// is older than any real `Limited` TTL would tolerate and proves it
/// survives registering past it under `Disabled`.
#[tokio::test]
async fn register_client_with_the_disabled_policy_never_prunes_an_artificially_ancient_client() {
    let svc = service();
    let ancient = OAuthClientRow {
        id: "ancient-dynamic-client".to_string(),
        client_name: None,
        redirect_uris: vec!["https://ancient.example.com/cb".to_string()],
        created_at: "0001-01-01T00:00:00Z".to_string(),
    };
    svc.store.create_oauth_client(&ancient).await.unwrap();

    let policy = crate::auth::client::RegistrationPolicy::Disabled;
    for i in 0..5 {
        svc.register_client(
            vec![format!("https://app{i}.example.com/cb")],
            None,
            None,
            None,
            None,
            &policy,
        )
        .await
        .expect("the disabled policy must never refuse a registration");
    }

    assert!(
        svc.is_known_client(&ancient.id).await.unwrap(),
        "an artificially ancient client must survive under the disabled policy"
    );
}

#[tokio::test]
async fn register_client_cap_does_not_count_the_builtin_client() {
    let svc = service();
    // A cap of 1 is reachable by exactly one dynamic registration — the
    // built-in `localdb-cli` client (seeded at the store layer in
    // production, absent from `FakeAuthStore` by construction) must never
    // count toward it either way.
    let policy = crate::auth::client::RegistrationPolicy::Limited {
        max_dynamic_clients: 1,
        unused_client_ttl_secs: 86400,
    };
    svc.register_client(
        vec!["https://app.example.com/cb".to_string()],
        None,
        None,
        None,
        None,
        &policy,
    )
    .await
    .expect("registering the only dynamic client under the cap should succeed");
}

const OOB_REDIRECT: &str = "urn:ietf:wg:oauth:2.0:oob";

/// A registered client row persisted under an older, looser policy (one
/// holding the out-of-band sentinel) authorizes nothing: the stored redirect
/// must still pass the registration policy, not just match.
#[tokio::test]
async fn validate_client_redirect_uri_rejects_a_stored_oob_redirect() {
    let svc = service();
    let row = OAuthClientRow {
        id: "legacy-oob-client".to_string(),
        client_name: None,
        redirect_uris: vec![
            OOB_REDIRECT.to_string(),
            "https://app.example.com/cb".to_string(),
        ],
        created_at: crate::auth::rfc3339_from_now(0),
    };
    svc.store.create_oauth_client(&row).await.unwrap();

    assert!(!svc
        .validate_client_redirect_uri(&row.id, OOB_REDIRECT)
        .await
        .unwrap());
    assert!(svc
        .validate_client_redirect_uri(&row.id, "https://app.example.com/cb")
        .await
        .unwrap());
}

/// An unexpired code bound to the out-of-band sentinel, persisted before
/// that redirect was removed, cannot be redeemed: redemption re-checks the
/// redirect policy, not only that the presented redirect matches.
#[tokio::test]
async fn redeem_auth_code_rejects_a_stored_oob_code() {
    let svc = service();
    let user = svc.create_user("oob", Role::Admin).await.unwrap();
    let (verifier, challenge) = crate::auth::generate_pkce_pair();
    let minted = crate::auth::mint_secret();
    let row = AuthCodeRow {
        id: "legacy-oob-code".to_string(),
        client_id: LOCALDB_CLI_CLIENT_ID.to_string(),
        user_id: user.id.clone(),
        code_hash: minted.hash.clone(),
        code_challenge: challenge,
        code_challenge_method: "S256".to_string(),
        redirect_uri: OOB_REDIRECT.to_string(),
        expires_at: crate::auth::rfc3339_from_now(300),
        consumed_at: None,
        created_at: crate::auth::rfc3339_from_now(0),
        minted_by_family: None,
        issued_family_id: None,
    };
    svc.store.create_auth_code(&row).await.unwrap();

    let error = svc
        .redeem_auth_code(
            &minted.secret,
            LOCALDB_CLI_CLIENT_ID,
            OOB_REDIRECT,
            &verifier,
        )
        .await
        .expect_err("a code bound to the OOB sentinel must not redeem");
    assert!(matches!(error, Error::Unauthorized { .. }), "{error:?}");
    let stored = svc
        .store
        .find_auth_code_by_hash(&minted.hash)
        .await
        .unwrap()
        .unwrap();
    assert!(
        stored.consumed_at.is_none(),
        "a refused redemption consumes nothing"
    );
}
