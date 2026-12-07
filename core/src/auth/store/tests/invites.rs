use super::*;
use crate::auth::client::LOCALDB_CLI_CLIENT_ID;

// -----------------------------------------------------------------
// redeem_open_invite/redeem_closed_invite: revoked/expired invites and
// credentials minted by a compromised family must be refused with no
// partial state left behind — mirrors store-libsql's equivalent tests.
// -----------------------------------------------------------------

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

// -----------------------------------------------------------------
// `redeem_open_invite_and_issue_code` (specs/05-surfaces.md §3.1): the
// `FakeAuthStore` counterpart to `store-libsql`'s equivalent tests — the
// OAuth consent page's invite branch only, mint plus first authorization
// code as one transaction, checking `client_id` still exists inside it.
// -----------------------------------------------------------------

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
