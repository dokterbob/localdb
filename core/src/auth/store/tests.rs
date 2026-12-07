use super::*;

fn user(id: &str, name: &str) -> UserRow {
    UserRow {
        id: id.to_string(),
        name: name.to_string(),
        role: Role::Member,
        created_at: "2026-06-10T12:00:00Z".to_string(),
    }
}

fn admin(id: &str, name: &str) -> UserRow {
    UserRow {
        role: Role::Admin,
        ..user(id, name)
    }
}

#[test]
fn first_unused_name_returns_base_when_free() {
    assert_eq!(first_unused_name("admin", |_| false), "admin");
}

#[test]
fn first_unused_name_skips_taken_suffixes() {
    let taken = ["admin", "admin-2", "admin-3"];
    assert_eq!(
        first_unused_name("admin", |n| taken.contains(&n)),
        "admin-4"
    );
}

#[tokio::test]
async fn begin_bootstrap_picks_an_unused_name_when_admin_is_taken() {
    let store = FakeAuthStore::new();
    store.create_user(&user("m1", "admin")).await.unwrap();

    let bootstrapped = store.begin_bootstrap(&admin("a1", "admin")).await.unwrap();
    assert_eq!(bootstrapped.name, "admin-2");
    assert_eq!(store.get_user("a1").await.unwrap().unwrap().name, "admin-2");
}

#[tokio::test]
async fn create_user_rejects_duplicate_name() {
    let store = FakeAuthStore::new();
    store.create_user(&user("u1", "alice")).await.unwrap();
    let err = store.create_user(&user("u2", "alice")).await.unwrap_err();
    assert!(matches!(err, Error::InvalidRequest { .. }));
}

#[tokio::test]
async fn poison_next_revoke_makes_revoke_token_report_false_once() {
    let store = FakeAuthStore::new();
    let token = AuthTokenRow {
        id: "t1".to_string(),
        user_id: "u1".to_string(),
        kind: super::TokenKind::Refresh,
        secret_hash: "hash-1".to_string(),
        expires_at: None,
        last_used_at: None,
        revoked_at: None,
        created_at: "2026-06-10T12:00:00Z".to_string(),
        family_id: None,
        rotated_from: None,
        minted_by_family: None,
    };
    store.insert_token(&token).await.unwrap();

    store.poison_next_revoke("t1").await;
    assert!(!store.revoke_token("t1").await.unwrap());
    // `revoked_at` itself must remain untouched by the poisoned call.
    let stored = store.find_token("t1").await.unwrap().unwrap();
    assert!(stored.revoked_at.is_none());

    // The poison is single-shot: the next call behaves normally.
    assert!(store.revoke_token("t1").await.unwrap());
}

// -----------------------------------------------------------------
// Atomic last-admin guard at the store level
// -----------------------------------------------------------------

#[tokio::test]
async fn try_delete_user_unless_last_admin_refuses_the_sole_admin() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "only-admin")).await.unwrap();

    assert!(!store.try_delete_user_unless_last_admin("a1").await.unwrap());
    assert!(store.get_user("a1").await.unwrap().is_some());
}

#[tokio::test]
async fn try_delete_user_unless_last_admin_succeeds_with_another_admin() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "admin1")).await.unwrap();
    store.create_user(&admin("a2", "admin2")).await.unwrap();

    assert!(store.try_delete_user_unless_last_admin("a1").await.unwrap());
    assert!(store.get_user("a1").await.unwrap().is_none());
    assert!(store.get_user("a2").await.unwrap().is_some());
}

#[tokio::test]
async fn try_delete_user_unless_last_admin_allows_deleting_a_member() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "solo-admin")).await.unwrap();
    store.create_user(&user("m1", "some-member")).await.unwrap();

    // The guard only ever blocks dropping the *admin* count to zero —
    // deleting a member is unaffected even with only one admin present.
    assert!(store.try_delete_user_unless_last_admin("m1").await.unwrap());
    assert!(store.get_user("m1").await.unwrap().is_none());
}

#[tokio::test]
async fn try_delete_user_unless_last_admin_cascades_tokens_and_grants() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "admin1")).await.unwrap();
    store.create_user(&admin("a2", "admin2")).await.unwrap();
    store
        .insert_token(&AuthTokenRow {
            id: "t1".to_string(),
            user_id: "a1".to_string(),
            kind: super::TokenKind::ApiKey,
            secret_hash: "hash-1".to_string(),
            expires_at: None,
            last_used_at: None,
            revoked_at: None,
            created_at: "2026-06-10T12:00:00Z".to_string(),
            family_id: None,
            rotated_from: None,
            minted_by_family: None,
        })
        .await
        .unwrap();
    store
        .grant_store(&StoreGrantRow {
            store_name: "docs".to_string(),
            user_id: "a1".to_string(),
            granted_by: "a2".to_string(),
            created_at: "2026-06-10T12:00:00Z".to_string(),
        })
        .await
        .unwrap();

    assert!(store.try_delete_user_unless_last_admin("a1").await.unwrap());
    assert!(store.list_tokens_for_user("a1").await.unwrap().is_empty());
    assert!(store.list_grants_for_user("a1").await.unwrap().is_empty());
}

