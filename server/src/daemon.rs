use std::net::SocketAddr;

use std::sync::Arc;

use axum::{
    extract::Request,
    middleware::{self, Next},
    response::Response,
    routing::{delete, get, patch, post},
    Router,
};
use tokio::net::TcpListener;
use tracing::{error, info, warn};

use localdb_core::{
    config::{
        loader::ResolvedPaths,
        schema::{RawConfig, ServerAuthMode, ServerConfig},
    },
    Embedder, Error,
};

use crate::{
    auth::{self, AuthMode},
    handlers,
    job_queue::JobQueue,
    mcp_bridge,
    scheduler::UrlRefreshScheduler,
    socket::{SocketGuard, UrlFileGuard},
    state::AppState,
};

/// Options for starting the daemon.
#[derive(Debug, Clone)]
pub struct DaemonOptions {
    pub paths: ResolvedPaths,
    /// The loaded YAML config.
    pub config: RawConfig,
}

/// A running daemon instance.
///
pub struct DaemonHandle {
    /// The socket guard (cleans up socket file on drop).
    pub _socket: SocketGuard,
    /// The discovery URL file guard (cleans up `daemon.url` on drop).
    pub _url_file: UrlFileGuard,
    /// The bind address.
    pub addr: SocketAddr,
    /// The one-time first-admin setup code, if auth is enforced and no admin
    /// exists yet. Presentation is the caller's job (specs/05-surfaces.md
    /// §2): the CLI's `serve` surface prints it to stdout, in both human and
    /// `--json` output.
    pub setup_code: Option<String>,
}

impl std::fmt::Debug for DaemonHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DaemonHandle({})", self.addr)
    }
}

/// Start the daemon.
///
/// Steps:
/// 1. Bind the Unix discovery socket (fails fast if another daemon is running).
/// 2. Bind the TCP listener at the configured `server.bind`/`server.port`. Any
///    non-loopback bind requires authentication; binding to all interfaces
///    logs a warning.
/// 3. Record the daemon's client-reachable base URL in `daemon.url` so CLI/MCP
///    discovery finds it regardless of the configured bind address or port.
pub async fn start_daemon(
    options: DaemonOptions,
) -> Result<(DaemonHandle, impl std::future::Future<Output = ()>), Error> {
    let bind_addr = options.config.server.bind.as_str();
    let port = options.config.server.port;
    let socket_guard = bind_socket_guard(&options)?;
    let (listener, bound_addr) = bind_tcp_listener(bind_addr, port).await?;
    warn_if_unspecified(bound_addr);
    let auth_mode = resolve_auth_mode(bound_addr, &options.config.server)?;
    let (state, url_scheduler) = build_daemon_state(&options, auth_mode).await?;
    let setup_code = auth::generate_setup_code_if_needed(&state).await?;
    let mcp_embedder = mcp_bridge::build_mcp_embedder(&state);
    // Bind first so `mcp_allowed_hosts` sees the actually-bound address
    // (wildcard aliases like `"0"`/`"[::]"` only resolve to a concrete
    // `SocketAddr` after binding — same reasoning as `warn_if_unspecified`
    // and `client_base_url`, both of which also key off `bound_addr` rather
    // than the raw config string). `build_available_stores`'s embedder is a
    // `LazyEmbedder` and doesn't block on model loading, so reordering the
    // (cheap) router construction after the bind doesn't delay startup.

    let router = build_router(
        state.clone(),
        std::sync::Arc::new(crate::mcp_bridge::AppStateStoreProvider::new(state.clone())),
        mcp_embedder,
        mcp_allowed_hosts(bound_addr, options.config.server.public_url.as_deref()),
    );
    let url_file_guard =
        UrlFileGuard::new(&options.paths.url_path(), &client_base_url(bound_addr))?;

    spawn_url_scheduler(&state, url_scheduler);

    let handle = DaemonHandle {
        _socket: socket_guard,
        _url_file: url_file_guard,
        addr: bound_addr,
        setup_code,
    };

    Ok((handle, server_future(listener, router)))
}

fn bind_socket_guard(options: &DaemonOptions) -> Result<SocketGuard, Error> {
    SocketGuard::new(&options.paths.socket_path())
}

