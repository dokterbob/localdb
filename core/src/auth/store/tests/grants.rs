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

/// A store named more than once — a request repeating a store name — is
/// reported once: refs are one per distinct store id, as persisted.
#[test]
fn resolve_store_refs_reports_each_store_once() {
    let docs = crate::auth::contract::shared_store();
    let mut notes = crate::auth::contract::shared_store();
    notes.id = "store-notes".to_string();
    notes.name = "notes".to_string();
    let stores = [docs.clone(), notes.clone(), docs.clone()];
    let ids = vec![docs.id.clone(), notes.id.clone()];

    let refs = resolve_store_refs(&ids, &stores);

    assert_eq!(
        refs,
        vec![
            StoreRef {
                id: docs.id,
                name: docs.name,
            },
            StoreRef {
                id: notes.id,
                name: notes.name,
            },
        ]
    );
}