#[tokio::test]
async fn try_demote_user_unless_last_admin_refuses_the_sole_admin() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "only-admin")).await.unwrap();

    assert_eq!(
        store.try_demote_user_unless_last_admin("a1").await.unwrap(),
        DemoteOutcome::LastAdmin
    );
    let reloaded = store.get_user("a1").await.unwrap().unwrap();
    assert_eq!(reloaded.role, Role::Admin);
}

#[tokio::test]
async fn try_demote_user_unless_last_admin_succeeds_with_another_admin() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "admin1")).await.unwrap();
    store.create_user(&admin("a2", "admin2")).await.unwrap();

    assert_eq!(
        store.try_demote_user_unless_last_admin("a1").await.unwrap(),
        DemoteOutcome::Done
    );
    let reloaded = store.get_user("a1").await.unwrap().unwrap();
    assert_eq!(reloaded.role, Role::Member);
    // The remaining admin is unaffected.
    let a2 = store.get_user("a2").await.unwrap().unwrap();
    assert_eq!(a2.role, Role::Admin);
}

#[tokio::test]
async fn try_demote_user_unless_last_admin_is_a_noop_done_on_a_member() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "solo-admin")).await.unwrap();
    store.create_user(&user("m1", "some-member")).await.unwrap();

    // `m1` is already a member — the guarded write's "already a member"
    // branch matches, so this reports `Done` (a no-op success), not a
    // last-admin refusal and not a second, unguarded write.
    assert_eq!(
        store.try_demote_user_unless_last_admin("m1").await.unwrap(),
        DemoteOutcome::Done
    );
}

#[tokio::test]
async fn try_demote_user_unless_last_admin_reports_not_found_for_unknown_id() {
    let store = FakeAuthStore::new();
    assert_eq!(
        store
            .try_demote_user_unless_last_admin("nope")
            .await
            .unwrap(),
        DemoteOutcome::NotFound
    );
}

#[tokio::test]
async fn count_users_reflects_inserts() {
    let store = FakeAuthStore::new();
    assert_eq!(store.count_users().await.unwrap(), 0);
    store.create_user(&user("u1", "alice")).await.unwrap();
    assert_eq!(store.count_users().await.unwrap(), 1);
}

// -----------------------------------------------------------------
// `admin_exists` must key off role, not mere presence.
// -----------------------------------------------------------------

#[tokio::test]
async fn admin_exists_is_false_with_zero_users() {
    let store = FakeAuthStore::new();
    assert!(!store.admin_exists().await.unwrap());
}

#[tokio::test]
async fn admin_exists_is_false_with_only_member_users() {
    let store = FakeAuthStore::new();
    store.create_user(&user("m1", "some-member")).await.unwrap();
    assert!(!store.admin_exists().await.unwrap());
}

#[tokio::test]
async fn admin_exists_is_true_once_an_admin_is_present() {
    let store = FakeAuthStore::new();
    store.create_user(&user("m1", "some-member")).await.unwrap();
    store.create_user(&admin("a1", "an-admin")).await.unwrap();
    assert!(store.admin_exists().await.unwrap());
}

fn access_request(id: &str, invite_id: &str) -> AccessRequestRow {
    AccessRequestRow {
        id: id.to_string(),
        invite_id: invite_id.to_string(),
        requested_name: "someone".to_string(),
        secret_hash: "req-hash".to_string(),
        state: AccessRequestState::Pending,
        resulting_user_id: None,
        created_at: "2026-06-10T12:00:00Z".to_string(),
        decided_at: None,
        collected_at: None,
    }
}

#[tokio::test]
async fn try_decide_access_request_transitions_pending_once() {
    let store = FakeAuthStore::new();
    store
        .create_access_request(&access_request("ar1", "i1"))
        .await
        .unwrap();

    assert!(store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Approved,
            Some("u1"),
            "2026-06-11T00:00:00Z",
        )
        .await
        .unwrap());
    let found = store.find_access_request("ar1").await.unwrap().unwrap();
    assert_eq!(found.state, AccessRequestState::Approved);
    assert_eq!(found.resulting_user_id.as_deref(), Some("u1"));

    // Already decided: a second decision must not overwrite it.
    assert!(!store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Denied,
            None,
            "2026-06-11T00:00:01Z",
        )
        .await
        .unwrap());
    let unchanged = store.find_access_request("ar1").await.unwrap().unwrap();
    assert_eq!(unchanged.state, AccessRequestState::Approved);
}