async fn build_daemon_state(
    options: &DaemonOptions,
    auth_mode: AuthMode,
) -> Result<(AppState, UrlRefreshScheduler), Error> {
    let queue = JobQueue::with_workers(options.config.server.job_workers);
    let url_scheduler = UrlRefreshScheduler::new(queue.clone());
    let state = AppState::new(
        options.config.clone(),
        options.paths.data_dir.clone(),
        options.paths.models_dir.clone(),
        queue.clone(),
        url_scheduler.clone(),
        auth_mode,
    )
    .await?;
    // `AppState::new` above requires an already-built `UrlRefreshScheduler`
    // (so sources can register with it), which is why this can't happen at
    // `UrlRefreshScheduler::new` time — see that field's doc comment.
    // Without this, `tick()`'s submitted jobs would fail every time with
    // "no state attached" instead of running real ingestion (issue #187).
    url_scheduler.attach_state(state.clone()).await;

    Ok((state, url_scheduler))
}

async fn bind_tcp_listener(bind_addr: &str, port: u16) -> Result<(TcpListener, SocketAddr), Error> {
    let addr_str = format!("{}:{}", bind_addr, port);
    let listener = TcpListener::bind(&addr_str)
        .await
        .map_err(|e| Error::Internal {
            message: format!("cannot bind to {}: {}", addr_str, e),
            correlation_id: "daemon_bind".to_string(),
        })?;

    let bound_addr = listener.local_addr().map_err(|e| Error::Internal {
        message: format!("cannot get local addr: {}", e),
        correlation_id: "daemon_local_addr".to_string(),
    })?;

    info!("daemon listening on {}", bound_addr);

    Ok((listener, bound_addr))
}

fn spawn_url_scheduler(state: &AppState, url_scheduler: UrlRefreshScheduler) {
    let backend_for_url = state.backend_arc();
    let sched_for_url = url_scheduler.clone();
    tokio::spawn(async move {
        let stores = match backend_for_url.list_stores().await {
            Ok(s) => s,
            Err(e) => {
                error!("URL scheduler: cannot list stores: {e}");
                return;
            }
        };
        for store in stores {
            let sources = match backend_for_url.list_sources(&store.id).await {
                Ok(s) => s,
                Err(e) => {
                    error!(
                        "URL scheduler: cannot list sources for '{}': {e}",
                        store.name
                    );
                    continue;
                }
            };
            for source in sources {
                if matches!(
                    source.kind,
                    localdb_core::types::SourceKind::Url | localdb_core::types::SourceKind::Feed
                ) {
                    if let Some(url) = source.url {
                        let interval_secs =
                            source.refresh.as_deref().and_then(parse_refresh_interval);
                        sched_for_url
                            .register(
                                source.id,
                                store.id.clone(),
                                store.name.clone(),
                                url,
                                interval_secs,
                            )
                            .await;
                    }
                }
            }
        }
    });
    tokio::spawn(url_scheduler.run(std::time::Duration::from_secs(60)));
}

async fn server_future(listener: TcpListener, router: Router) {
    // `into_make_service_with_connect_info` rather than passing `router`
    // straight to `axum::serve`: it's what makes the real TCP peer address
    // available to extractors (`ConnectInfo<SocketAddr>`) at all — axum
    // does not expose it otherwise (see `log_rejected_responses`'s doc
    // comment, which explains why that function logs `Host` instead). The
    // rate-limit middleware (`auth::rate_limit::limit_abuse`) is the only
    // consumer.
    let make_service = router.into_make_service_with_connect_info::<SocketAddr>();
    if let Err(e) = axum::serve(listener, make_service).await {
        error!("server error: {}", e);
    }
}

