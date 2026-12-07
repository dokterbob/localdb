//! Direct `AuthStore::redeem_open_invite` cases for the store-level
//! eligibility guard (revoked/expired/exhausted), plus `list_invites`
//! coverage.
//!
//! `AuthService::redeem_invite` already checks revocation and expiry
//! itself before ever calling `redeem_open_invite` — an exhausted invite is
//! the only one of the three `AuthService` can't pre-filter (it has no
//! cheap way to know `uses == max_uses` without the same atomic read the
//! store performs), so only that path is reachable through the service.
//! These call the store method directly so all three guards are actually
//! exercised at the layer that enforces them.

use std::sync::Arc;

use super::invite_fixtures::{credential_for, seed_invite};
use crate::auth::{
    mint_secret, rfc3339_from_now, AuthCodeRow, AuthStore, AuthTokenRow, InviteMode,
    RedeemAndIssueCodeOutcome, Role, UserRow, LOCALDB_CLI_CLIENT_ID,
};
use crate::ids::new_ulid;

fn redemption_args(name: &str) -> (UserRow, AuthTokenRow) {
    let user = UserRow {
        id: new_ulid(),
        name: name.to_string(),
        role: Role::Member,
        created_at: rfc3339_from_now(0),
    };
    let credential = credential_for(&user.id);
    (user, credential)
}

pub async fn redeem_open_invite_direct_on_revoked_invite_is_refused<S: AuthStore>(store: Arc<S>) {
    let invite = seed_invite(InviteMode::Open, 5, 0, |i| {
        i.revoked_at = Some(rfc3339_from_now(0));
    });
    store.create_invite(&invite).await.unwrap();
    let (user, credential) = redemption_args("invites-open-store-revoked");

    let granted = store
        .redeem_open_invite(&invite.id, &user, &credential)
        .await
        .unwrap();
    assert!(granted.is_none());
    assert!(store.get_user(&user.id).await.unwrap().is_none());
    let reloaded = store.find_invite(&invite.id).await.unwrap().unwrap();
    assert_eq!(
        reloaded.uses, 0,
        "a refused redemption must not consume a use"
    );
}

pub async fn redeem_open_invite_direct_on_expired_invite_is_refused<S: AuthStore>(store: Arc<S>) {
    let invite = seed_invite(InviteMode::Open, 5, 0, |i| {
        i.expires_at = Some(rfc3339_from_now(-3600));
    });
    store.create_invite(&invite).await.unwrap();
    let (user, credential) = redemption_args("invites-open-store-expired");

    let granted = store
        .redeem_open_invite(&invite.id, &user, &credential)
        .await
        .unwrap();
    assert!(granted.is_none());
    assert!(store.get_user(&user.id).await.unwrap().is_none());
    let reloaded = store.find_invite(&invite.id).await.unwrap().unwrap();
    assert_eq!(reloaded.uses, 0);
}

pub async fn redeem_open_invite_direct_on_exhausted_invite_is_refused<S: AuthStore>(store: Arc<S>) {
    let invite = seed_invite(InviteMode::Open, 2, 2, |_| {});
    store.create_invite(&invite).await.unwrap();
    let (user, credential) = redemption_args("invites-open-store-exhausted");

    let granted = store
        .redeem_open_invite(&invite.id, &user, &credential)
        .await
        .unwrap();
    assert!(granted.is_none());
    assert!(store.get_user(&user.id).await.unwrap().is_none());
    let reloaded = store.find_invite(&invite.id).await.unwrap().unwrap();
    assert_eq!(
        reloaded.uses, 2,
        "an exhausted invite's uses must not change"
    );
}

pub async fn list_invites_returns_every_invite<S: AuthStore>(store: Arc<S>) {
    let a = seed_invite(InviteMode::Open, 1, 0, |_| {});
    let b = seed_invite(InviteMode::Closed, 1, 0, |_| {});
    store.create_invite(&a).await.unwrap();
    store.create_invite(&b).await.unwrap();

    let listed = store.list_invites().await.unwrap();
    assert!(listed.iter().any(|i| i.id == a.id));
    assert!(listed.iter().any(|i| i.id == b.id));
}

/// Both open-redemption paths refuse a credential the real token insert
/// would refuse — one whose own session family is compromised, or one
/// bound to a client that does not exist — and refuse it before anything
/// commits: no use spent, no user created, no code issued.
pub async fn redeem_open_invite_direct_refuses_an_uninsertable_credential<S: AuthStore>(
    store: Arc<S>,
) {
    let compromised = new_ulid();
    store.revoke_compromised_family(&compromised).await.unwrap();
    let cases = [
        ("compromised-family", Some(compromised), None),
        (
            "unknown-client",
            None,
            Some("never-registered-client".to_string()),
        ),
    ];
    for (label, family_id, client_id) in cases {
        let spoil = |credential: &mut AuthTokenRow| {
            credential.family_id = family_id.clone();
            credential.client_id = client_id.clone();
        };
        let invite = seed_invite(InviteMode::Open, 5, 0, |_| {});
        store.create_invite(&invite).await.unwrap();

        let (user, mut credential) = redemption_args(&format!("invites-open-store-{label}"));
        spoil(&mut credential);
        assert!(
            store
                .redeem_open_invite(&invite.id, &user, &credential)
                .await
                .is_err(),
            "redeem_open_invite must refuse a {label} credential"
        );

        let (user, mut credential) = redemption_args(&format!("invites-open-code-{label}"));
        spoil(&mut credential);
        let code = AuthCodeRow {
            id: new_ulid(),
            client_id: LOCALDB_CLI_CLIENT_ID.to_string(),
            user_id: user.id.clone(),
            code_hash: mint_secret().hash,
            code_challenge: "challenge".to_string(),
            code_challenge_method: "S256".to_string(),
            redirect_uri: "http://127.0.0.1:1/cb".to_string(),
            expires_at: rfc3339_from_now(60),
            consumed_at: None,
            created_at: rfc3339_from_now(0),
            minted_by_family: None,
            issued_family_id: None,
        };
        let outcome = store
            .redeem_open_invite_and_issue_code(
                &invite.id,
                &user,
                &credential,
                LOCALDB_CLI_CLIENT_ID,
                &code,
            )
            .await;
        assert!(
            !matches!(outcome, Ok(RedeemAndIssueCodeOutcome::Issued)),
            "redeem_open_invite_and_issue_code must refuse a {label} credential"
        );
        assert!(store.get_user(&user.id).await.unwrap().is_none());
        assert!(store
            .find_auth_code_by_hash(&code.code_hash)
            .await
            .unwrap()
            .is_none());

        let reloaded = store.find_invite(&invite.id).await.unwrap().unwrap();
        assert_eq!(
            reloaded.uses, 0,
            "a refused redemption must not spend a use"
        );
    }
}
