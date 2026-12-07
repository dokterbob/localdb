//! The open-mode `Host`/`Origin` guard, driven through the full
//! `build_router` with the allowlist `start_daemon` would compute for a
//! `127.0.0.1:7700` bind.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use localdb_core::config::schema::RawConfig;
use tower::ServiceExt;

use crate::auth::AuthMode;
use crate::daemon::{build_router, mcp_allowed_hosts};
use crate::job_queue::JobQueue;
use crate::scheduler::UrlRefreshScheduler;
use crate::state::AppState;

const BIND: &str = "127.0.0.1:7700";
const PUBLIC_URL: &str = "https://localdb.example.com";

async fn app(mode: AuthMode, public_url: Option<&str>) -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let mut yaml_config = RawConfig::default();
    yaml_config.server.public_url = public_url.map(str::to_string);
    let queue = JobQueue::new();
    let state = AppState::new(
        yaml_config,
        dir.path().to_path_buf(),
        dir.path().join("models"),
        queue.clone(),
        UrlRefreshScheduler::new(queue),
        mode,
    )
    .await
    .unwrap();
    let router = build_router(
        state.clone(),
        Arc::new(crate::mcp_bridge::AppStateStoreProvider::new(state)),
        Arc::new(localdb_core::FakeEmbedder::new(1)),
        mcp_allowed_hosts(BIND.parse().unwrap(), public_url),
    );
    (dir, router)
}

