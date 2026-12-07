//! Client-binding cases shared by every `AuthStore` implementation: a
//! session's tokens carry the OAuth client that obtained them
//! (`AuthTokenRow::client_id`), only that client can refresh the session,
//! and a refusal on client grounds never rotates or sweeps anything. Reuse
//! of a superseded token is checked before the binding, so it sweeps the
//! family whichever client presents it.

use std::sync::Arc;

use crate::auth::{
    mint_secret, rfc3339_from_now, AuthService, AuthStore, AuthTokenRow, OAuthClientRow,
    RegisterClientOutcome, Role, TokenKind, LOCALDB_CLI_CLIENT_ID,
};
use crate::ids::new_ulid;
use crate::Error;

async fn make_user<S: AuthStore>(svc: &AuthService<S>, name: &str) -> crate::auth::UserRow {
    svc.create_user(name, Role::Admin).await.unwrap()
}

/// Register a dynamic client directly (the real store's `auth_tokens.client_id`
/// is a foreign key, so a token can only name a client that exists).
async fn register_client<S: AuthStore>(store: &S, id: &str, created_at: &str) {
    store
        .create_oauth_client(&OAuthClientRow {
            id: id.to_string(),
            client_name: Some("binding test client".to_string()),
            redirect_uris: vec!["https://app.example.com/cb".to_string()],
            created_at: created_at.to_string(),
        })
        .await
        .unwrap();
}

async fn persisted_client<S: AuthStore>(store: &S, token_id: &str) -> Option<String> {
    store
        .find_token(token_id)
        .await
        .unwrap()
        .expect("token row exists")
        .client_id
}

/// Both tokens of a session, and both replacements of every rotation, are
/// bound to the client that started it.
pub async fn binding_survives_two_rotations<S: AuthStore>(store: Arc<S>) {
    let svc = AuthService::new(store.clone());
    let user = make_user(&svc, "binding-rotations").await;
    let (access, refresh) = svc
        .issue_session(&user.id, LOCALDB_CLI_CLIENT_ID, None)
        .await
        .unwrap();
    let mut ids = vec![access.row.id, refresh.row.id];

    let (access_1, refresh_1) = svc
        .rotate_refresh_token(&refresh.secret, LOCALDB_CLI_CLIENT_ID)
        .await
        .unwrap();
    let (access_2, refresh_2) = svc
        .rotate_refresh_token(&refresh_1.secret, LOCALDB_CLI_CLIENT_ID)
        .await
        .unwrap();
    ids.extend([
        access_1.row.id,
        refresh_1.row.id,
        access_2.row.id,
        refresh_2.row.id.clone(),
    ]);

    for id in &ids {
        assert_eq!(
            persisted_client(&*store, id).await.as_deref(),
            Some(LOCALDB_CLI_CLIENT_ID),
            "every session token stays bound to the client that obtained it"
        );
    }
    assert!(svc.authenticate(&access_2.secret).await.is_ok());
}

/// A refresh naming another client — registered or not — is refused
/// without rotating the token or sweeping its family: the session stays
/// fully usable by the client it belongs to.
pub async fn mismatched_client_refused_without_rotation_or_sweep<S: AuthStore>(store: Arc<S>) {
    let svc = AuthService::new(store.clone());
    register_client(&*store, "binding-other-client", &rfc3339_from_now(0)).await;
    let user = make_user(&svc, "binding-mismatch").await;
    let (access, refresh) = svc
        .issue_session(&user.id, LOCALDB_CLI_CLIENT_ID, None)
        .await
        .unwrap();

    for wrong in ["binding-other-client", "binding-never-registered"] {
        let err = svc
            .rotate_refresh_token(&refresh.secret, wrong)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Unauthorized { .. }));
    }

    let row = store.find_token(&refresh.row.id).await.unwrap().unwrap();
    assert!(
        row.revoked_at.is_none(),
        "a client mismatch must not rotate the refresh token away"
    );
    assert!(
        !store.has_rotation_successor(&refresh.row.id).await.unwrap(),
        "a client mismatch must not mint a replacement"
    );
    assert!(
        svc.authenticate(&access.secret).await.is_ok(),
        "a client mismatch must not sweep the family"
    );
    assert!(svc
        .rotate_refresh_token(&refresh.secret, LOCALDB_CLI_CLIENT_ID)
        .await
        .is_ok());
}

/// Reuse of a superseded refresh token is checked before the client
/// binding: presented under another client, registered or not, it still
/// sweeps the family — `client_id` is public, so a thief can always name
/// the right one, and checking it first would only let a wrong guess skip
/// the sweep.
pub async fn superseded_token_presented_by_another_client_still_sweeps<S: AuthStore>(
    store: Arc<S>,
) {
    let svc = AuthService::new(store.clone());
    register_client(&*store, "binding-thief-client", &rfc3339_from_now(0)).await;
    for (name, wrong) in [
        ("binding-superseded-registered", "binding-thief-client"),
        (
            "binding-superseded-unregistered",
            "binding-never-registered",
        ),
    ] {
        let user = make_user(&svc, name).await;
        let (_access, refresh) = svc
            .issue_session(&user.id, LOCALDB_CLI_CLIENT_ID, None)
            .await
            .unwrap();
        let (access_1, refresh_1) = svc
            .rotate_refresh_token(&refresh.secret, LOCALDB_CLI_CLIENT_ID)
            .await
            .unwrap();

        let err = svc
            .rotate_refresh_token(&refresh.secret, wrong)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Unauthorized { .. }));

        assert!(
            svc.authenticate(&access_1.secret).await.is_err(),
            "reuse under another client must still sweep the family"
        );
        assert!(svc
            .rotate_refresh_token(&refresh_1.secret, LOCALDB_CLI_CLIENT_ID)
            .await
            .is_err());
    }
}

