use super::*;
use crate::auth::client::{RegistrationError, LOCALDB_CLI_CLIENT_ID};
use crate::auth::store::FakeAuthStore;
use crate::auth::token::TOKEN_PREFIX;

fn service() -> AuthService<FakeAuthStore> {
    AuthService::new(Arc::new(FakeAuthStore::new()))
}

/// A permissive `RegistrationPolicy` for tests that aren't themselves
/// exercising the cap/TTL behavior — high enough cap, long enough TTL that
/// ordinary registration tests never trip it.
fn test_registration_policy() -> crate::auth::client::RegistrationPolicy {
    crate::auth::client::RegistrationPolicy::Limited {
        max_dynamic_clients: 1000,
        unused_client_ttl_secs: 86400,
    }
}

/// A store row with id `store-{name}`: tests key grants on the id and
/// show the name only in messages, so the two are deliberately distinct.
fn store_row(name: &str, visibility: StoreVisibility) -> crate::StoreRow {
    crate::StoreRow {
        id: format!("store-{name}"),
        name: name.to_string(),
        visibility,
        backend: "libsql".to_string(),
        indexing_policy: "{}".to_string(),
        policy_version: "v1".to_string(),
        created_at: "2026-06-10T12:00:00Z".to_string(),
    }
}

async fn make_open_invite(svc: &AuthService<FakeAuthStore>, max_uses: u32) -> IssuedInvite {
    svc.create_invite(
        InviteMode::Open,
        &[store_row("docs", StoreVisibility::Shared)],
        max_uses,
        None,
        "admin-1",
    )
    .await
    .unwrap()
}

async fn make_closed_invite(svc: &AuthService<FakeAuthStore>, max_uses: u32) -> IssuedInvite {
    svc.create_invite(
        InviteMode::Closed,
        &[store_row("docs", StoreVisibility::Shared)],
        max_uses,
        None,
        "admin-1",
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn issued_token_debug_redacts_the_secret() {
    let svc = service();
    let user = svc.create_user("redact-token", Role::Member).await.unwrap();
    let issued = svc.issue_api_key(&user.id).await.unwrap();
    let debugged = format!("{issued:?}");
    assert!(!debugged.contains(&issued.secret));
    assert!(debugged.contains("<redacted>"));
}

#[tokio::test]
async fn issued_invite_debug_redacts_the_secret() {
    let svc = service();
    let issued = make_open_invite(&svc, 1).await;
    let debugged = format!("{issued:?}");
    assert!(!debugged.contains(&issued.secret));
    assert!(debugged.contains("<redacted>"));
}

#[tokio::test]
async fn issued_auth_code_debug_redacts_the_secret() {
    let svc = service();
    let user = svc.create_user("redact-code", Role::Member).await.unwrap();
    let (_verifier, challenge) = crate::auth::generate_pkce_pair();
    let issued = svc
        .issue_auth_code(
            LOCALDB_CLI_CLIENT_ID,
            &user.id,
            "http://127.0.0.1:1/cb",
            &challenge,
            None,
        )
        .await
        .unwrap();
    let debugged = format!("{issued:?}");
    assert!(!debugged.contains(&issued.secret));
    assert!(debugged.contains("<redacted>"));
}

mod auth_codes;
mod bootstrap;
mod clients;
mod invites;
mod invites_authorize;
mod store_identity;
mod tokens;
mod user_names;
mod users_and_grants;