async fn send(app: Router, method: Method, uri: &str, headers: &[(&str, &str)]) -> StatusCode {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    app.oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

const APPROVE: &str = "/v1/invites/requests/01JNOSUCHREQUEST0000000000/approve";

#[tokio::test]
async fn open_mode_refuses_a_host_off_the_allowlist() {
    let (_dir, app) = app(AuthMode::Open, None).await;
    let status = send(
        app,
        Method::GET,
        "/v1/status",
        &[("host", "rebound.example:7700")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn open_mode_refuses_a_request_with_no_host() {
    let (_dir, app) = app(AuthMode::Open, None).await;
    let status = send(app, Method::GET, "/v1/status", &[]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn open_mode_serves_an_allowed_host() {
    let (_dir, app) = app(AuthMode::Open, None).await;
    for host in ["127.0.0.1:7700", "localhost:7700", "[::1]:7700"] {
        let status = send(app.clone(), Method::GET, "/v1/status", &[("host", host)]).await;
        assert_eq!(status, StatusCode::OK, "host {host}");
    }
}

#[tokio::test]
async fn open_mode_refuses_a_cross_origin_post() {
    let (_dir, app) = app(AuthMode::Open, None).await;
    let status = send(
        app,
        Method::POST,
        APPROVE,
        &[
            ("host", "127.0.0.1:7700"),
            ("origin", "https://evil.example"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// A page served by another program on this machine is another origin,
/// even though its host is loopback.
#[tokio::test]
async fn open_mode_refuses_a_post_from_another_local_port() {
    let (_dir, app) = app(AuthMode::Open, None).await;
    let status = send(
        app,
        Method::POST,
        APPROVE,
        &[
            ("host", "localhost:7700"),
            ("origin", "http://localhost:3000"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// A `Host` with no port means the HTTP default port, not any port, and the
/// direct origin is always `http`: another scheme or port is another origin.
#[tokio::test]
async fn open_mode_compares_the_complete_direct_origin() {
    let (_dir, app) = app(AuthMode::Open, None).await;
    let cases = [
        (
            "portless host, https on another port",
            "localhost",
            "https://localhost:8443",
            false,
        ),
        (
            "portless host, https default port",
            "localhost",
            "https://localhost",
            false,
        ),
        (
            "portless host, http on another port",
            "localhost",
            "http://localhost:8080",
            false,
        ),
        (
            "portless host, http default port",
            "localhost",
            "http://localhost",
            true,
        ),
        (
            "portless host, explicit port 80",
            "localhost",
            "http://localhost:80",
            true,
        ),
        (
            "same host and port, https scheme",
            "127.0.0.1:7700",
            "https://127.0.0.1:7700",
            false,
        ),
    ];
    for (label, host, origin, admitted) in cases {
        let status = send(
            app.clone(),
            Method::POST,
            APPROVE,
            &[("host", host), ("origin", origin)],
        )
        .await;
        assert_eq!(status != StatusCode::FORBIDDEN, admitted, "case: {label}");
    }
}

#[tokio::test]
async fn open_mode_refuses_the_null_origin() {
    let (_dir, app) = app(AuthMode::Open, None).await;
    let status = send(
        app,
        Method::POST,
        APPROVE,
        &[("host", "127.0.0.1:7700"), ("origin", "null")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// The CLI and curl send no `Origin`: the request reaches its handler (an
/// unknown request id, so not a 403 from the guard).
#[tokio::test]
async fn open_mode_passes_a_post_without_origin() {
    let (_dir, app) = app(AuthMode::Open, None).await;
    let status = send(app, Method::POST, APPROVE, &[("host", "127.0.0.1:7700")]).await;
    assert_ne!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn open_mode_passes_a_same_origin_post() {
    let (_dir, app) = app(AuthMode::Open, None).await;
    let status = send(
        app,
        Method::POST,
        APPROVE,
        &[
            ("host", "127.0.0.1:7700"),
            ("origin", "http://127.0.0.1:7700"),
        ],
    )
    .await;
    assert_ne!(status, StatusCode::FORBIDDEN);
}

/// The consent page's form posts back to `/authorize` from its own origin.
#[tokio::test]
async fn open_mode_passes_the_consent_form_post() {
    let (_dir, app) = app(AuthMode::Open, None).await;
    let status = send(
        app,
        Method::POST,
        "/authorize",
        &[
            ("host", "localhost:7700"),
            ("origin", "http://localhost:7700"),
            ("content-type", "application/x-www-form-urlencoded"),
        ],
    )
    .await;
    assert_ne!(status, StatusCode::FORBIDDEN);
}

/// Behind a TLS-terminating proxy the browser's `Origin` is the public
/// origin, whether the proxy preserves `Host` or rewrites it to the bind.
#[tokio::test]
async fn open_mode_passes_the_public_url_origin_behind_a_proxy() {
    let (_dir, app) = app(AuthMode::Open, Some(PUBLIC_URL)).await;
    for host in ["localdb.example.com", "127.0.0.1:7700"] {
        let status = send(
            app.clone(),
            Method::POST,
            APPROVE,
            &[("host", host), ("origin", PUBLIC_URL)],
        )
        .await;
        assert_ne!(status, StatusCode::FORBIDDEN, "host {host}");
    }
}

/// Enforced mode has no ambient authority to borrow, so the guard is not
/// applied: an unauthenticated request with a foreign `Host` gets the
/// bearer challenge, not the guard's 403.
#[tokio::test]
async fn enforced_mode_is_not_guarded() {
    let (_dir, app) = app(AuthMode::Enforced, None).await;
    let status = send(
        app,
        Method::GET,
        "/v1/status",
        &[("host", "rebound.example:7700")],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// An `Origin` is a bare serialized origin: anything after the host and
/// port — a path, even a lone `/` or one spelled with `\`, a query, a
/// fragment — or user info is refused, even when the scheme, host and port
/// match the daemon's own.
#[tokio::test]
async fn open_mode_refuses_an_origin_that_is_not_a_bare_origin() {
    let (_dir, app) = app(AuthMode::Open, Some(PUBLIC_URL)).await;
    for origin in [
        "http://localhost:7700/report",
        "http://localhost:7700/",
        "http://localhost:7700?x=1",
        "http://localhost:7700#top",
        "http://user@localhost:7700",
        "http://localhost:7700\\",
        "http://localhost:7700\\report",
        "https://localdb.example.com/report",
        "ftp://localhost:7700",
        "localhost:7700",
    ] {
        let status = send(
            app.clone(),
            Method::POST,
            APPROVE,
            &[("host", "localhost:7700"), ("origin", origin)],
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "origin {origin}");
    }
}

/// A `Host` whose port is present but not a valid port number is
/// malformed, not "no port": it must not be defaulted to 80 and then match
/// an `http://localhost` origin.
#[tokio::test]
async fn open_mode_refuses_a_host_with_an_invalid_port() {
    let (_dir, app) = app(AuthMode::Open, None).await;
    for host in ["localhost:65536", "localhost:", "localhost:http"] {
        for origin in [None, Some("http://localhost")] {
            let mut headers = vec![("host", host)];
            headers.extend(origin.map(|origin| ("origin", origin)));
            let status = send(app.clone(), Method::POST, APPROVE, &headers).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "host {host}, origin {origin:?}"
            );
        }
    }
}

/// An IPv6 `Host` with and without a port still parses.
#[tokio::test]
async fn open_mode_serves_an_ipv6_loopback_host() {
    let (_dir, app) = app(AuthMode::Open, None).await;
    for (host, origin) in [
        ("[::1]:7700", "http://[::1]:7700"),
        ("[::1]", "http://[::1]"),
    ] {
        let status = send(
            app.clone(),
            Method::POST,
            APPROVE,
            &[("host", host), ("origin", origin)],
        )
        .await;
        assert_ne!(status, StatusCode::FORBIDDEN, "host {host}");
    }
}