/// A refresh token bound to no client can never be refreshed, by any
/// client, and the refusal leaves it and its family untouched.
pub async fn unbound_refresh_token_refused_without_sweep<S: AuthStore>(store: Arc<S>) {
    let svc = AuthService::new(store.clone());
    let user = make_user(&svc, "binding-unbound").await;
    let family = new_ulid();
    let minted = mint_secret();
    let unbound = AuthTokenRow {
        id: new_ulid(),
        user_id: user.id.clone(),
        kind: TokenKind::Refresh,
        secret_hash: minted.hash,
        expires_at: Some(rfc3339_from_now(3600)),
        last_used_at: None,
        revoked_at: None,
        created_at: rfc3339_from_now(0),
        family_id: Some(family.clone()),
        rotated_from: None,
        minted_by_family: None,
        client_id: None,
    };
    store.insert_token(&unbound).await.unwrap();
    let sibling = mint_secret();
    store
        .insert_token(&AuthTokenRow {
            id: new_ulid(),
            kind: TokenKind::Access,
            secret_hash: sibling.hash,
            ..unbound.clone()
        })
        .await
        .unwrap();

    let err = svc
        .rotate_refresh_token(&minted.secret, LOCALDB_CLI_CLIENT_ID)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized { .. }));

    let row = store.find_token(&unbound.id).await.unwrap().unwrap();
    assert!(row.revoked_at.is_none());
    assert!(
        svc.authenticate(&sibling.secret).await.is_ok(),
        "refusing an unbound refresh token must not sweep its family"
    );
}

/// API keys are obtained by no OAuth client: every way of minting one
/// leaves `client_id` unset, even a key minted under a bound session.
pub async fn api_keys_carry_no_client<S: AuthStore>(store: Arc<S>) {
    let svc = AuthService::new(store.clone());
    let user = make_user(&svc, "binding-api-keys").await;
    let (access, _refresh) = svc
        .issue_session(&user.id, LOCALDB_CLI_CLIENT_ID, None)
        .await
        .unwrap();
    let plain = svc.issue_api_key(&user.id).await.unwrap();
    let derived = svc
        .issue_api_key_minted_by(&user.id, access.row.family_id.clone())
        .await
        .unwrap();

    for id in [&plain.row.id, &derived.row.id] {
        assert_eq!(persisted_client(&*store, id).await, None);
    }
}

/// Deleting a client deletes the tokens bound to it. Pruning an old,
/// never-authorized client is the store's own path to a client delete;
/// a token bound to it (inserted directly, since a client with a session
/// always has an authorization code and so is never pruned in practice)
/// goes with it, while the built-in client's sessions and unbound keys
/// stay.
pub async fn deleting_a_client_deletes_its_tokens<S: AuthStore>(store: Arc<S>) {
    let svc = AuthService::new(store.clone());
    let user = make_user(&svc, "binding-cascade").await;
    register_client(&*store, "binding-doomed-client", "2000-01-01T00:00:00Z").await;
    let minted = mint_secret();
    let doomed = AuthTokenRow {
        id: new_ulid(),
        user_id: user.id.clone(),
        kind: TokenKind::Refresh,
        secret_hash: minted.hash,
        expires_at: Some(rfc3339_from_now(3600)),
        last_used_at: None,
        revoked_at: None,
        created_at: rfc3339_from_now(0),
        family_id: Some(new_ulid()),
        rotated_from: None,
        minted_by_family: None,
        client_id: Some("binding-doomed-client".to_string()),
    };
    store.insert_token(&doomed).await.unwrap();
    let (cli_access, _cli_refresh) = svc
        .issue_session(&user.id, LOCALDB_CLI_CLIENT_ID, None)
        .await
        .unwrap();
    let key = svc.issue_api_key(&user.id).await.unwrap();

    let outcome = store
        .prune_and_create_oauth_client(
            &OAuthClientRow {
                id: "binding-new-client".to_string(),
                client_name: None,
                redirect_uris: vec!["https://app.example.com/cb".to_string()],
                created_at: rfc3339_from_now(0),
            },
            LOCALDB_CLI_CLIENT_ID,
            &rfc3339_from_now(-60),
            1000,
        )
        .await
        .unwrap();
    assert_eq!(outcome, RegisterClientOutcome::Created);
    assert!(store
        .find_oauth_client("binding-doomed-client")
        .await
        .unwrap()
        .is_none());

    assert!(
        store.find_token(&doomed.id).await.unwrap().is_none(),
        "a token bound to a deleted client must be deleted with it"
    );
    assert!(store
        .find_token(&cli_access.row.id)
        .await
        .unwrap()
        .is_some());
    assert!(store.find_token(&key.row.id).await.unwrap().is_some());
}
