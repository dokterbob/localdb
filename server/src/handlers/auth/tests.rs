use super::*;
use crate::handlers::tests::common::make_state_with_fake_config;

#[tokio::test]
async fn get_me_serializes_local_trust_as_admin_all() {
    let (_dir, state) = make_state_with_fake_config().await;
    let response = get_me(State(state), Some(Extension(Principal::local_trust())))
        .await
        .unwrap();
    let value = serde_json::to_value(&response.0).unwrap();
    assert_eq!(value["user_id"], "local");
    assert_eq!(value["name"], "local");
    assert_eq!(value["role"], "admin");
    assert_eq!(value["store_access"], "all");
}

/// Granted store ids come back as `{id, name}` refs sorted by name, and a
/// granted id whose store no longer exists is left out.
#[tokio::test]
async fn get_me_serializes_member_grants_as_refs_sorted_by_name() {
    let (_dir, state) = make_state_with_fake_config().await;
    state.add_store("zeta", "shared").await.unwrap();
    state.add_store("alpha", "shared").await.unwrap();
    let zeta = state
        .backend()
        .get_store_by_name("zeta")
        .await
        .unwrap()
        .unwrap();
    let alpha = state
        .backend()
        .get_store_by_name("alpha")
        .await
        .unwrap()
        .unwrap();
    let principal = Principal {
        user_id: "u1".into(),
        name: "bob".into(),
        role: Role::Member,
        access: StoreAccess::Granted(
            [
                zeta.id.clone(),
                alpha.id.clone(),
                "gone-store-id".to_string(),
            ]
            .into_iter()
            .collect(),
        ),
    };
    let response = get_me(State(state), Some(Extension(principal)))
        .await
        .unwrap();
    let value = serde_json::to_value(&response.0).unwrap();
    assert_eq!(value["role"], "member");
    assert_eq!(
        value["store_access"]["granted"]["stores"],
        serde_json::json!([
            {"id": alpha.id, "name": "alpha"},
            {"id": zeta.id, "name": "zeta"},
        ])
    );
}

#[tokio::test]
async fn get_me_fails_closed_without_principal() {
    let (_dir, state) = make_state_with_fake_config().await;
    let err = get_me(State(state), None).await.unwrap_err();
    assert!(matches!(err.0, CoreError::Unauthorized { .. }));
}
