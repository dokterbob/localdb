//! Integration test: grants and invites name stores by id, so a store
//! deleted and recreated under the same name is a different store — neither
//! an invite nor a grant made for the old one reaches the new one.

mod common;

use axum::http::{Method, StatusCode};
use serde_json::json;

use localdb_core::auth::{InviteMode, Role};

use common::{
    create_store_as, json_body, make_enforced_app, request_with_bearer, seed_user_with_key,
};

#[tokio::test]
async fn a_recreated_store_is_unreachable_through_an_old_invite_or_grant() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin = seed_user_with_key(&state, "admin", Role::Admin).await;
    let old_member = seed_user_with_key(&state, "old-member", Role::Member).await;
    create_store_as(app.clone(), "docs", "shared", Some(&admin)).await;
    let old_docs = state.store_row("docs").await.unwrap();

    let granted = request_with_bearer(
        app.clone(),
        Method::POST,
        "/v1/stores/docs/grants",
        Some(json!({ "user": "old-member" })),
        Some(&admin),
    )
    .await;
    assert_eq!(granted.status(), StatusCode::CREATED);
    let invite = state
        .auth()
        .create_invite(
            InviteMode::Open,
            std::slice::from_ref(&old_docs),
            1,
            None,
            "admin",
        )
        .await
        .unwrap()
        .secret;

    let deleted = request_with_bearer(
        app.clone(),
        Method::DELETE,
        "/v1/stores/docs",
        None,
        Some(&admin),
    )
    .await;
    assert!(deleted.status().is_success());
    create_store_as(app.clone(), "docs", "shared", Some(&admin)).await;
    let new_docs = state.store_row("docs").await.unwrap();
    assert_ne!(new_docs.id, old_docs.id);

    let redeemed = request_with_bearer(
        app.clone(),
        Method::POST,
        "/v1/invites/redeem",
        Some(json!({ "token": invite, "requested_name": "newcomer" })),
        None,
    )
    .await;
    assert_eq!(redeemed.status(), StatusCode::CREATED);
    let body = json_body(redeemed.into_body()).await;
    assert_eq!(body["granted_stores"], json!([]));
    let newcomer = body["api_key"].as_str().unwrap().to_string();

    for bearer in [&newcomer, &old_member] {
        for path in ["/v1/stores/docs", "/v1/stores/docs/documents"] {
            let resp =
                request_with_bearer(app.clone(), Method::GET, path, None, Some(bearer)).await;
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "{path} must stay closed to a member whose invite or grant named the old store"
            );
        }
    }
}
