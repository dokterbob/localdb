use super::*;

// ---------------------------------------------------------------------
// OAuth2 authorization codes
// ---------------------------------------------------------------------

fn make_auth_code(id: &str, user_id: &str, code_hash: &str) -> AuthCodeRow {
    AuthCodeRow {
        id: id.to_string(),
        client_id: "localdb-cli".to_string(),
        user_id: user_id.to_string(),
        code_hash: code_hash.to_string(),
        code_challenge: "challenge-value".to_string(),
        code_challenge_method: "S256".to_string(),
        redirect_uri: "http://127.0.0.1:1234/callback".to_string(),
        expires_at: "2026-06-10T12:10:00Z".to_string(),
        consumed_at: None,
        created_at: "2026-06-10T12:00:00Z".to_string(),
        minted_by_family: None,
        issued_family_id: None,
    }
}

#[tokio::test]
async fn create_and_find_auth_code_round_trips() {
    let (_dir, _backend, store) = make_store().await;
    store
        .create_user(&make_user("u1", "alice", Role::Admin))
        .await
        .unwrap();
    let code = make_auth_code("c1", "u1", "code-hash-1");
    store.create_auth_code(&code).await.unwrap();

    let found = store
        .find_auth_code_by_hash("code-hash-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found, code);
    assert!(store
        .find_auth_code_by_hash("nope")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn auth_code_minted_by_family_round_trips() {
    let (_dir, _backend, store) = make_store().await;
    store
        .create_user(&make_user("u1", "alice", Role::Admin))
        .await
        .unwrap();
    let mut code = make_auth_code("c1", "u1", "code-hash-ancestry");
    code.minted_by_family = Some("fam-1".to_string());
    store.create_auth_code(&code).await.unwrap();

    let found = store
        .find_auth_code_by_hash("code-hash-ancestry")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.minted_by_family, Some("fam-1".to_string()));
}

#[tokio::test]
async fn consume_auth_code_marks_consumed_once() {
    let (_dir, _backend, store) = make_store().await;
    store
        .create_user(&make_user("u1", "alice", Role::Admin))
        .await
        .unwrap();
    let mut code = make_auth_code("c1", "u1", "code-hash-1");
    code.expires_at = localdb_core::auth::rfc3339_from_now(600);
    store.create_auth_code(&code).await.unwrap();

    let before = localdb_core::auth::rfc3339_from_now(0);
    assert!(store.consume_auth_code("c1", "fam-1").await.unwrap());
    let found = store
        .find_auth_code_by_hash("code-hash-1")
        .await
        .unwrap()
        .unwrap();
    let consumed_at = found.consumed_at.expect("the code is marked consumed");
    assert!(
        consumed_at >= before,
        "consumed_at is the store's own clock"
    );

    // Second consume is a no-op (already consumed) — the atomic "consume
    // iff unconsumed" guard `AuthService::redeem_auth_code` relies on.
    assert!(!store.consume_auth_code("c1", "fam-1").await.unwrap());
}

/// Expiry is judged against the store's clock read under the writer, so an
/// already-expired code is refused and left unmarked.
#[tokio::test]
async fn consume_auth_code_refuses_an_expired_code() {
    let (_dir, _backend, store) = make_store().await;
    store
        .create_user(&make_user("u1", "alice", Role::Admin))
        .await
        .unwrap();
    let mut code = make_auth_code("c1", "u1", "code-hash-1");
    code.expires_at = localdb_core::auth::rfc3339_from_now(-1);
    store.create_auth_code(&code).await.unwrap();

    assert!(!store.consume_auth_code("c1", "fam-1").await.unwrap());
    let found = store
        .find_auth_code_by_hash("code-hash-1")
        .await
        .unwrap()
        .unwrap();
    assert!(found.consumed_at.is_none());
}

#[tokio::test]
async fn consume_auth_code_missing_returns_false() {
    let (_dir, _backend, store) = make_store().await;
    assert!(!store.consume_auth_code("nope", "fam-1").await.unwrap());
}

#[tokio::test]
async fn auth_code_cascades_on_user_delete() {
    let (_dir, _backend, store) = make_store().await;
    store
        .create_user(&make_user("u1", "alice", Role::Admin))
        .await
        .unwrap();
    let code = make_auth_code("c1", "u1", "code-hash-1");
    store.create_auth_code(&code).await.unwrap();

    store.delete_user("u1").await.unwrap();

    assert!(
        store
            .find_auth_code_by_hash("code-hash-1")
            .await
            .unwrap()
            .is_none(),
        "auth codes must cascade-delete when their user is removed"
    );
}