#[tokio::test]
async fn poison_next_decide_makes_try_decide_report_false_once() {
    let store = FakeAuthStore::new();
    store
        .create_access_request(&access_request("ar1", "i1"))
        .await
        .unwrap();

    store.poison_next_decide("ar1").await;
    assert!(!store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Approved,
            Some("u1"),
            "2026-06-11T00:00:00Z",
        )
        .await
        .unwrap());
    let untouched = store.find_access_request("ar1").await.unwrap().unwrap();
    assert_eq!(untouched.state, AccessRequestState::Pending);

    // Single-shot: the next call behaves normally.
    assert!(store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Approved,
            Some("u1"),
            "2026-06-11T00:00:01Z",
        )
        .await
        .unwrap());
}

fn credential(id: &str, user_id: &str, secret_hash: &str) -> AuthTokenRow {
    AuthTokenRow {
        id: id.to_string(),
        user_id: user_id.to_string(),
        kind: super::TokenKind::ApiKey,
        secret_hash: secret_hash.to_string(),
        expires_at: None,
        last_used_at: None,
        revoked_at: None,
        created_at: "2026-06-11T00:00:00Z".to_string(),
        family_id: None,
        rotated_from: None,
        minted_by_family: None,
    }
}

#[tokio::test]
async fn poison_next_collect_makes_collect_access_request_report_false_once() {
    let store = FakeAuthStore::new();
    store.create_user(&user("u1", "requester")).await.unwrap();
    store
        .create_access_request(&access_request("ar1", "i1"))
        .await
        .unwrap();
    store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Approved,
            Some("u1"),
            "2026-06-11T00:00:00Z",
        )
        .await
        .unwrap();
    let token = credential("t1", "u1", "hash-1");

    store.poison_next_collect("ar1").await;
    assert_eq!(
        store
            .collect_access_request("ar1", "2026-06-11T00:00:01Z", &token)
            .await
            .unwrap(),
        CollectOutcome::NotCollectable
    );
    let untouched = store.find_access_request("ar1").await.unwrap().unwrap();
    assert!(untouched.collected_at.is_none());
    assert!(
        store.find_token("t1").await.unwrap().is_none(),
        "a lost collect race must not mint anything"
    );

    // Single-shot: the next call behaves normally and mints the token.
    assert_eq!(
        store
            .collect_access_request("ar1", "2026-06-11T00:00:02Z", &token)
            .await
            .unwrap(),
        CollectOutcome::Collected
    );
    assert!(store.find_token("t1").await.unwrap().is_some());
}

#[tokio::test]
async fn poison_next_insert_token_fails_the_next_insert_only() {
    let store = FakeAuthStore::new();
    let token = AuthTokenRow {
        id: "t1".to_string(),
        user_id: "u1".to_string(),
        kind: super::TokenKind::ApiKey,
        secret_hash: "hash-1".to_string(),
        expires_at: None,
        last_used_at: None,
        revoked_at: None,
        created_at: "2026-06-10T12:00:00Z".to_string(),
        family_id: None,
        rotated_from: None,
        minted_by_family: None,
    };

    store.poison_next_insert_token().await;
    assert!(store.insert_token(&token).await.is_err());
    assert!(store.find_token("t1").await.unwrap().is_none());

    // Single-shot: the next call behaves normally.
    store.insert_token(&token).await.unwrap();
    assert!(store.find_token("t1").await.unwrap().is_some());
}

#[tokio::test]
async fn revoke_store_grant_returns_false_when_absent() {
    let store = FakeAuthStore::new();
    assert!(!store.revoke_store_grant("docs", "u1").await.unwrap());
}

#[tokio::test]
async fn grant_store_is_idempotent_per_store_user_pair() {
    let store = FakeAuthStore::new();
    let grant = StoreGrantRow {
        store_name: "docs".to_string(),
        user_id: "u1".to_string(),
        granted_by: "admin".to_string(),
        created_at: "2026-06-10T12:00:00Z".to_string(),
    };
    store.grant_store(&grant).await.unwrap();
    store.grant_store(&grant).await.unwrap();
    let grants = store.list_grants_for_user("u1").await.unwrap();
    assert_eq!(grants.len(), 1, "re-granting must not duplicate the row");
}

// -----------------------------------------------------------------
// redeem_open_invite/redeem_closed_invite: revoked/expired invites and
// credentials minted by a compromised family must be refused with no
// partial state left behind — mirrors store-libsql's equivalent tests.
// -----------------------------------------------------------------

fn invite(id: &str, token_hash: &str, mode: InviteMode) -> InviteRow {
    InviteRow {
        id: id.to_string(),
        token_hash: token_hash.to_string(),
        mode,
        store_grants: vec![],
        max_uses: 1,
        uses: 0,
        expires_at: None,
        revoked_at: None,
        created_by: "admin".to_string(),
        created_at: "2026-06-10T12:00:00Z".to_string(),
    }
}