/// Build the axum router with all /v1 routes plus the `/mcp` MCP-over-HTTP
/// route.
///
/// Routes per specs/05-surfaces.md §3:
///   GET/POST /stores, GET/PATCH/DELETE /stores/{id},
///   GET/POST /stores/{id}/sources, DELETE /sources/{id},
///   GET /stores/{id}/documents, GET /documents/{id}, POST /search,
///   GET/POST /jobs, GET/DELETE /jobs/{id}, GET /jobs/{id}/events, GET /status,
///   GET /config.
///
/// The MCP provider resolves the current registry on each tool call.
pub fn build_router(
    state: AppState,
    mcp_provider: Arc<dyn mcp::StoreProvider>,
    mcp_embedder: Arc<dyn Embedder>,
    mcp_allowed_hosts: Vec<String>,
) -> Router {
    // Grabbed before `.with_state(state)` below moves `state` into the
    // router — `AppState::backend_arc` is the same `Arc<dyn StoreBackend>`
    // `mcp_stores`' own `AvailableStore::store` handles were themselves
    // resolved from (`mcp_bridge::build_available_stores`), so `/mcp`'s
    // `get_document`/`list_documents` tools see the same document registry
    // as every `/v1` route.
    let mcp_backend = state.backend_arc();
    let open = state.auth_mode() == AuthMode::Open;
    let default_principal = open.then(localdb_core::auth::Principal::local_trust);
    // Open mode's Host/Origin guard over every route (see
    // `auth::local_origin`), built from the same allowlist `/mcp` gets. An
    // empty list disables it, exactly as it disables rmcp's own check.
    let local_origin_guard = (open && !mcp_allowed_hosts.is_empty()).then(|| {
        Arc::new(auth::local_origin::LocalOriginGuard::new(
            &mcp_allowed_hosts,
            state.public_url(),
        ))
    });
    let protected = Router::new()
        .route(
            "/v1/stores",
            get(handlers::list_stores).post(handlers::create_store),
        )
        .route(
            "/v1/stores/{name}",
            get(handlers::get_store)
                .patch(handlers::patch_store)
                .delete(handlers::delete_store),
        )
        .route(
            "/v1/stores/{name}/sources",
            get(handlers::list_sources).post(handlers::create_source),
        )
        .route("/v1/sources/{id}", delete(handlers::delete_source))
        .route("/v1/stores/{name}/documents", get(handlers::list_documents))
        .route("/v1/documents/{id}", get(handlers::get_document))
        .route("/v1/search", post(handlers::search))
        .route(
            "/v1/jobs",
            get(handlers::list_jobs).post(handlers::create_job),
        )
        .route(
            "/v1/jobs/{id}",
            get(handlers::get_job).delete(handlers::cancel_job),
        )
        .route("/v1/jobs/{id}/events", get(handlers::job_events))
        .route("/v1/status", get(handlers::get_status))
        .route("/v1/config", get(handlers::get_config))
        .route("/v1/auth/me", get(handlers::get_me))
        .route(
            "/v1/users",
            get(handlers::list_users).post(handlers::create_user),
        )
        .route(
            "/v1/users/{id}",
            patch(handlers::patch_user).delete(handlers::delete_user),
        )
        // The two management routes whose response carries a show-once
        // secret get the same no-store/anti-framing headers as the public
        // auth routes, so no cache keeps a copy of the key or invite.
        .route(
            "/v1/users/{id}/keys",
            post(handlers::create_key)
                .layer(middleware::from_fn(auth::middleware::protect_auth_response))
                .get(handlers::list_keys),
        )
        .route("/v1/keys/{id}", delete(handlers::revoke_key))
        .route(
            "/v1/stores/{name}/grants",
            get(handlers::list_grants).post(handlers::create_grant),
        )
        .route(
            "/v1/stores/{name}/grants/{user}",
            delete(handlers::delete_grant),
        )
        .route(
            "/v1/invites",
            post(handlers::create_invite)
                .layer(middleware::from_fn(auth::middleware::protect_auth_response))
                .get(handlers::list_invites),
        )
        .route("/v1/invites/{id}", delete(handlers::revoke_invite))
        .route("/v1/invites/requests", get(handlers::list_access_requests))
        .route(
            "/v1/invites/requests/{id}/approve",
            post(handlers::approve_access_request),
        )
        .route(
            "/v1/invites/requests/{id}/deny",
            post(handlers::deny_access_request),
        )
        .with_state(state.clone())
        .nest_service(
            "/mcp",
            mcp::build_streamable_http_service(
                mcp_provider,
                mcp_backend,
                mcp_embedder,
                mcp_allowed_hosts,
                default_principal,
            ),
        )
        // Applied *after* `nest_service` so this layer wraps the whole
        // composed router — including the nested rmcp `/mcp` mount, whose
        // own rejections (e.g. the Host-header DNS-rebinding check; see
        // `mcp_allowed_hosts`) would otherwise never reach a log at all
        // (issue #147). A layer added before `nest_service` would only wrap
        // the routes already present at that point.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::middleware::require_auth,
        ));
    // Rate-limited (specs/05-surfaces.md §3.1, `auth::rate_limit::limit_abuse`):
    // every public route that *is* the auth flow or accepts a secret.
    // `.well-known/*` is deliberately excluded from this sub-router — see
    // the `discovery` router below for why.
    let rate_limited_auth = Router::new()
        .route(
            "/authorize",
            get(auth::oauth::get_authorize).post(auth::oauth::post_authorize),
        )
        .route(
            "/join",
            get(auth::join::get_join).post(auth::join::post_join),
        )
        .route("/token", post(auth::oauth::post_token))
        .route("/revoke", post(auth::oauth::post_revoke))
        .route("/register", post(auth::register::post_register))
        .route("/v1/invites/redeem", post(handlers::redeem_invite_public))
        .route(
            "/v1/invites/requests/{id}/poll",
            post(handlers::poll_access_request),
        )
        // Inside the rate limiter, so a request it refuses never takes an
        // in-flight slot.
        .layer(middleware::from_fn_with_state(
            auth::request_bounds::RequestBounds::public_auth(),
            auth::request_bounds::bound_request,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::rate_limit::limit_abuse,
        ));
    // Never rate-limited: static, cheap to serve, and a client needs these
    // to even discover the routes above.
    let discovery = Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(handlers::oauth_protected_resource),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(handlers::oauth_authorization_server),
        );
    let public = discovery
        .merge(rate_limited_auth)
        .layer(middleware::from_fn(auth::middleware::protect_auth_response))
        .with_state(state);

    let router = public.merge(protected);
    // Inside `log_rejected_responses`, so a refused request is still logged.
    let router = match local_origin_guard {
        Some(guard) => router.layer(middleware::from_fn_with_state(
            guard,
            auth::local_origin::guard_local_origin,
        )),
        None => router,
    };
    router.layer(middleware::from_fn(log_rejected_responses))
}

