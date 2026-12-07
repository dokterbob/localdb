//! Grants and invites reference stores by id, with `ON DELETE CASCADE`:
//! deleting a store takes its grants and its invite entries with it, and a
//! store later created under the same name has a new id that nothing old
//! points at.

use super::*;

fn invite_for(id: &str, mode: InviteMode, store_ids: &[&str]) -> InviteRow {
    InviteRow {
        id: id.to_string(),
        token_hash: format!("hash-{id}"),
        mode,
        store_ids: store_ids.iter().map(|s| s.to_string()).collect(),
        max_uses: 5,
        uses: 0,
        expires_at: None,
        revoked_at: None,
        created_by: "admin-1".to_string(),
        created_at: "2026-06-10T12:00:00Z".to_string(),
    }
}

fn grant(store_id: &str, user_id: &str) -> StoreGrantRow {
    StoreGrantRow {
        store_id: store_id.to_string(),
        user_id: user_id.to_string(),
        granted_by: "admin-1".to_string(),
        created_at: "2026-06-10T12:00:00Z".to_string(),
    }
}

#[tokio::test]
async fn deleting_a_store_removes_its_grants_and_invite_entries() {
    let (_dir, backend, store) = make_store().await;
    let docs = insert_store_row(&backend, "docs").await;
    let notes = insert_store_row(&backend, "notes").await;
    store
        .create_user(&make_user("u1", "bob", Role::Member))
        .await
        .unwrap();
    store.grant_store(&grant(&docs.id, "u1")).await.unwrap();
    store.grant_store(&grant(&notes.id, "u1")).await.unwrap();
    store
        .create_invite(&invite_for("i1", InviteMode::Open, &[&docs.id, &notes.id]))
        .await
        .unwrap();

    assert!(backend.delete_store(&docs.id).await.unwrap());

    assert_eq!(
        store.list_grants_for_user("u1").await.unwrap(),
        vec![grant(&notes.id, "u1")]
    );
    assert!(store
        .list_grants_for_store(&docs.id)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        store.find_invite("i1").await.unwrap().unwrap().store_ids,
        vec![notes.id.clone()],
        "the deleted store must drop out of the pending invite"
    );
}

#[tokio::test]
async fn an_open_invite_whose_stores_are_all_gone_redeems_and_grants_nothing() {
    let (_dir, backend, store) = make_store().await;
    let docs = insert_store_row(&backend, "docs").await;
    store
        .create_invite(&invite_for("i1", InviteMode::Open, &[&docs.id]))
        .await
        .unwrap();
    assert!(backend.delete_store(&docs.id).await.unwrap());

    let user = make_user("u1", "alice", Role::Member);
    let credential = make_token("t1", "u1", TokenKind::ApiKey, "hash-cred");
    assert!(store
        .redeem_open_invite("i1", &user, &credential)
        .await
        .unwrap()
        .is_some());
    assert!(store.get_user("u1").await.unwrap().is_some());
    assert!(store.list_grants_for_user("u1").await.unwrap().is_empty());
}

#[tokio::test]
async fn a_closed_invite_whose_stores_are_all_gone_approves_and_grants_nothing() {
    let (_dir, backend, store) = make_store().await;
    let docs = insert_store_row(&backend, "docs").await;
    store
        .create_invite(&invite_for("i1", InviteMode::Closed, &[&docs.id]))
        .await
        .unwrap();
    store
        .create_access_request(&AccessRequestRow {
            id: "ar1".to_string(),
            invite_id: "i1".to_string(),
            requested_name: "carol".to_string(),
            secret_hash: "req-hash".to_string(),
            state: AccessRequestState::Pending,
            resulting_user_id: None,
            created_at: "2026-06-10T12:00:00Z".to_string(),
            decided_at: None,
            collected_at: None,
        })
        .await
        .unwrap();
    assert!(backend.delete_store(&docs.id).await.unwrap());

    let user = make_user("u1", "carol", Role::Member);
    assert!(store.approve_access_request("ar1", &user).await.unwrap());
    assert!(store.list_grants_for_user("u1").await.unwrap().is_empty());
}

/// The case the old name-keyed schema got wrong: a store deleted and then
/// recreated under the same name is a different store, and neither a grant
/// nor an invite made for the old one reaches it.
#[tokio::test]
async fn a_store_recreated_under_the_same_name_is_unreachable_via_old_grants_and_invites() {
    let (_dir, backend, store) = make_store().await;
    let old_docs = insert_store_row(&backend, "docs").await;
    let store = std::sync::Arc::new(store);
    let svc = localdb_core::auth::AuthService::new(store.clone());
    let admin = svc.create_user("admin", Role::Admin).await.unwrap();
    let member = svc.create_user("bob", Role::Member).await.unwrap();
    svc.grant_store(&old_docs, &member.id, &admin.id)
        .await
        .unwrap();
    let invite = svc
        .create_invite(
            InviteMode::Open,
            std::slice::from_ref(&old_docs),
            1,
            None,
            &admin.id,
        )
        .await
        .unwrap();

    assert!(backend.delete_store(&old_docs.id).await.unwrap());
    let new_docs = StoreRow {
        id: "store-docs-recreated".to_string(),
        ..old_docs.clone()
    };
    backend.upsert_store(&new_docs).await.unwrap();

    let key = svc.issue_api_key(&member.id).await.unwrap();
    let old_member = svc.authenticate(&key.secret).await.unwrap();
    assert!(!old_member.can_read_store(&new_docs.id, StoreVisibility::Shared));

    let localdb_core::auth::RedeemOutcome::Open {
        user,
        grants,
        credential,
    } = svc.redeem_invite(&invite.secret, "carol").await.unwrap()
    else {
        panic!("an open invite must redeem as RedeemOutcome::Open");
    };
    assert!(grants.is_empty(), "the old invite must grant nothing");
    assert!(store
        .list_grants_for_user(&user.id)
        .await
        .unwrap()
        .is_empty());
    let redeemer = svc.authenticate(&credential.secret).await.unwrap();
    assert!(!redeemer.can_read_store(&new_docs.id, StoreVisibility::Shared));
}