#[tokio::test]
async fn redeem_open_invite_revoked_or_expired_leaves_no_partial_state() {
    let store = FakeAuthStore::new();
    let u = user("u1", "alice");
    let cred = credential("t1", "u1", "hash-cred");

    let mut revoked = invite("i1", "h1", InviteMode::Open);
    revoked.revoked_at = Some("2026-06-10T12:00:00Z".to_string());
    store.create_invite(&revoked).await.unwrap();
    assert!(!store
        .redeem_open_invite("i1", &u, &[], &cred)
        .await
        .unwrap());
    assert_eq!(store.find_invite("i1").await.unwrap().unwrap().uses, 0);
    assert!(store.get_user("u1").await.unwrap().is_none());
    assert!(store.find_token("t1").await.unwrap().is_none());

    let mut expired = invite("i2", "h2", InviteMode::Open);
    expired.expires_at = Some("2000-01-01T00:00:00Z".to_string());
    store.create_invite(&expired).await.unwrap();
    assert!(!store
        .redeem_open_invite("i2", &u, &[], &cred)
        .await
        .unwrap());
    assert_eq!(store.find_invite("i2").await.unwrap().unwrap().uses, 0);
    assert!(store.get_user("u1").await.unwrap().is_none());
    assert!(store.find_token("t1").await.unwrap().is_none());
}

#[tokio::test]
async fn redeem_closed_invite_revoked_or_expired_leaves_no_partial_state() {
    let store = FakeAuthStore::new();
    let request = access_request("ar1", "i1");

    let mut revoked = invite("i1", "h1", InviteMode::Closed);
    revoked.revoked_at = Some("2026-06-10T12:00:00Z".to_string());
    store.create_invite(&revoked).await.unwrap();
    assert!(!store.redeem_closed_invite("i1", &request).await.unwrap());
    assert_eq!(store.find_invite("i1").await.unwrap().unwrap().uses, 0);
    assert!(store.find_access_request("ar1").await.unwrap().is_none());

    let mut expired = invite("i2", "h2", InviteMode::Closed);
    expired.expires_at = Some("2000-01-01T00:00:00Z".to_string());
    store.create_invite(&expired).await.unwrap();
    let request2 = access_request("ar2", "i2");
    assert!(!store.redeem_closed_invite("i2", &request2).await.unwrap());
    assert_eq!(store.find_invite("i2").await.unwrap().unwrap().uses, 0);
    assert!(store.find_access_request("ar2").await.unwrap().is_none());
}

#[tokio::test]
async fn redeem_open_invite_refuses_a_credential_minted_by_a_compromised_family() {
    let store = FakeAuthStore::new();
    store.revoke_compromised_family("fam-x").await.unwrap();
    store
        .create_invite(&invite("i1", "h1", InviteMode::Open))
        .await
        .unwrap();
    let u = user("u1", "alice");
    let mut cred = credential("t1", "u1", "hash-cred");
    cred.minted_by_family = Some("fam-x".to_string());

    let err = store
        .redeem_open_invite("i1", &u, &[], &cred)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized { .. }));
    assert_eq!(
        store.find_invite("i1").await.unwrap().unwrap().uses,
        0,
        "a refused redemption must not reserve a use"
    );
    assert!(store.get_user("u1").await.unwrap().is_none());
    assert!(store.find_token("t1").await.unwrap().is_none());
}

#[tokio::test]
async fn collect_access_request_refuses_a_credential_minted_by_a_compromised_family() {
    let store = FakeAuthStore::new();
    store.create_user(&user("u1", "requester")).await.unwrap();
    store.revoke_compromised_family("fam-x").await.unwrap();
    store
        .create_access_request(&access_request("ar1", "i1"))
        .await
        .unwrap();
    store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Approved,
            Some("u1"),
            "2026-06-11T00:00:00Z",
        )
        .await
        .unwrap();
    let mut cred = credential("t1", "u1", "hash-cred");
    cred.minted_by_family = Some("fam-x".to_string());

    let err = store
        .collect_access_request("ar1", "2026-06-11T00:00:01Z", &cred)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized { .. }));
    assert!(
        store
            .find_access_request("ar1")
            .await
            .unwrap()
            .unwrap()
            .collected_at
            .is_none(),
        "a refused collection must not mark the request collected"
    );
    assert!(store.find_token("t1").await.unwrap().is_none());
}

/// Like the real store's foreign key: a request approved for a user that
/// does not exist yields no credential and stays uncollected.
#[tokio::test]
async fn collect_access_request_for_a_missing_user_writes_nothing() {
    let store = FakeAuthStore::new();
    store
        .create_access_request(&access_request("ar1", "i1"))
        .await
        .unwrap();
    store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Approved,
            Some("u-missing"),
            "2026-06-11T00:00:00Z",
        )
        .await
        .unwrap();

    let outcome = store
        .collect_access_request(
            "ar1",
            "2026-06-11T00:00:01Z",
            &credential("t1", "u-missing", "hash-cred"),
        )
        .await
        .unwrap();
    assert_eq!(outcome, CollectOutcome::UserDeleted);
    assert!(store
        .find_access_request("ar1")
        .await
        .unwrap()
        .unwrap()
        .collected_at
        .is_none());
    assert!(store.find_token("t1").await.unwrap().is_none());
}

