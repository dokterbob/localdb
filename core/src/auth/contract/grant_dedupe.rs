//! Every path that writes a store grant leaves at most one row per
//! (store, user) pair: `LibsqlAuthStore`'s primary keys on
//! `store_grants(store_id, user_id)` and `invite_store_grants(invite_id,
//! store_id)` guarantee it, and `FakeAuthStore` must not fall back to
//! appending a duplicate. A repeated direct grant keeps the later write's
//! `granted_by`; a redemption or approval grants on behalf of the invite's
//! creator, dated at the new user's creation.

use std::sync::Arc;

use super::invite_fixtures::{credential_for, seed_invite};
use crate::auth::{
    mint_secret, rfc3339_from_now, AccessRequestRow, AccessRequestState, AuthCodeRow, AuthStore,
    InviteMode, InviteRow, RedeemAndIssueCodeOutcome, Role, StoreGrantRow, UserRow,
};
use crate::ids::new_ulid;

fn member(name: &str) -> UserRow {
    UserRow {
        id: new_ulid(),
        name: name.to_string(),
        role: Role::Member,
        created_at: rfc3339_from_now(0),
    }
}

/// An invite naming the shared store twice; the store keeps one entry.
async fn seed_invite_repeating_the_shared_store<S: AuthStore>(
    store: &S,
    mode: InviteMode,
) -> InviteRow {
    let invite = seed_invite(mode, 1, 0, |i| {
        i.store_ids = vec![
            super::SHARED_STORE_ID.to_string(),
            super::SHARED_STORE_ID.to_string(),
        ];
    });
    store.create_invite(&invite).await.unwrap();
    let reloaded = store.find_invite(&invite.id).await.unwrap().unwrap();
    assert_eq!(reloaded.store_ids, vec![super::SHARED_STORE_ID.to_string()]);
    invite
}

async fn assert_one_invite_grant<S: AuthStore>(store: &S, invite: &InviteRow, user: &UserRow) {
    let grants = store.list_grants_for_user(&user.id).await.unwrap();
    assert_eq!(
        grants,
        vec![StoreGrantRow {
            store_id: super::SHARED_STORE_ID.to_string(),
            user_id: user.id.clone(),
            granted_by: invite.created_by.clone(),
            created_at: user.created_at.clone(),
        }],
        "a repeated store must leave one grant, from the invite's creator"
    );
}

pub async fn grant_store_twice_keeps_one_row_from_the_later_grantor<S: AuthStore>(store: Arc<S>) {
    let user = member("grant-dedupe-direct");
    store.create_user(&user).await.unwrap();
    let grant = |granted_by: &str, age: i64| StoreGrantRow {
        store_id: super::SHARED_STORE_ID.to_string(),
        user_id: user.id.clone(),
        granted_by: granted_by.to_string(),
        created_at: rfc3339_from_now(age),
    };
    store
        .grant_store(&grant("first-grantor", -5))
        .await
        .unwrap();
    let second = grant("second-grantor", 0);
    store.grant_store(&second).await.unwrap();

    assert_eq!(
        store.list_grants_for_user(&user.id).await.unwrap(),
        vec![second]
    );
}

pub async fn redeem_open_invite_with_a_repeated_store_leaves_one_row<S: AuthStore>(store: Arc<S>) {
    let invite = seed_invite_repeating_the_shared_store(&*store, InviteMode::Open).await;
    let user = member("grant-dedupe-redeem");
    let credential = credential_for(&user.id);

    assert!(store
        .redeem_open_invite(&invite.id, &user, &credential)
        .await
        .unwrap()
        .is_some());
    assert_one_invite_grant(&*store, &invite, &user).await;
}

pub async fn redeem_open_invite_and_issue_code_with_a_repeated_store_leaves_one_row<
    S: AuthStore,
>(
    store: Arc<S>,
) {
    let invite = seed_invite_repeating_the_shared_store(&*store, InviteMode::Open).await;
    let user = member("grant-dedupe-redeem-code");
    let credential = credential_for(&user.id);
    let code = AuthCodeRow {
        id: new_ulid(),
        client_id: crate::auth::LOCALDB_CLI_CLIENT_ID.to_string(),
        user_id: user.id.clone(),
        code_hash: mint_secret().hash,
        code_challenge: "irrelevant-to-this-case".to_string(),
        code_challenge_method: "S256".to_string(),
        redirect_uri: "http://127.0.0.1:1/cb".to_string(),
        expires_at: rfc3339_from_now(600),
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
            crate::auth::LOCALDB_CLI_CLIENT_ID,
            &code,
        )
        .await
        .unwrap();
    assert_eq!(outcome, RedeemAndIssueCodeOutcome::Issued);
    assert_one_invite_grant(&*store, &invite, &user).await;
}

pub async fn approve_access_request_with_a_repeated_store_leaves_one_row<S: AuthStore>(
    store: Arc<S>,
) {
    let invite = seed_invite_repeating_the_shared_store(&*store, InviteMode::Closed).await;
    let request = AccessRequestRow {
        id: new_ulid(),
        invite_id: invite.id.clone(),
        requested_name: "grant-dedupe-approve".to_string(),
        secret_hash: mint_secret().hash,
        state: AccessRequestState::Pending,
        resulting_user_id: None,
        created_at: rfc3339_from_now(0),
        decided_at: None,
        collected_at: None,
    };
    store.create_access_request(&request).await.unwrap();
    let user = member("grant-dedupe-approve");

    assert!(store
        .approve_access_request(&request.id, &user)
        .await
        .unwrap());
    assert_one_invite_grant(&*store, &invite, &user).await;
}
