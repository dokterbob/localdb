use super::*;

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
        client_id: None,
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
        client_id: None,
    };

    store.poison_next_insert_token().await;
    assert!(store.insert_token(&token).await.is_err());
    assert!(store.find_token("t1").await.unwrap().is_none());

    // Single-shot: the next call behaves normally.
    store.insert_token(&token).await.unwrap();
    assert!(store.find_token("t1").await.unwrap().is_some());
}
