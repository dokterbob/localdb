use std::convert::Infallible;
use std::time::Instant;

use axum::{middleware, routing::post, Router};
use tower::ServiceExt;

use super::*;

const SHORT_DEADLINE: Duration = Duration::from_millis(200);

fn bounded_app(bounds: RequestBounds) -> Router {
    Router::new()
        .route("/echo", post(|body: String| async move { body }))
        .layer(middleware::from_fn_with_state(bounds, bound_request))
}

fn post_body(body: Body) -> Request {
    Request::builder()
        .method("POST")
        .uri("/echo")
        .body(body)
        .unwrap()
}

/// A body that sends one byte and then never anything again.
fn stalled_body() -> Body {
    let first =
        futures::stream::once(async { Ok::<_, Infallible>(axum::body::Bytes::from_static(b"x")) });
    Body::from_stream(futures::StreamExt::chain(first, futures::stream::pending()))
}

#[tokio::test]
async fn a_complete_body_reaches_the_handler() {
    let app = bounded_app(RequestBounds::new(SHORT_DEADLINE, 1024, 4));
    let resp = app.oneshot(post_body(Body::from("hello"))).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    assert_eq!(&bytes[..], b"hello");
}

#[tokio::test]
async fn a_stalled_body_is_answered_408_within_the_deadline() {
    let app = bounded_app(RequestBounds::new(SHORT_DEADLINE, 1024, 4));
    let started = Instant::now();
    let resp = app.oneshot(post_body(stalled_body())).await.unwrap();
    assert_eq!(resp.status(), StatusCode::REQUEST_TIMEOUT);
    assert!(started.elapsed() < SHORT_DEADLINE * 10);
}

#[tokio::test]
async fn an_oversized_body_is_answered_413() {
    let app = bounded_app(RequestBounds::new(SHORT_DEADLINE, 8, 4));
    let resp = app
        .oneshot(post_body(Body::from("more than eight bytes")))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn a_request_past_the_in_flight_cap_is_refused_503_and_the_slot_frees_up() {
    let bounds = RequestBounds::new(SHORT_DEADLINE, 1024, 1);
    let app = bounded_app(bounds.clone());

    // The single slot is held by a request still delivering its body.
    let holder = tokio::spawn(app.clone().oneshot(post_body(stalled_body())));
    while bounds.in_flight.available_permits() != 0 {
        tokio::task::yield_now().await;
    }
    let refused = app
        .clone()
        .oneshot(post_body(Body::from("x")))
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(refused.headers()[header::RETRY_AFTER], "1");

    // Once the holder times out, the slot is free again.
    assert_eq!(
        holder.await.unwrap().unwrap().status(),
        StatusCode::REQUEST_TIMEOUT
    );
    let resp = app.oneshot(post_body(Body::from("x"))).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

/// A body stream that fails after one byte.
fn failing_body() -> Body {
    let stream = futures::stream::iter([
        Ok(axum::body::Bytes::from_static(b"x")),
        Err(std::io::Error::other("connection reset")),
    ]);
    Body::from_stream(stream)
}

/// A body that fails mid-read is not "too large": it gets the route's own
/// `400` body-error shape, never a plain-text `413`.
#[tokio::test]
async fn an_unreadable_body_is_answered_400_in_the_routes_shape() {
    let bounds = RequestBounds::new(SHORT_DEADLINE, 1024, 4);
    let app = Router::new()
        .route("/token", post(|body: String| async move { body }))
        .route("/register", post(|body: String| async move { body }))
        .route(
            "/v1/invites/redeem",
            post(|body: String| async move { body }),
        )
        .layer(middleware::from_fn_with_state(bounds, bound_request));
    let cases = [
        ("/token", "error", "invalid_request"),
        ("/register", "error", "invalid_client_metadata"),
        ("/v1/invites/redeem", "code", "invalid_request"),
    ];
    for (path, field, code) in cases {
        let request = Request::builder()
            .method("POST")
            .uri(path)
            .body(failing_body())
            .unwrap();
        let resp = app.clone().oneshot(request).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "path {path}");
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body[field], code, "path {path}");
    }
}
