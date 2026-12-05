//! Bounds on how long and how many requests the public (unauthenticated)
//! auth routes hold at once (specs/05-surfaces.md §3.1).
//!
//! The per-address rate limiter (`super::rate_limit`) counts requests, not
//! how long each one lasts: a caller that opens connections and trickles
//! each request body a byte at a time holds a handler — and the socket —
//! for as long as it likes while staying under any request rate. These
//! routes are meant to face untrusted networks, so each request gets a
//! total deadline for its body and the routes together get a cap on
//! requests in flight.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use tokio::sync::Semaphore;

/// Total time a public auth request may take to deliver its whole body,
/// from the moment the handler chain starts reading it. Every legitimate
/// body on these routes is a small form or JSON object sent in one go, so
/// ten seconds is generous even on a poor link.
pub const PUBLIC_AUTH_BODY_DEADLINE: Duration = Duration::from_secs(10);

/// Largest request body the public auth routes accept. The biggest
/// legitimate one is a `POST /register` at its own caps (five 2048-character
/// redirect URIs and a 256-character name — about 11 KiB).
pub const PUBLIC_AUTH_MAX_BODY_BYTES: usize = 64 * 1024;

/// Public auth requests served at once, across all of those routes. A
/// request past the cap is refused immediately with `503` rather than
/// queued, so held-open requests cannot also build an unbounded queue.
pub const PUBLIC_AUTH_MAX_IN_FLIGHT: usize = 64;

/// Seconds suggested in `Retry-After` on a `503` for a full cap: slots free
/// up within [`PUBLIC_AUTH_BODY_DEADLINE`] at the latest.
const IN_FLIGHT_RETRY_AFTER_SECS: u64 = 1;

/// The state [`bound_request`] runs with: a body deadline, a body size cap,
/// and the shared in-flight permits.
#[derive(Clone)]
pub struct RequestBounds {
    body_deadline: Duration,
    max_body_bytes: usize,
    in_flight: Arc<Semaphore>,
}

impl RequestBounds {
    pub fn new(body_deadline: Duration, max_body_bytes: usize, max_in_flight: usize) -> Self {
        Self {
            body_deadline,
            max_body_bytes,
            in_flight: Arc::new(Semaphore::new(max_in_flight)),
        }
    }

    /// The bounds `daemon::build_router` applies to the public auth routes.
    pub fn public_auth() -> Self {
        Self::new(
            PUBLIC_AUTH_BODY_DEADLINE,
            PUBLIC_AUTH_MAX_BODY_BYTES,
            PUBLIC_AUTH_MAX_IN_FLIGHT,
        )
    }
}

/// Take an in-flight permit (or answer `503`), then read the whole body
/// within the deadline (or answer `408`) and under the size cap (or answer
/// `413`) before handing the request on with the buffered body. The permit
/// is held until the response is produced.
pub async fn bound_request(
    State(bounds): State<RequestBounds>,
    req: Request,
    next: Next,
) -> Response {
    let Ok(_permit) = bounds.in_flight.clone().try_acquire_owned() else {
        let mut response = (
            StatusCode::SERVICE_UNAVAILABLE,
            "too many requests in progress; retry shortly",
        )
            .into_response();
        response.headers_mut().insert(
            header::RETRY_AFTER,
            HeaderValue::from(IN_FLIGHT_RETRY_AFTER_SECS),
        );
        return response;
    };
    let (parts, body) = req.into_parts();
    let read = read_body(body, bounds.max_body_bytes);
    let bytes = match tokio::time::timeout(bounds.body_deadline, read).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(BodyError::TooLarge)) => {
            return (StatusCode::PAYLOAD_TOO_LARGE, "request body too large").into_response()
        }
        Ok(Err(BodyError::Unreadable)) => return unreadable_body_response(parts.uri.path()),
        Err(_elapsed) => {
            return (
                StatusCode::REQUEST_TIMEOUT,
                "request body not received in time",
            )
                .into_response()
        }
    };
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

/// Why [`read_body`] gave up.
enum BodyError {
    /// The body grew past the size cap.
    TooLarge,
    /// The body stream failed (the client reset the connection, a malformed
    /// chunked encoding).
    Unreadable,
}

/// Collect `body`, refusing it once it grows past `max_bytes`. A read
/// failure is kept apart from the size cap: only an oversized body is a
/// `413`.
async fn read_body(body: Body, max_bytes: usize) -> Result<axum::body::Bytes, BodyError> {
    use futures::StreamExt as _;
    let mut stream = body.into_data_stream();
    let mut collected = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| BodyError::Unreadable)?;
        if collected.len() + chunk.len() > max_bytes {
            return Err(BodyError::TooLarge);
        }
        collected.extend_from_slice(&chunk);
    }
    Ok(collected.into())
}

/// The `400` for a body that could not be read, in the shape the route
/// answers its own body errors with: RFC 6749 §5.2 `invalid_request` on the
/// OAuth endpoints, RFC 7591 §3.2.2 `invalid_client_metadata` on
/// `/register`, and the standard error envelope everywhere else. The
/// description is fixed: nothing about the failed read is echoed.
fn unreadable_body_response(path: &str) -> Response {
    let oauth = |code: &'static str| {
        (
            StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({
                "error": code,
                "error_description": "the request body could not be read",
            })),
        )
            .into_response()
    };
    match path {
        "/token" | "/revoke" => oauth("invalid_request"),
        "/register" => oauth("invalid_client_metadata"),
        _ => crate::error::ApiError(localdb_core::Error::InvalidRequest {
            message: "the request body could not be read".to_string(),
        })
        .into_response(),
    }
}

#[cfg(test)]
mod tests;
