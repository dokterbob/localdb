use super::*;

#[tokio::test]
async fn try_decide_access_request_transitions_pending_once() {
    let store = FakeAuthStore::new();
    store
        .create_access_request(&access_request("ar1", "i1"))
        .await
        .unwrap();

    assert!(store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Approved,
            Some("u1"),
            "2026-06-11T00:00:00Z",
        )
        .await
        .unwrap());
    let found = store.find_access_request("ar1").await.unwrap().unwrap();
    assert_eq!(found.state, AccessRequestState::Approved);
    assert_eq!(found.resulting_user_id.as_deref(), Some("u1"));

    // Already decided: a second decision must not overwrite it.
    assert!(!store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Denied,
            None,
            "2026-06-11T00:00:01Z",
        )
        .await
        .unwrap());
    let unchanged = store.find_access_request("ar1").await.unwrap().unwrap();
    assert_eq!(unchanged.state, AccessRequestState::Approved);
}

#[tokio::test]
async fn poison_next_decide_makes_try_decide_report_false_once() {
    let store = FakeAuthStore::new();
    store
        .create_access_request(&access_request("ar1", "i1"))
        .await
        .unwrap();

    store.poison_next_decide("ar1").await;
    assert!(!store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Approved,
            Some("u1"),
            "2026-06-11T00:00:00Z",
        )
        .await
        .unwrap());
    let untouched = store.find_access_request("ar1").await.unwrap().unwrap();
    assert_eq!(untouched.state, AccessRequestState::Pending);

    // Single-shot: the next call behaves normally.
    assert!(store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Approved,
            Some("u1"),
            "2026-06-11T00:00:01Z",
        )
        .await
        .unwrap());
}

#[tokio::test]
async fn poison_next_collect_makes_collect_access_request_report_false_once() {
    let store = FakeAuthStore::new();
    store.create_user(&user("u1", "requester")).await.unwrap();
    store
        .create_access_request(&access_request("ar1", "i1"))
        .await
        .unwrap();
    store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Approved,
            Some("u1"),
            "2026-06-11T00:00:00Z",
        )
        .await
        .unwrap();
    let token = credential("t1", "u1", "hash-1");

    store.poison_next_collect("ar1").await;
    assert_eq!(
        store
            .collect_access_request("ar1", "2026-06-11T00:00:01Z", &token)
            .await
            .unwrap(),
        CollectOutcome::NotCollectable
    );
    let untouched = store.find_access_request("ar1").await.unwrap().unwrap();
    assert!(untouched.collected_at.is_none());
    assert!(
        store.find_token("t1").await.unwrap().is_none(),
        "a lost collect race must not mint anything"
    );

    // Single-shot: the next call behaves normally and mints the token.
    assert_eq!(
        store
            .collect_access_request("ar1", "2026-06-11T00:00:02Z", &token)
            .await
            .unwrap(),
        CollectOutcome::Collected
    );
    assert!(store.find_token("t1").await.unwrap().is_some());
}

#[tokio::test]
async fn collect_access_request_refuses_a_credential_minted_by_a_compromised_family() {
    let store = FakeAuthStore::new();
    store.create_user(&user("u1", "requester")).await.unwrap();
    store.revoke_compromised_family("fam-x").await.unwrap();
    store
        .create_access_request(&access_request("ar1", "i1"))
        .await
        .unwrap();
    store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Approved,
            Some("u1"),
            "2026-06-11T00:00:00Z",
        )
        .await
        .unwrap();
    let mut cred = credential("t1", "u1", "hash-cred");
    cred.minted_by_family = Some("fam-x".to_string());

    let err = store
        .collect_access_request("ar1", "2026-06-11T00:00:01Z", &cred)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized { .. }));
    assert!(
        store
            .find_access_request("ar1")
            .await
            .unwrap()
            .unwrap()
            .collected_at
            .is_none(),
        "a refused collection must not mark the request collected"
    );
    assert!(store.find_token("t1").await.unwrap().is_none());
}

/// Like the real store's foreign key: a request approved for a user that
/// does not exist yields no credential and stays uncollected.
#[tokio::test]
async fn collect_access_request_for_a_missing_user_writes_nothing() {
    let store = FakeAuthStore::new();
    store
        .create_access_request(&access_request("ar1", "i1"))
        .await
        .unwrap();
    store
        .try_decide_access_request(
            "ar1",
            AccessRequestState::Approved,
            Some("u-missing"),
            "2026-06-11T00:00:00Z",
        )
        .await
        .unwrap();

    let outcome = store
        .collect_access_request(
            "ar1",
            "2026-06-11T00:00:01Z",
            &credential("t1", "u-missing", "hash-cred"),
        )
        .await
        .unwrap();
    assert_eq!(outcome, CollectOutcome::UserDeleted);
    assert!(store
        .find_access_request("ar1")
        .await
        .unwrap()
        .unwrap()
        .collected_at
        .is_none());
    assert!(store.find_token("t1").await.unwrap().is_none());
}