/// Log any response with status >= 400 at `warn`, so a rejected request —
/// whether from `/v1` or the nested `/mcp` mount — leaves a trace instead of
/// silently returning a bare 4xx/5xx with nothing in `localdb serve`'s
/// output to diagnose it (issue #147). Deliberately hand-rolled rather than
/// pulling in `tower-http`'s trace layer: this is the one thing we need
/// (method, path, status, `Host`) and the project avoids adding a dependency
/// for it.
///
/// The `Host` header is logged (rather than peer address) because it's what
/// actually drives rejection in the one case this was hardest to diagnose
/// without it — rmcp's DNS-rebinding check on `/mcp` (see
/// `mcp_allowed_hosts`'s doc comment) — and it's already present on every
/// HTTP request at no extra cost. `server_future` now opts into
/// `into_make_service_with_connect_info` for the rate limiter
/// (`auth::rate_limit::limit_abuse`), but logging the peer address here too
/// would add little: it's meaningless behind a reverse proxy (every client
/// shares the proxy's address) in exactly the deployment this log line is
/// most useful for.
async fn log_rejected_responses(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let host = request
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_string();

    let response = next.run(request).await;

    let status = response.status();
    if status.as_u16() >= 400 {
        warn!(
            method = %method,
            path = %path,
            status = status.as_u16(),
            host = %host,
            "rejected request"
        );
    }

    response
}

/// Resolve authentication against the actual bound address.
///
/// `auto` on a loopback bind would resolve to open auth, where every caller
/// is the local-trust admin. That is refused when `server.public_url` or
/// `server.abuse_limits.trusted_proxies` is set: both describe a reverse
/// proxy, and a proxy on the same host forwards remote callers through
/// loopback, so open auth would make every one of them admin. The operator
/// must choose explicitly — `required`, or `off` to run without auth behind
/// the proxy on purpose. The check lives here rather than in config
/// validation because it depends on the actually-bound address, which a
/// wildcard alias only resolves to once bound.
pub fn resolve_auth_mode(bound: SocketAddr, server: &ServerConfig) -> Result<AuthMode, Error> {
    let loopback = bound.ip().is_loopback();
    let behind_proxy =
        server.public_url.is_some() || !server.abuse_limits.trusted_proxies.is_empty();
    match server.auth {
        ServerAuthMode::Required => Ok(AuthMode::Enforced),
        ServerAuthMode::Auto if loopback && behind_proxy => Err(Error::InvalidConfig {
            message: format!(
                "server.auth is 'auto' and the daemon is bound to the loopback address {}, \
                 which would run it without authentication, every caller an admin — but \
                 server.public_url or server.abuse_limits.trusted_proxies is set, so a reverse \
                 proxy may be forwarding remote callers through loopback. Set server.auth to \
                 'required', or to 'off' to run without authentication behind the proxy on \
                 purpose.",
                bound.ip()
            ),
        }),
        ServerAuthMode::Auto if loopback => Ok(AuthMode::Open),
        ServerAuthMode::Auto => Ok(AuthMode::Enforced),
        ServerAuthMode::Off if loopback => Ok(AuthMode::Open),
        ServerAuthMode::Off => Err(Error::InvalidConfig {
            message: format!(
                "server.auth is 'off' but the daemon is bound to the non-loopback address {} — \
                 refusing to expose an unauthenticated surface to a network. Use a loopback \
                 bind, or set server.auth to 'auto' or 'required'.",
                bound.ip()
            ),
        }),
    }
}

