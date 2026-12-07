use super::*;

#[test]
fn first_unused_name_returns_base_when_free() {
    assert_eq!(first_unused_name("admin", |_| false), "admin");
}

#[test]
fn first_unused_name_skips_taken_suffixes() {
    let taken = ["admin", "admin-2", "admin-3"];
    assert_eq!(
        first_unused_name("admin", |n| taken.contains(&n)),
        "admin-4"
    );
}

#[tokio::test]
async fn begin_bootstrap_picks_an_unused_name_when_admin_is_taken() {
    let store = FakeAuthStore::new();
    store.create_user(&user("m1", "admin")).await.unwrap();

    let bootstrapped = store.begin_bootstrap(&admin("a1", "admin")).await.unwrap();
    assert_eq!(bootstrapped.name, "admin-2");
    assert_eq!(store.get_user("a1").await.unwrap().unwrap().name, "admin-2");
}

#[tokio::test]
async fn create_user_rejects_duplicate_name() {
    let store = FakeAuthStore::new();
    store.create_user(&user("u1", "alice")).await.unwrap();
    let err = store.create_user(&user("u2", "alice")).await.unwrap_err();
    assert!(matches!(err, Error::InvalidRequest { .. }));
}

// -----------------------------------------------------------------
// Atomic last-admin guard at the store level
// -----------------------------------------------------------------

#[tokio::test]
async fn try_delete_user_unless_last_admin_refuses_the_sole_admin() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "only-admin")).await.unwrap();

    assert!(!store.try_delete_user_unless_last_admin("a1").await.unwrap());
    assert!(store.get_user("a1").await.unwrap().is_some());
}

#[tokio::test]
async fn try_delete_user_unless_last_admin_succeeds_with_another_admin() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "admin1")).await.unwrap();
    store.create_user(&admin("a2", "admin2")).await.unwrap();

    assert!(store.try_delete_user_unless_last_admin("a1").await.unwrap());
    assert!(store.get_user("a1").await.unwrap().is_none());
    assert!(store.get_user("a2").await.unwrap().is_some());
}

#[tokio::test]
async fn try_delete_user_unless_last_admin_allows_deleting_a_member() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "solo-admin")).await.unwrap();
    store.create_user(&user("m1", "some-member")).await.unwrap();

    // The guard only ever blocks dropping the *admin* count to zero —
    // deleting a member is unaffected even with only one admin present.
    assert!(store.try_delete_user_unless_last_admin("m1").await.unwrap());
    assert!(store.get_user("m1").await.unwrap().is_none());
}

#[tokio::test]
async fn try_delete_user_unless_last_admin_cascades_tokens_and_grants() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "admin1")).await.unwrap();
    store.create_user(&admin("a2", "admin2")).await.unwrap();
    store
        .insert_token(&AuthTokenRow {
            id: "t1".to_string(),
            user_id: "a1".to_string(),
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
        })
        .await
        .unwrap();
    store
        .grant_store(&StoreGrantRow {
            store_id: "store-docs".to_string(),
            user_id: "a1".to_string(),
            granted_by: "a2".to_string(),
            created_at: "2026-06-10T12:00:00Z".to_string(),
        })
        .await
        .unwrap();

    assert!(store.try_delete_user_unless_last_admin("a1").await.unwrap());
    assert!(store.list_tokens_for_user("a1").await.unwrap().is_empty());
    assert!(store.list_grants_for_user("a1").await.unwrap().is_empty());
}

#[tokio::test]
async fn try_demote_user_unless_last_admin_refuses_the_sole_admin() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "only-admin")).await.unwrap();

    assert_eq!(
        store.try_demote_user_unless_last_admin("a1").await.unwrap(),
        DemoteOutcome::LastAdmin
    );
    let reloaded = store.get_user("a1").await.unwrap().unwrap();
    assert_eq!(reloaded.role, Role::Admin);
}

#[tokio::test]
async fn try_demote_user_unless_last_admin_succeeds_with_another_admin() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "admin1")).await.unwrap();
    store.create_user(&admin("a2", "admin2")).await.unwrap();

    assert_eq!(
        store.try_demote_user_unless_last_admin("a1").await.unwrap(),
        DemoteOutcome::Done
    );
    let reloaded = store.get_user("a1").await.unwrap().unwrap();
    assert_eq!(reloaded.role, Role::Member);
    // The remaining admin is unaffected.
    let a2 = store.get_user("a2").await.unwrap().unwrap();
    assert_eq!(a2.role, Role::Admin);
}

#[tokio::test]
async fn try_demote_user_unless_last_admin_is_a_noop_done_on_a_member() {
    let store = FakeAuthStore::new();
    store.create_user(&admin("a1", "solo-admin")).await.unwrap();
    store.create_user(&user("m1", "some-member")).await.unwrap();

    // `m1` is already a member — the guarded write's "already a member"
    // branch matches, so this reports `Done` (a no-op success), not a
    // last-admin refusal and not a second, unguarded write.
    assert_eq!(
        store.try_demote_user_unless_last_admin("m1").await.unwrap(),
        DemoteOutcome::Done
    );
}

#[tokio::test]
async fn try_demote_user_unless_last_admin_reports_not_found_for_unknown_id() {
    let store = FakeAuthStore::new();
    assert_eq!(
        store
            .try_demote_user_unless_last_admin("nope")
            .await
            .unwrap(),
        DemoteOutcome::NotFound
    );
}

#[tokio::test]
async fn count_users_reflects_inserts() {
    let store = FakeAuthStore::new();
    assert_eq!(store.count_users().await.unwrap(), 0);
    store.create_user(&user("u1", "alice")).await.unwrap();
    assert_eq!(store.count_users().await.unwrap(), 1);
}

// -----------------------------------------------------------------
// `admin_exists` must key off role, not mere presence.
// -----------------------------------------------------------------

#[tokio::test]
async fn admin_exists_is_false_with_zero_users() {
    let store = FakeAuthStore::new();
    assert!(!store.admin_exists().await.unwrap());
}

#[tokio::test]
async fn admin_exists_is_false_with_only_member_users() {
    let store = FakeAuthStore::new();
    store.create_user(&user("m1", "some-member")).await.unwrap();
    assert!(!store.admin_exists().await.unwrap());
}

#[tokio::test]
async fn admin_exists_is_true_once_an_admin_is_present() {
    let store = FakeAuthStore::new();
    store.create_user(&user("m1", "some-member")).await.unwrap();
    store.create_user(&admin("a1", "an-admin")).await.unwrap();
    assert!(store.admin_exists().await.unwrap());
}