// -----------------------------------------------------------------
// `prune_and_create_oauth_client` (specs/05-surfaces.md §3.1): the
// `FakeAuthStore` counterpart to `store-libsql`'s atomic prune-then-insert
// tests — same behavior, verified against the in-memory implementation.
// -----------------------------------------------------------------

use crate::auth::client::LOCALDB_CLI_CLIENT_ID;

const OLD_CREATED_AT: &str = "2000-01-01T00:00:00Z";
const CUTOFF_AFTER_OLD: &str = "2010-01-01T00:00:00Z";
const CUTOFF_BEFORE_OLD: &str = "1990-01-01T00:00:00Z";

fn oauth_client(id: &str, created_at: &str) -> OAuthClientRow {
    OAuthClientRow {
        id: id.to_string(),
        client_name: Some("Test Client".to_string()),
        redirect_uris: vec!["https://app.example.com/cb".to_string()],
        created_at: created_at.to_string(),
    }
}

fn auth_code_for(client_id: &str) -> AuthCodeRow {
    AuthCodeRow {
        id: format!("code-for-{client_id}"),
        client_id: client_id.to_string(),
        user_id: "user-1".to_string(),
        code_hash: format!("hash-{client_id}"),
        code_challenge: "challenge".to_string(),
        code_challenge_method: "S256".to_string(),
        redirect_uri: "https://app.example.com/cb".to_string(),
        expires_at: "2099-01-01T00:00:00Z".to_string(),
        consumed_at: None,
        created_at: OLD_CREATED_AT.to_string(),
        minted_by_family: None,
    }
}