/// Host allowlist for rmcp's DNS-rebinding `Host`-header check on the `/mcp`
/// route, derived from the daemon's own already-accepted bind-address trust
/// decision (specs/05-surfaces.md §3, PR #135) rather than rmcp's
/// independent localhost-only default — otherwise a deliberately-chosen
/// non-loopback bind (e.g. a Tailscale/LAN IP) works for every other route
/// but rmcp still 403s `/mcp` with "Host header is not allowed", which MCP
/// clients like Claude Code surface as a spurious "needs authentication".
///
/// Checks the actually-bound `SocketAddr` (see `bind_tcp_listener`), not the
/// raw config string, for the same reason `warn_if_unspecified` and
/// `client_base_url` do: wildcard aliases (`"0"`, `"[::]"`) only resolve to
/// a concrete unspecified address once actually bound.
pub(crate) fn mcp_allowed_hosts(bound_addr: SocketAddr, public_url: Option<&str>) -> Vec<String> {
    if bound_addr.ip().is_unspecified() {
        // Wildcard bind: `warn_if_unspecified` already warns this is
        // reachable from any network and accepts connections from anywhere.
        // There's no single external IP to allow-list ahead of time (it
        // could be any interface on the machine), and layering an
        // incomplete Host check on top of an already-fully-open bind adds
        // inconsistency, not security. Empty means "disabled" — see
        // `mcp::build_streamable_http_service`'s doc comment.
        return Vec::new();
    }
    // `with_allowed_hosts` *replaces* rmcp's default list rather than
    // extending it, so the localhost defaults must be included explicitly
    // alongside the bind address — otherwise local access (e.g. `localdb
    // mcp` proxying to a daemon bound to a LAN IP, or a human curling it
    // locally) would break.
    //
    // A configured `public_url`'s authority is allowed too: a reverse proxy
    // that preserves the client's `Host` header forwards it unchanged.
    let mut hosts = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
        bound_addr.ip().to_string(),
    ];
    hosts.extend(public_url.and_then(public_url_authority));
    hosts
}

/// `public_url`'s `host[:port]` — the port only when the URL names a
/// non-default one, so an entry without a port matches the host on any port.
fn public_url_authority(public_url: &str) -> Option<String> {
    let url = url::Url::parse(public_url).ok()?;
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

/// The daemon's client-reachable base URL for a bound address.
///
/// An unspecified (wildcard) bind such as `0.0.0.0` or `::` isn't itself a
/// connectable address — substitute the loopback address for the same family so
/// CLI/MCP discovery (which runs on the same machine) can always reach it.
/// Any other bound address is used as-is (IPv6 hosts are bracketed by
/// `SocketAddr`'s `Display` impl).
fn client_base_url(bound_addr: SocketAddr) -> String {
    let port = bound_addr.port();
    if bound_addr.ip().is_unspecified() {
        if bound_addr.is_ipv6() {
            format!("http://[::1]:{port}")
        } else {
            format!("http://127.0.0.1:{port}")
        }
    } else {
        format!("http://{bound_addr}")
    }
}

#[cfg(test)]
mod tests;

pub fn parse_refresh_interval(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(h) = s.strip_suffix('h') {
        h.parse::<u64>().ok().and_then(|n| n.checked_mul(3600))
    } else if let Some(m) = s.strip_suffix('m') {
        m.parse::<u64>().ok().and_then(|n| n.checked_mul(60))
    } else if let Some(sec) = s.strip_suffix('s') {
        sec.parse::<u64>().ok()
    } else {
        s.parse::<u64>().ok()
    }
}

fn warn_if_unspecified(bound_addr: SocketAddr) {
    if bound_addr.ip().is_unspecified() {
        warn!(
            bind = %bound_addr.ip(),
            "binding to all interfaces ({}); the daemon will be reachable from any network \
             this machine is on",
            bound_addr.ip()
        );
    }
}
