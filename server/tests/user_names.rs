//! Integration tests: invitee-chosen user names are validated on every
//! redemption route (JSON redeem, the HTML join form), and the grant routes'
//! name-or-id resolution refuses an identifier that is one user's name and
//! another user's id.

mod common;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use serde_json::json;
use tower::ServiceExt;

use localdb_core::auth::{AuthStore as _, InviteMode, Role, UserRow};

use common::{
    create_store_as, json_body, make_enforced_app, request_with_bearer, seed_user_with_key,
};

async fn open_invite(state: &server::AppState, mode: InviteMode) -> String {
    state
        .auth()
        .create_invite(mode, &[], 5, None, "admin")
        .await
        .unwrap()
        .secret
}

async fn post_join(app: Router, invite: &str, name: &str) -> (StatusCode, String) {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([("invite", invite), ("requested_name", name)])
        .finish();
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/join")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn json_redeem_rejects_invalid_names_in_both_modes() {
    let (_dir, state, app) = make_enforced_app().await;
    for mode in [InviteMode::Open, InviteMode::Closed] {
        let invite = open_invite(&state, mode).await;
        let too_long = "x".repeat(localdb_core::auth::MAX_USER_NAME_CHARS + 1);
        for name in [
            "esc\u{1b}]0;title\u{7}",
            "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            too_long.as_str(),
        ] {
            let resp = request_with_bearer(
                app.clone(),
                Method::POST,
                "/v1/invites/redeem",
                Some(json!({ "token": invite, "requested_name": name })),
                None,
            )
            .await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{name:?}");
            assert_eq!(json_body(resp.into_body()).await["code"], "invalid_request");
        }
    }
}

#[tokio::test]
async fn join_form_rejects_a_ulid_shaped_name_and_creates_no_user() {
    let (_dir, state, app) = make_enforced_app().await;
    let invite = open_invite(&state, InviteMode::Open).await;
    let name = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

    let (_, html) = post_join(app, &invite, name).await;

    assert!(html.contains("shape of a user id"), "the form shows why");
    assert!(state
        .auth_store()
        .get_user_by_name(name)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn grant_refuses_an_identifier_that_is_a_name_and_a_different_users_id() {
    let (_dir, state, app) = make_enforced_app().await;
    let admin_secret = seed_user_with_key(&state, "root-admin-ambiguous", Role::Admin).await;
    create_store_as(app.clone(), "shared-store", "shared", Some(&admin_secret)).await;
    let victim = state
        .auth()
        .create_user("victim", Role::Member)
        .await
        .unwrap();
    // A row written before names were validated: named with the victim's id.
    state
        .auth_store()
        .create_user(&UserRow {
            id: localdb_core::ids::new_ulid(),
            name: victim.id.clone(),
            role: Role::Member,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        })
        .await
        .unwrap();

    let resp = request_with_bearer(
        app.clone(),
        Method::POST,
        "/v1/stores/shared-store/grants",
        Some(json!({ "user": victim.id })),
        Some(&admin_secret),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_body(resp.into_body()).await["code"], "invalid_request");
    assert!(state
        .auth_store()
        .list_grants_for_store("shared-store")
        .await
        .unwrap()
        .is_empty());

    // The victim is still addressable unambiguously by name.
    let resp = request_with_bearer(
        app,
        Method::POST,
        "/v1/stores/shared-store/grants",
        Some(json!({ "user": "victim" })),
        Some(&admin_secret),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(json_body(resp.into_body()).await["user_id"], victim.id);
}
