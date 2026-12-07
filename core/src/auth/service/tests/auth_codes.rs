use super::*;

#[tokio::test]
async fn issue_and_redeem_auth_code_happy_path() {
    let svc = service();
    let user = svc.create_user("ivy", Role::Admin).await.unwrap();
    let (verifier, challenge) = crate::auth::generate_pkce_pair();

    let issued = svc
        .issue_auth_code(
            "localdb-cli",
            &user.id,
            "http://127.0.0.1:1234/cb",
            &challenge,
            None,
        )
        .await
        .unwrap();

    let redeemed = svc
        .redeem_auth_code(
            &issued.secret,
            "localdb-cli",
            "http://127.0.0.1:1234/cb",
            &verifier,
        )
        .await
        .unwrap();
    assert_eq!(redeemed.user.id, user.id);
    assert_eq!(
        redeemed.minted_by_family, None,
        "a code issued with no ancestry redeems none"
    );
}

#[tokio::test]
async fn redeem_auth_code_wrong_verifier_fails() {
    let svc = service();
    let user = svc.create_user("jack", Role::Admin).await.unwrap();
    let (_verifier, challenge) = crate::auth::generate_pkce_pair();
    let issued = svc
        .issue_auth_code(
            "localdb-cli",
            &user.id,
            "http://127.0.0.1:1/cb",
            &challenge,
            None,
        )
        .await
        .unwrap();

    let err = svc
        .redeem_auth_code(
            &issued.secret,
            "localdb-cli",
            "http://127.0.0.1:1/cb",
            "wrong-verifier",
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized { .. }));
}

#[tokio::test]
async fn redeem_auth_code_is_single_use() {
    let svc = service();
    let user = svc.create_user("kim", Role::Admin).await.unwrap();
    let (verifier, challenge) = crate::auth::generate_pkce_pair();
    let issued = svc
        .issue_auth_code(
            "localdb-cli",
            &user.id,
            "http://127.0.0.1:1/cb",
            &challenge,
            None,
        )
        .await
        .unwrap();

    svc.redeem_auth_code(
        &issued.secret,
        "localdb-cli",
        "http://127.0.0.1:1/cb",
        &verifier,
    )
    .await
    .unwrap();

    let err = svc
        .redeem_auth_code(
            &issued.secret,
            "localdb-cli",
            "http://127.0.0.1:1/cb",
            &verifier,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized { .. }));
}

#[tokio::test]
async fn redeem_auth_code_expired_fails() {
    let svc = service();
    let user = svc.create_user("liam", Role::Admin).await.unwrap();
    let (verifier, challenge) = crate::auth::generate_pkce_pair();
    let minted = mint_secret();
    let row = AuthCodeRow {
        id: new_ulid(),
        client_id: "localdb-cli".to_string(),
        user_id: user.id.clone(),
        code_hash: minted.hash.clone(),
        code_challenge: challenge,
        code_challenge_method: "S256".to_string(),
        redirect_uri: "http://127.0.0.1:1/cb".to_string(),
        expires_at: rfc3339_from_now(-10),
        consumed_at: None,
        created_at: now_rfc3339(),
        minted_by_family: None,
        issued_family_id: None,
    };
    svc.store.create_auth_code(&row).await.unwrap();

    let err = svc
        .redeem_auth_code(
            &minted.secret,
            "localdb-cli",
            "http://127.0.0.1:1/cb",
            &verifier,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized { .. }));
}

#[tokio::test]
async fn redeem_auth_code_client_id_mismatch_fails() {
    let svc = service();
    let user = svc.create_user("mona", Role::Admin).await.unwrap();
    let (verifier, challenge) = crate::auth::generate_pkce_pair();
    let issued = svc
        .issue_auth_code(
            "localdb-cli",
            &user.id,
            "http://127.0.0.1:1/cb",
            &challenge,
            None,
        )
        .await
        .unwrap();

    let err = svc
        .redeem_auth_code(
            &issued.secret,
            "some-other-client",
            "http://127.0.0.1:1/cb",
            &verifier,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized { .. }));
}

#[tokio::test]
async fn redeem_auth_code_redirect_uri_mismatch_fails() {
    let svc = service();
    let user = svc.create_user("nora", Role::Admin).await.unwrap();
    let (verifier, challenge) = crate::auth::generate_pkce_pair();
    let issued = svc
        .issue_auth_code(
            "localdb-cli",
            &user.id,
            "http://127.0.0.1:1/cb",
            &challenge,
            None,
        )
        .await
        .unwrap();

    let err = svc
        .redeem_auth_code(
            &issued.secret,
            "localdb-cli",
            "http://127.0.0.1:9999/cb",
            &verifier,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized { .. }));
}

#[tokio::test]
async fn redeem_auth_code_unknown_code_fails() {
    let svc = service();
    let err = svc
        .redeem_auth_code(
            "ldb_not-a-real-code",
            "localdb-cli",
            "http://127.0.0.1:1/cb",
            "v",
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized { .. }));
}
