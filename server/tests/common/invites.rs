//! Request helpers shared by the invite integration tests (`invites.rs`,
//! `invite_join.rs`).

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use tower::ServiceExt;

use super::{json_body, request_with_bearer};

pub(crate) fn form_encode(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

pub(crate) async fn get(app: Router, uri: &str) -> axum::response::Response {
    app.oneshot(
        Request::builder()
            .method(Method::GET)
            .uri(uri)
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap()
}

pub(crate) async fn post_form(
    app: Router,
    uri: &str,
    pairs: &[(&str, &str)],
) -> axum::response::Response {
    app.oneshot(
        Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(form_encode(pairs)))
            .unwrap(),
    )
    .await
    .unwrap()
}

pub(crate) async fn body_string(body: Body) -> String {
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// Like `request_with_bearer`, but also sets a `Host` header — needed since
/// `POST /v1/invites`'s `consent_url` is built from `resolve_base_url`,
/// which requires either a configured `server.public_url` or a
/// `Host` header to resolve a base URL at all. `oneshot` requests carry no
/// `Host` header unless one is set explicitly (unlike a real TCP listener),
/// so every `create_invite` call needs one to keep resolving successfully.
pub(crate) async fn request_with_bearer_and_host(
    app: Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    bearer: Option<&str>,
    host: Option<&str>,
) -> axum::response::Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(secret) = bearer {
        builder = builder.header("authorization", format!("Bearer {secret}"));
    }
    if let Some(h) = host {
        builder = builder.header("host", h);
    }
    let request_body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    app.oneshot(builder.body(request_body).unwrap())
        .await
        .unwrap()
}

pub(crate) async fn create_invite(
    app: Router,
    admin_secret: &str,
    mode: &str,
    stores: &[&str],
    max_uses: u32,
) -> Value {
    let resp = request_with_bearer_and_host(
        app,
        Method::POST,
        "/v1/invites",
        Some(json!({ "mode": mode, "stores": stores, "max_uses": max_uses })),
        Some(admin_secret),
        Some("127.0.0.1:7700"),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::CREATED,
        "invite creation should succeed"
    );
    json_body(resp.into_body()).await
}

pub(crate) async fn redeem_invite(app: Router, token: &str, name: &str) -> (StatusCode, Value) {
    let resp = request_with_bearer(
        app,
        Method::POST,
        "/v1/invites/redeem",
        Some(json!({ "token": token, "requested_name": name })),
        None,
    )
    .await;
    let status = resp.status();
    (status, json_body(resp.into_body()).await)
}
