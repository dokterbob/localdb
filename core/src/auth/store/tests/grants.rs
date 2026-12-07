use super::*;

#[tokio::test]
async fn revoke_store_grant_returns_false_when_absent() {
    let store = FakeAuthStore::new();
    assert!(!store.revoke_store_grant("store-docs", "u1").await.unwrap());
}

#[tokio::test]
async fn grant_store_is_idempotent_per_store_user_pair() {
    let store = FakeAuthStore::new();
    let grant = StoreGrantRow {
        store_id: "store-docs".to_string(),
        user_id: "u1".to_string(),
        granted_by: "admin".to_string(),
        created_at: "2026-06-10T12:00:00Z".to_string(),
    };
    store.grant_store(&grant).await.unwrap();
    store.grant_store(&grant).await.unwrap();
    let grants = store.list_grants_for_user("u1").await.unwrap();
    assert_eq!(grants.len(), 1, "re-granting must not duplicate the row");
}