#[tokio::test]
async fn fake_prune_and_create_inserts_when_under_cap() {
    let store = FakeAuthStore::new();
    let client = oauth_client("new-client", "2026-07-08T00:00:00Z");

    let outcome = store
        .prune_and_create_oauth_client(&client, LOCALDB_CLI_CLIENT_ID, CUTOFF_BEFORE_OLD, 5)
        .await
        .unwrap();

    assert_eq!(outcome, RegisterClientOutcome::Created);
    assert!(store
        .find_oauth_client("new-client")
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn fake_prune_and_create_refuses_when_cap_reached_by_used_clients() {
    let store = FakeAuthStore::new();
    for id in ["used-1", "used-2"] {
        store
            .create_oauth_client(&oauth_client(id, OLD_CREATED_AT))
            .await
            .unwrap();
        store.create_auth_code(&auth_code_for(id)).await.unwrap();
    }

    let candidate = oauth_client("candidate", "2026-07-08T00:00:00Z");
    let outcome = store
        .prune_and_create_oauth_client(&candidate, LOCALDB_CLI_CLIENT_ID, CUTOFF_AFTER_OLD, 2)
        .await
        .unwrap();

    assert_eq!(outcome, RegisterClientOutcome::CapReached);
    assert!(store.find_oauth_client("used-1").await.unwrap().is_some());
    assert!(store.find_oauth_client("used-2").await.unwrap().is_some());
    assert!(store
        .find_oauth_client("candidate")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn fake_prune_and_create_prunes_unused_old_clients_then_succeeds() {
    let store = FakeAuthStore::new();
    for id in ["stale-1", "stale-2"] {
        store
            .create_oauth_client(&oauth_client(id, OLD_CREATED_AT))
            .await
            .unwrap();
    }

    let candidate = oauth_client("fresh", "2026-07-08T00:00:00Z");
    let outcome = store
        .prune_and_create_oauth_client(&candidate, LOCALDB_CLI_CLIENT_ID, CUTOFF_AFTER_OLD, 2)
        .await
        .unwrap();

    assert_eq!(outcome, RegisterClientOutcome::Created);
    assert!(store.find_oauth_client("stale-1").await.unwrap().is_none());
    assert!(store.find_oauth_client("stale-2").await.unwrap().is_none());
    assert!(store.find_oauth_client("fresh").await.unwrap().is_some());
}

#[tokio::test]
async fn fake_prune_and_create_never_prunes_the_builtin_client() {
    let store = FakeAuthStore::new();
    store
        .create_oauth_client(&oauth_client(LOCALDB_CLI_CLIENT_ID, "1970-01-01T00:00:00Z"))
        .await
        .unwrap();
    let client = oauth_client("new-client", "2026-07-08T00:00:00Z");

    store
        .prune_and_create_oauth_client(&client, LOCALDB_CLI_CLIENT_ID, "2099-01-01T00:00:00Z", 5)
        .await
        .unwrap();

    assert!(store
        .find_oauth_client(LOCALDB_CLI_CLIENT_ID)
        .await
        .unwrap()
        .is_some());
}

// -----------------------------------------------------------------
// Eviction at the cap: a registration flood of fresh, unused clients must
// not be able to lock everyone else out until those rows age past the TTL
// on their own — the oldest unused client is evicted instead of refusing.
// -----------------------------------------------------------------

#[tokio::test]
async fn fake_prune_and_create_evicts_the_oldest_unused_client_at_cap() {
    let store = FakeAuthStore::new();
    // None of these are old enough to be pruned by TTL (the cutoff below is
    // before all of them), and none has an auth code — cap-reached eviction
    // is the only way to make room.
    store
        .create_oauth_client(&oauth_client("oldest", "2026-01-01T00:00:00Z"))
        .await
        .unwrap();
    store
        .create_oauth_client(&oauth_client("middle", "2026-02-01T00:00:00Z"))
        .await
        .unwrap();
    store
        .create_oauth_client(&oauth_client("newest", "2026-03-01T00:00:00Z"))
        .await
        .unwrap();

    let candidate = oauth_client("candidate", "2026-04-01T00:00:00Z");
    let outcome = store
        .prune_and_create_oauth_client(&candidate, LOCALDB_CLI_CLIENT_ID, CUTOFF_BEFORE_OLD, 3)
        .await
        .unwrap();

    assert_eq!(outcome, RegisterClientOutcome::Created);
    assert!(
        store.find_oauth_client("oldest").await.unwrap().is_none(),
        "the oldest unused client must be evicted to free the slot"
    );
    assert!(store.find_oauth_client("middle").await.unwrap().is_some());
    assert!(store.find_oauth_client("newest").await.unwrap().is_some());
    assert!(store
        .find_oauth_client("candidate")
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn fake_prune_and_create_evicts_as_many_as_needed_to_reach_the_cap() {
    let store = FakeAuthStore::new();
    // Five unused dynamic clients already past a cap of two: the eviction
    // must remove enough of the oldest that the table lands exactly at the
    // cap once the candidate is inserted — not just the single oldest.
    for (id, created_at) in [
        ("c1", "2026-01-01T00:00:00Z"),
        ("c2", "2026-01-02T00:00:00Z"),
        ("c3", "2026-01-03T00:00:00Z"),
        ("c4", "2026-01-04T00:00:00Z"),
        ("c5", "2026-01-05T00:00:00Z"),
    ] {
        store
            .create_oauth_client(&oauth_client(id, created_at))
            .await
            .unwrap();
    }

    let candidate = oauth_client("candidate", "2026-01-06T00:00:00Z");
    let outcome = store
        .prune_and_create_oauth_client(&candidate, LOCALDB_CLI_CLIENT_ID, CUTOFF_BEFORE_OLD, 2)
        .await
        .unwrap();

    assert_eq!(outcome, RegisterClientOutcome::Created);
    for id in ["c1", "c2", "c3", "c4"] {
        assert!(
            store.find_oauth_client(id).await.unwrap().is_none(),
            "{id} should have been evicted to reach the cap"
        );
    }
    assert!(
        store.find_oauth_client("c5").await.unwrap().is_some(),
        "the newest survivor must remain"
    );
    assert!(store
        .find_oauth_client("candidate")
        .await
        .unwrap()
        .is_some());

    let mut remaining = 0;
    for id in ["c1", "c2", "c3", "c4", "c5", "candidate"] {
        if store.find_oauth_client(id).await.unwrap().is_some() {
            remaining += 1;
        }
    }
    assert_eq!(remaining, 2, "the table must land exactly at the cap");
}

#[tokio::test]
async fn fake_prune_and_create_refuses_without_evicting_when_used_clients_alone_exceed_the_cap() {
    let store = FakeAuthStore::new();
    // Three used clients already over a cap of two: there is no unused
    // client to evict, so the registration must refuse without deleting
    // anything already registered.
    for id in ["used-1", "used-2", "used-3"] {
        store
            .create_oauth_client(&oauth_client(id, OLD_CREATED_AT))
            .await
            .unwrap();
        store.create_auth_code(&auth_code_for(id)).await.unwrap();
    }

    let candidate = oauth_client("candidate", "2026-07-08T00:00:00Z");
    let outcome = store
        .prune_and_create_oauth_client(&candidate, LOCALDB_CLI_CLIENT_ID, CUTOFF_AFTER_OLD, 2)
        .await
        .unwrap();

    assert_eq!(outcome, RegisterClientOutcome::CapReached);
    for id in ["used-1", "used-2", "used-3"] {
        assert!(
            store.find_oauth_client(id).await.unwrap().is_some(),
            "{id} must not be evicted"
        );
    }
    assert!(store
        .find_oauth_client("candidate")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn fake_prune_and_create_never_evicts_a_used_client_even_at_cap() {
    let store = FakeAuthStore::new();
    let used = oauth_client("used", "2026-01-01T00:00:00Z");
    store.create_oauth_client(&used).await.unwrap();
    store
        .create_auth_code(&auth_code_for("used"))
        .await
        .unwrap();
    store
        .create_oauth_client(&oauth_client("unused", "2026-02-01T00:00:00Z"))
        .await
        .unwrap();

    let candidate = oauth_client("candidate", "2026-03-01T00:00:00Z");
    let outcome = store
        .prune_and_create_oauth_client(&candidate, LOCALDB_CLI_CLIENT_ID, CUTOFF_BEFORE_OLD, 2)
        .await
        .unwrap();

    assert_eq!(outcome, RegisterClientOutcome::Created);
    assert!(
        store.find_oauth_client("used").await.unwrap().is_some(),
        "a used client must never be evicted, even though it is the oldest"
    );
    assert!(
        store.find_oauth_client("unused").await.unwrap().is_none(),
        "the only evictable (unused) client must be the one freed"
    );
    assert!(store
        .find_oauth_client("candidate")
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn fake_prune_and_create_never_evicts_the_builtin_client() {
    let store = FakeAuthStore::new();
    // The built-in client's epoch `created_at` would make it the oldest
    // candidate for eviction by age alone if it were not excluded by id.
    store
        .create_oauth_client(&oauth_client(LOCALDB_CLI_CLIENT_ID, "1970-01-01T00:00:00Z"))
        .await
        .unwrap();
    let used = oauth_client("used", "2026-01-01T00:00:00Z");
    store.create_oauth_client(&used).await.unwrap();
    store
        .create_auth_code(&auth_code_for("used"))
        .await
        .unwrap();

    // Cap=1 counts only dynamic clients, so "used" alone already fills it;
    // with no unused dynamic client to evict, this must refuse.
    let candidate = oauth_client("candidate", "2026-02-01T00:00:00Z");
    let outcome = store
        .prune_and_create_oauth_client(&candidate, LOCALDB_CLI_CLIENT_ID, CUTOFF_BEFORE_OLD, 1)
        .await
        .unwrap();

    assert_eq!(outcome, RegisterClientOutcome::CapReached);
    assert!(store
        .find_oauth_client(LOCALDB_CLI_CLIENT_ID)
        .await
        .unwrap()
        .is_some());
    assert!(store.find_oauth_client("used").await.unwrap().is_some());
}

// -----------------------------------------------------------------
// Deleting a user cascades to their `auth_codes` (mirrors the real schema's
// `ON DELETE CASCADE`) — a client whose only completed authorization
// belonged to a deleted user becomes unused again, and therefore prunable/
// evictable. See `store-libsql/src/auth/tests/clients.rs`'s identical test
// for the libsql-backed store.
// -----------------------------------------------------------------

#[tokio::test]
async fn deleting_a_user_cascades_their_auth_codes_so_the_client_they_used_becomes_evictable() {
    let store = FakeAuthStore::new();
    store.create_user(&user("user-1", "alice")).await.unwrap();
    let used = oauth_client("used", OLD_CREATED_AT);
    store.create_oauth_client(&used).await.unwrap();
    store
        .create_auth_code(&auth_code_for("used"))
        .await
        .unwrap();

    // While "used" is still used, it alone fills a cap of 1 and there is no
    // unused dynamic client to evict.
    let candidate_1 = oauth_client("candidate-1", "2026-05-01T00:00:00Z");
    let outcome_1 = store
        .prune_and_create_oauth_client(&candidate_1, LOCALDB_CLI_CLIENT_ID, CUTOFF_AFTER_OLD, 1)
        .await
        .unwrap();
    assert_eq!(outcome_1, RegisterClientOutcome::CapReached);

    assert!(store.delete_user("user-1").await.unwrap());

    // The auth code (and with it, "used"'s used-ness) is gone, so it is now
    // the oldest unused dynamic client and gets evicted to make room.
    let candidate_2 = oauth_client("candidate-2", "2026-05-02T00:00:00Z");
    let outcome_2 = store
        .prune_and_create_oauth_client(&candidate_2, LOCALDB_CLI_CLIENT_ID, CUTOFF_AFTER_OLD, 1)
        .await
        .unwrap();
    assert_eq!(outcome_2, RegisterClientOutcome::Created);
    assert!(
        store.find_oauth_client("used").await.unwrap().is_none(),
        "the client's only auth code was deleted along with its user"
    );
    assert!(store
        .find_oauth_client("candidate-2")
        .await
        .unwrap()
        .is_some());
}

// -----------------------------------------------------------------
// `redeem_open_invite_and_issue_code` (specs/05-surfaces.md §3.1): the
// `FakeAuthStore` counterpart to `store-libsql`'s equivalent tests — the
// OAuth consent page's invite branch only, mint plus first authorization
// code as one transaction, checking `client_id` still exists inside it.
// -----------------------------------------------------------------

fn auth_code_for_client_and_user(client_id: &str, user_id: &str, code_hash: &str) -> AuthCodeRow {
    AuthCodeRow {
        id: format!("code-{code_hash}"),
        client_id: client_id.to_string(),
        user_id: user_id.to_string(),
        code_hash: code_hash.to_string(),
        code_challenge: "challenge".to_string(),
        code_challenge_method: "S256".to_string(),
        redirect_uri: "https://app.example.com/cb".to_string(),
        expires_at: "2099-01-01T00:00:00Z".to_string(),
        consumed_at: None,
        created_at: "2026-06-10T12:00:00Z".to_string(),
        minted_by_family: None,
    }
}

#[tokio::test]
async fn redeem_open_invite_and_issue_code_succeeds_with_a_registered_client() {
    let store = FakeAuthStore::new();
    store
        .create_invite(&invite("i1", "h1", InviteMode::Open))
        .await
        .unwrap();
    store
        .create_oauth_client(&oauth_client("client-1", "2026-06-01T00:00:00Z"))
        .await
        .unwrap();
    let u = user("u1", "newbie");
    let cred = credential("t1", "u1", "hash-cred");
    let code = auth_code_for_client_and_user("client-1", "u1", "code-hash");

    let outcome = store
        .redeem_open_invite_and_issue_code("i1", &u, &[], &cred, LOCALDB_CLI_CLIENT_ID, &code)
        .await
        .unwrap();
    assert_eq!(outcome, RedeemAndIssueCodeOutcome::Issued);
    assert_eq!(store.find_invite("i1").await.unwrap().unwrap().uses, 1);
    assert!(store.get_user("u1").await.unwrap().is_some());
    assert!(store.find_token("t1").await.unwrap().is_some());
    assert!(store
        .find_auth_code_by_hash("code-hash")
        .await
        .unwrap()
        .is_some());
}

/// The built-in client is never a row in `oauth_clients` — the existence
/// check must not refuse it.
#[tokio::test]
async fn redeem_open_invite_and_issue_code_succeeds_with_the_builtin_client() {
    let store = FakeAuthStore::new();
    store
        .create_invite(&invite("i1", "h1", InviteMode::Open))
        .await
        .unwrap();
    let u = user("u1", "newbie");
    let cred = credential("t1", "u1", "hash-cred");
    let code = auth_code_for_client_and_user(LOCALDB_CLI_CLIENT_ID, "u1", "code-hash");

    let outcome = store
        .redeem_open_invite_and_issue_code("i1", &u, &[], &cred, LOCALDB_CLI_CLIENT_ID, &code)
        .await
        .unwrap();
    assert_eq!(outcome, RedeemAndIssueCodeOutcome::Issued);
}

/// The core regression this closes: a `client_id` with no row in
/// `oauth_clients` — evicted, or (as here) simply never registered — must
/// refuse atomically. Nothing commits: not the invite's use, not the user,
/// not the credential, not the code.
#[tokio::test]
async fn redeem_open_invite_and_issue_code_refuses_an_unknown_client_and_commits_nothing() {
    let store = FakeAuthStore::new();
    store
        .create_invite(&invite("i1", "h1", InviteMode::Open))
        .await
        .unwrap();
    let u = user("u1", "newbie");
    let cred = credential("t1", "u1", "hash-cred");
    let code = auth_code_for_client_and_user("evicted-client", "u1", "code-hash");

    let outcome = store
        .redeem_open_invite_and_issue_code("i1", &u, &[], &cred, LOCALDB_CLI_CLIENT_ID, &code)
        .await
        .unwrap();
    assert_eq!(outcome, RedeemAndIssueCodeOutcome::UnknownClient);

    assert_eq!(
        store.find_invite("i1").await.unwrap().unwrap().uses,
        0,
        "an unknown client must not burn the invite's use"
    );
    assert!(store.get_user("u1").await.unwrap().is_none());
    assert!(store.find_token("t1").await.unwrap().is_none());
    assert!(store
        .find_auth_code_by_hash("code-hash")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn redeem_open_invite_and_issue_code_revoked_or_expired_is_not_eligible() {
    let store = FakeAuthStore::new();
    let u = user("u1", "alice");

    let mut revoked = invite("i1", "h1", InviteMode::Open);
    revoked.revoked_at = Some("2026-06-10T12:00:00Z".to_string());
    store.create_invite(&revoked).await.unwrap();
    let cred = credential("t1", "u1", "hash-cred");
    let code = auth_code_for_client_and_user(LOCALDB_CLI_CLIENT_ID, "u1", "code-hash");
    let outcome = store
        .redeem_open_invite_and_issue_code("i1", &u, &[], &cred, LOCALDB_CLI_CLIENT_ID, &code)
        .await
        .unwrap();
    assert_eq!(outcome, RedeemAndIssueCodeOutcome::NotEligible);
    assert!(store.get_user("u1").await.unwrap().is_none());

    let mut expired = invite("i2", "h2", InviteMode::Open);
    expired.expires_at = Some("2000-01-01T00:00:00Z".to_string());
    store.create_invite(&expired).await.unwrap();
    let cred2 = credential("t2", "u1", "hash-cred-2");
    let code2 = auth_code_for_client_and_user(LOCALDB_CLI_CLIENT_ID, "u1", "code-hash-2");
    let outcome = store
        .redeem_open_invite_and_issue_code("i2", &u, &[], &cred2, LOCALDB_CLI_CLIENT_ID, &code2)
        .await
        .unwrap();
    assert_eq!(outcome, RedeemAndIssueCodeOutcome::NotEligible);
    assert!(store.get_user("u1").await.unwrap().is_none());
}
