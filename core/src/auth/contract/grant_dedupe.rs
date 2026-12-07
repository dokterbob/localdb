//! Every path that writes a store grant leaves at most one row per
//! (store, user) pair, and a repeated pair keeps the later write's
//! `granted_by`: `LibsqlAuthStore`'s primary key on the pair upserts, and
//! `FakeAuthStore` must not fall back to appending a duplicate.

use std::sync::Arc;

use super::invite_fixtures::{credential_for, seed_invite};
use crate::auth::{
    mint_secret, rfc3339_from_now, AccessRequestRow, AccessRequestState, AuthCodeRow, AuthStore,
    InviteMode, RedeemAndIssueCodeOutcome, Role, StoreGrantRow, UserRow,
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

/// Two grants for the same (store, user) pair, from different grantors.
fn repeated_grants(user_id: &str) -> [StoreGrantRow; 2] {
    let grant = |granted_by: &str, age: i64| StoreGrantRow {
        store_name: super::SHARED_STORE_NAME.to_string(),
        user_id: user_id.to_string(),
        granted_by: granted_by.to_string(),
        created_at: rfc3339_from_now(age),
    };
    [grant("first-grantor", -5), grant("second-grantor", 0)]
}

async fn assert_one_grant_from_second_grantor<S: AuthStore>(store: &S, user_id: &str) {
    let grants = store.list_grants_for_user(user_id).await.unwrap();
    assert_eq!(
        grants.len(),
        1,
        "a repeated (store, user) pair must leave one row"
    );
    assert_eq!(grants[0].store_name, super::SHARED_STORE_NAME);
    assert_eq!(grants[0].granted_by, "second-grantor");
}

pub async fn redeem_open_invite_with_a_repeated_grant_leaves_one_row<S: AuthStore>(store: Arc<S>) {
    let invite = seed_invite(InviteMode::Open, 1, 0, |_| {});
    store.create_invite(&invite).await.unwrap();
    let user = member("grant-dedupe-redeem");
    let credential = credential_for(&user.id);

    assert!(store
        .redeem_open_invite(&invite.id, &user, &repeated_grants(&user.id), &credential)
        .await
        .unwrap());
    assert_one_grant_from_second_grantor(&*store, &user.id).await;
}

pub async fn redeem_open_invite_and_issue_code_with_a_repeated_grant_leaves_one_row<
    S: AuthStore,
>(
    store: Arc<S>,
) {
    let invite = seed_invite(InviteMode::Open, 1, 0, |_| {});
    store.create_invite(&invite).await.unwrap();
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
    };

    let outcome = store
        .redeem_open_invite_and_issue_code(
            &invite.id,
            &user,
            &repeated_grants(&user.id),
            &credential,
            crate::auth::LOCALDB_CLI_CLIENT_ID,
            &code,
        )
        .await
        .unwrap();
    assert_eq!(outcome, RedeemAndIssueCodeOutcome::Issued);
    assert_one_grant_from_second_grantor(&*store, &user.id).await;
}

pub async fn approve_access_request_with_a_repeated_grant_leaves_one_row<S: AuthStore>(
    store: Arc<S>,
) {
    let invite = seed_invite(InviteMode::Closed, 1, 0, |_| {});
    store.create_invite(&invite).await.unwrap();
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
        .approve_access_request(&request.id, &user, &repeated_grants(&user.id))
        .await
        .unwrap());
    assert_one_grant_from_second_grantor(&*store, &user.id).await;
}
