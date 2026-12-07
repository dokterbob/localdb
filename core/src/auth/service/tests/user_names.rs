//! Every path that names a user applies `validate_user_name`: admin-created
//! users and both invite modes. The validator's own rules are covered in
//! `auth::user_name`'s tests; these check each path runs it.

use super::*;

const BAD_NAMES: &[&str] = &["", "esc\u{1b}[31mred", "01ARZ3NDEKTSV4RRFFQ69G5FAV"];

fn too_long() -> String {
    "n".repeat(crate::auth::MAX_USER_NAME_CHARS + 1)
}

#[tokio::test]
async fn create_user_rejects_invalid_names_and_stores_the_trimmed_one() {
    let svc = service();
    for name in BAD_NAMES.iter().copied().chain([too_long().as_str()]) {
        let err = svc.create_user(name, Role::Member).await.unwrap_err();
        assert!(matches!(err, Error::InvalidRequest { .. }), "{name:?}");
    }
    let user = svc.create_user("  ada  ", Role::Member).await.unwrap();
    assert_eq!(user.name, "ada");
}

#[tokio::test]
async fn open_and_closed_redemption_reject_invalid_names_without_burning_a_use() {
    let svc = service();
    for issued in [
        make_open_invite(&svc, 1).await,
        make_closed_invite(&svc, 1).await,
    ] {
        for name in BAD_NAMES.iter().copied().chain([too_long().as_str()]) {
            let err = svc.redeem_invite(&issued.secret, name).await.unwrap_err();
            assert!(matches!(err, Error::InvalidRequest { .. }), "{name:?}");
        }
        // The single use is still there for a valid name.
        svc.redeem_invite(&issued.secret, " valid-name ")
            .await
            .map(|_| ())
            .unwrap_or_else(|_| panic!("a valid name redeems the untouched invite"));
    }
}

#[tokio::test]
async fn open_redemption_stores_the_trimmed_name() {
    let svc = service();
    let issued = make_open_invite(&svc, 1).await;
    let RedeemOutcome::Open { user, .. } = svc
        .redeem_invite(&issued.secret, "  trimmed  ")
        .await
        .unwrap()
    else {
        panic!("expected Open outcome");
    };
    assert_eq!(user.name, "trimmed");
}

#[tokio::test]
async fn authorize_redemption_rejects_invalid_names() {
    let svc = service();
    let issued = make_open_invite(&svc, 1).await;
    let (_, challenge) = crate::auth::generate_pkce_pair();
    let err = svc
        .redeem_invite_for_authorize(
            &issued.secret,
            "bad\u{7}name",
            LOCALDB_CLI_CLIENT_ID,
            "http://127.0.0.1:1234/callback",
            &challenge,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidRequest { .. }));
}

/// `resolve_user` takes a name or an id, and refuses an identifier that is
/// one user's name and a different user's id (a row named before names
/// were validated) instead of picking either.
#[tokio::test]
async fn resolve_user_by_name_or_id_refuses_the_ambiguous_identifier() {
    let store = Arc::new(FakeAuthStore::new());
    let svc = AuthService::new(store.clone());
    let victim = svc.create_user("victim", Role::Member).await.unwrap();
    assert_eq!(svc.resolve_user("victim").await.unwrap().id, victim.id);
    assert_eq!(svc.resolve_user(&victim.id).await.unwrap().id, victim.id);

    store
        .create_user(&UserRow {
            id: crate::ids::new_ulid(),
            name: victim.id.clone(),
            role: Role::Member,
            created_at: now_rfc3339(),
        })
        .await
        .unwrap();
    let err = svc.resolve_user(&victim.id).await.unwrap_err();
    assert!(matches!(err, Error::InvalidRequest { .. }));
    assert_eq!(svc.resolve_user("victim").await.unwrap().id, victim.id);

    let err = svc.resolve_user("nobody").await.unwrap_err();
    assert!(matches!(err, Error::InvalidRequest { .. }));
}
