//! What a store deletion does to the invites and grants that name it, as
//! `AuthService` sees it. `FakeAuthStore::drop_store` stands in for the real
//! schema's `ON DELETE CASCADE` from `stores(id)`.

use super::*;

#[tokio::test]
async fn an_invite_whose_stores_are_all_gone_redeems_and_reports_no_grants() {
    let svc = service();
    let docs = store_row("docs", StoreVisibility::Shared);
    let issued = svc
        .create_invite(
            InviteMode::Open,
            std::slice::from_ref(&docs),
            1,
            None,
            "admin-1",
        )
        .await
        .unwrap();
    svc.store.drop_store(&docs.id).await;

    let RedeemOutcome::Open { user, grants, .. } = svc
        .redeem_invite(&issued.secret, "late-joiner")
        .await
        .unwrap()
    else {
        panic!("an open invite must redeem as RedeemOutcome::Open");
    };
    assert!(grants.is_empty());
    assert!(svc
        .store
        .list_grants_for_user(&user.id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_deleted_store_drops_out_of_an_invite_and_the_rest_are_still_granted() {
    let svc = service();
    let docs = store_row("docs", StoreVisibility::Shared);
    let notes = store_row("notes", StoreVisibility::Shared);
    let issued = svc
        .create_invite(
            InviteMode::Closed,
            &[notes.clone(), docs.clone(), docs.clone()],
            1,
            None,
            "admin-1",
        )
        .await
        .unwrap();
    assert_eq!(
        issued.row.store_ids,
        vec![docs.id.clone(), notes.id.clone()]
    );
    svc.store.drop_store(&docs.id).await;
    assert_eq!(
        svc.store
            .find_invite(&issued.row.id)
            .await
            .unwrap()
            .unwrap()
            .store_ids,
        vec![notes.id.clone()]
    );

    let RedeemOutcome::Closed { request_id, .. } = svc
        .redeem_invite(&issued.secret, "requester")
        .await
        .unwrap()
    else {
        panic!("a closed invite must redeem as RedeemOutcome::Closed");
    };
    let user = svc.approve_request(&request_id).await.unwrap();
    let granted: Vec<String> = svc
        .store
        .list_grants_for_user(&user.id)
        .await
        .unwrap()
        .into_iter()
        .map(|g| g.store_id)
        .collect();
    assert_eq!(granted, vec![notes.id]);
}

#[tokio::test]
async fn dropping_a_store_removes_its_grants() {
    let svc = service();
    let docs = store_row("docs", StoreVisibility::Shared);
    let user = svc.create_user("granted", Role::Member).await.unwrap();
    svc.grant_store(&docs, &user.id, "admin-1").await.unwrap();
    svc.store.drop_store(&docs.id).await;

    let key = svc.issue_api_key(&user.id).await.unwrap();
    let principal = svc.authenticate(&key.secret).await.unwrap();
    assert!(!principal.can_read_store(&docs.id, StoreVisibility::Shared));
}
