//! `ProxyHandler` — forwards `tools/list`/`tools/call` to a running daemon's
//! `/mcp` HTTP route (Phase 3 scope, see `lib.rs`'s crate-level doc comment),
//! optionally narrowed to a `--store` scope (specs/05-surfaces.md §4.2.1).
//!
//! Every other `ServerHandler` in this crate (`handler::McpHandler`) is
//! macro-native: `#[tool_router]`/`#[tool_handler]` generates dispatch from
//! typed argument structs it owns ahead of time. `ProxyHandler` cannot be
//! macro-native — it has no argument structs of its own and does not know
//! the upstream's tool set ahead of time (that set is whatever store
//! snapshot the daemon happened to build at its own startup, see
//! `server::mcp_bridge::build_available_stores`'s doc comment) — so it just
//! relays whatever request arrives to the upstream connection. This is the
//! one hand-written `ServerHandler` impl in the migration, deliberately.
//!
//! ## Why scope is enforced on tool *arguments*
//!
//! Search requests validate the grouping mode and upstream capability before relay.
//! Scoped requests also inspect store arguments, which are the
//! only channel available. rmcp's `StreamableHttpService` (`http.rs`) takes a
//! synchronous `Fn() -> Result<S, io::Error>` service factory with no access
//! to the HTTP request, so the daemon cannot hand out a per-connection scoped
//! handler however the client asks: not via `/mcp?store=x`, not via a header.
//! But `search.stores`, `get_document.store`, `get_chunks.store`, and
//! `list_documents.store` exist precisely to name stores, and `tools.rs`
//! already honours them — so the scope travels as an argument, per request,
//! instead of per connection.
//!
//! **This is scoping, not a security boundary.** The daemon's `/mcp` is
//! loopback and unauthenticated: anything that can open a socket can bypass
//! `localdb mcp` and talk to the unscoped endpoint directly. It stops an
//! agent from *accidentally* reading another project's docs; it does not
//! contain a hostile one. See specs/05-surfaces.md §4.2.1.

use std::sync::Arc;

use rmcp::{
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    },
    service::{RequestContext, RoleClient, RoleServer, RunningService, ServiceError},
    transport::{
        streamable_http_client::StreamableHttpClientTransportConfig, StreamableHttpClientTransport,
    },
    ErrorData as McpError, ServerHandler, ServiceExt,
};

mod auth;
use auth::{upstream_http_client, RefreshingHttpClient};
pub use auth::{BearerSource, RefreshRateLimited, StaticBearer};

/// One store the upstream daemon exposes over MCP, as reported by its own
/// `list_stores` tool.
///
/// Both fields matter for scope enforcement: `tools::select_mcp_stores`
/// resolves a caller-supplied store argument by **id first, then name**, so
/// deciding whether a value is in scope means reproducing that exact rule
/// against the upstream's full store set — see `ProxyScope::resolve`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamStore {
    pub id: String,
    pub name: String,
}

/// A resolved `--store` scope: every store the upstream has, plus which of
/// them the caller is allowed to reach.
///
/// The full set is kept, not just the allowed subset, because a value that
/// matches an allowed store's *name* may simultaneously be a *different*,
/// out-of-scope store's *id* — and the upstream would resolve the id. Judging
/// membership against the allowed subset alone would green-light that request
/// and leak the out-of-scope store. See `resolve`.
#[derive(Debug, Clone)]
pub struct ProxyScope {
    upstream_stores: Vec<UpstreamStore>,
    allowed_ids: Vec<String>,
}

impl ProxyScope {
    /// Resolve a caller-supplied store argument (an id or a name) to the
    /// store the *upstream* would resolve it to, or `None` if it names no
    /// store at all.
    ///
    /// Id pass before name pass, matching `tools::select_mcp_stores` exactly
    /// — both go through `crate::store_lookup::resolve_by_id_then_name`.
    fn resolve(&self, value: &str) -> Option<&UpstreamStore> {
        crate::store_lookup::resolve_by_id_then_name(
            &self.upstream_stores,
            value,
            |s| s.id.as_str(),
            |s| s.name.as_str(),
        )
    }

    /// Whether `id` is inside the scope.
    fn allows(&self, id: &str) -> bool {
        self.allowed_ids.iter().any(|a| a == id)
    }

    /// Human-readable list of the store *names* in scope, for error messages
    /// — the caller passed names on the command line, so names are what they
    /// recognize, even though the wire now carries ids.
    fn allowed_names(&self) -> String {
        let names: Vec<&str> = self
            .upstream_stores
            .iter()
            .filter(|s| self.allows(&s.id))
            .map(|s| s.name.as_str())
            .collect();
        names.join(", ")
    }

    /// Resolve one caller-supplied store value to a canonical, in-scope store
    /// **id**, or produce the tool-level rejection.
    ///
    /// Returning the id (rather than passing the caller's spelling through)
    /// is what closes the shadowing hole: whatever the caller wrote, the
    /// upstream now receives an exact id, and its id-first rule guarantees
    /// that resolves to the store this function actually approved.
    // `CallToolResult` crossed clippy's result_large_err threshold once the
    // workspace `schemars` dep gained `preserve_order` (serde_json's Map
    // switches from BTreeMap to IndexMap, growing `serde_json::Value`).
    // Boxing every `Err(CallToolResult)` call site in this crate is out of
    // scope for that change; allow the lint here instead.
    #[allow(clippy::result_large_err)]
    fn canonicalize(&self, value: &str) -> Result<String, CallToolResult> {
        match self.resolve(value) {
            Some(store) if self.allows(&store.id) => Ok(store.id.clone()),
            _ => Err(scope_rejection(value, &self.allowed_names())),
        }
    }
}

/// Tool-level `invalid_request` for a store argument outside the scope.
///
/// Tool-level, not protocol-level: this is the same tier the upstream's own
/// store validation uses (`tools::typed_error`), and it carries the same
/// `{"error": {"code", "message"}}` body, so a client cannot tell a scope
/// rejection apart from any other argument rejection by shape alone
/// (specs/05-surfaces.md §4.3).
fn scope_rejection(requested: &str, allowed: &str) -> CallToolResult {
    let v = serde_json::json!({
        "error": {
            "code": "invalid_request",
            "message": format!(
                "store '{requested}' is outside this session's --store scope; allowed: [{allowed}]"
            ),
        }
    });
    CallToolResult::error(vec![ContentBlock::text(
        serde_json::to_string_pretty(&v).unwrap_or_default(),
    )])
}

/// Why `ProxyHandler::connect` failed, split so `cli` can map each to the
/// stable exit code it already uses for that class of failure.
///
/// Without this split every connect failure would collapse into
/// `daemon_unreachable`/exit 5, and an unknown `--store` name would report
/// "daemon is unreachable" — when the daemon answered perfectly well and it
/// was the *name* that was wrong. Embedded mode exits 3 for that; proxied
/// mode must match.
#[derive(Debug)]
pub enum ProxyConnectError {
    /// The upstream could not be reached, or its handshake/`list_stores`
    /// call failed for a reason other than authentication ->
    /// `daemon_unreachable`, exit 5.
    Unreachable(anyhow::Error),
    /// The upstream rejected the bearer of the connect handshake, or of the
    /// scoped connect's `list_stores`, with a 401 and there was no
    /// replacement to retry with -> unauthenticated, exit 6. Distinct from
    /// `Unreachable`: the daemon answered, and answered that the caller has
    /// no valid credential, which is a problem `localdb login`/
    /// `LOCALDB_API_KEY` fixes, not one that goes away by retrying or
    /// restarting the daemon.
    Unauthorized,
    /// The upstream rejected the handshake's or `list_stores`' bearer and
    /// that request's refresh was rate-limited -> `rate_limited`, exit 5.
    /// The refresh credential is unspent, so the login is intact and a
    /// later retry can succeed; reporting `Unauthorized` would wrongly send
    /// the user to log in again.
    RefreshRateLimited,
    /// A `--store` name the daemon does not have -> `store_not_found`, exit 3.
    StoreNotFound(String),
}

impl std::fmt::Display for ProxyConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(e) => write!(f, "mcp proxy: upstream unreachable: {e}"),
            Self::Unauthorized => write!(
                f,
                "mcp proxy: upstream rejected the connection as unauthenticated"
            ),
            Self::RefreshRateLimited => write!(
                f,
                "mcp proxy: the token refresh was rate-limited; retry shortly"
            ),
            Self::StoreNotFound(name) => write!(f, "store not found: {name}"),
        }
    }
}

impl std::error::Error for ProxyConnectError {}

/// Classify a failed upstream `initialize` handshake: a transport error
/// whose cause, anywhere in its `source()` chain, is the upstream rejecting
/// the connection as unauthenticated becomes
/// [`ProxyConnectError::Unauthorized`], or
/// [`ProxyConnectError::RefreshRateLimited`] when the refresh that would
/// have replaced the rejected bearer was rate-limited; everything else
/// (connection refused, timeout, protocol mismatch, ...) stays
/// [`ProxyConnectError::Unreachable`].
///
/// Both transports this module builds (`RefreshingHttpClient` and the plain
/// `reqwest::Client` from `auth::upstream_http_client`) have
/// `StreamableHttpClient::Error = reqwest::Error`, so the transport-level
/// error rmcp boxes into `ClientInitializeError::TransportError` is always a
/// `StreamableHttpError<reqwest::Error>` — the same type
/// `proxy::auth::is_auth_rejection` already classifies for a rejected
/// in-session call.
fn connect_error_from_initialize(error: rmcp::service::ClientInitializeError) -> ProxyConnectError {
    let failure = match &error {
        rmcp::service::ClientInitializeError::TransportError { error: boxed, .. } => {
            credential_failure(boxed.error.as_ref())
        }
        _ => None,
    };
    failure.unwrap_or_else(|| ProxyConnectError::Unreachable(error.into()))
}

/// Classify a failed post-handshake request (the scoped connect's
/// `list_stores`) the same way as a failed handshake, from that request's
/// own error.
fn connect_error_from_service(error: ServiceError) -> ProxyConnectError {
    let failure = match &error {
        ServiceError::TransportSend(transport) => credential_failure(transport.error.as_ref()),
        _ => None,
    };
    failure.unwrap_or_else(|| ProxyConnectError::Unreachable(error.into()))
}

/// What a failed request's error chain says about its bearer:
/// `RefreshRateLimited` when it was rejected and its refresh rate-limited,
/// `Unauthorized` when it was rejected with no replacement to retry with,
/// `None` when the failure was about something else.
fn credential_failure(error: &(dyn std::error::Error + 'static)) -> Option<ProxyConnectError> {
    let mut cause = Some(error);
    while let Some(current) = cause {
        if let Some(http_error) = current
            .downcast_ref::<rmcp::transport::streamable_http_client::StreamableHttpError<
            reqwest::Error,
        >>() {
            if auth::is_refresh_rate_limited(http_error) {
                return Some(ProxyConnectError::RefreshRateLimited);
            }
            if auth::is_auth_rejection(http_error) {
                return Some(ProxyConnectError::Unauthorized);
            }
        }
        cause = current.source();
    }
    None
}

/// A `ServerHandler` that proxies every `tools/list`/`tools/call` request to
/// an upstream rmcp server reached over Streamable HTTP — used when
/// `localdb mcp` runs while a daemon is already up (see
/// `entrypoint::serve_proxied_stdio`).
///
/// Holds the upstream MCP client session for the handler's whole lifetime:
/// `RunningService` owns the background task pumping the HTTP transport, so
/// keeping it as a field (rather than just a `Peer`) is what keeps that task
/// — and the upstream `initialize` handshake it already completed — alive
/// for as long as this stdio process serves requests.
pub struct ProxyHandler {
    upstream: RunningService<RoleClient, rmcp::model::ClientConfig>,
    /// `None` = unscoped (no `--store` given).
    scope: Option<ProxyScope>,
    search_dedup_supported: tokio::sync::Mutex<Option<bool>>,
}

impl ProxyHandler {
    /// Connect to `{daemon_base_url}/mcp`, complete the upstream MCP
    /// `initialize` handshake, and resolve `scope_names` against the store
    /// set that upstream actually exposes.
    ///
    /// `scope_names` is the CLI's `--store` list; empty means unscoped.
    /// Names are matched against store **names** only — `-s` is documented as
    /// taking a name (specs/05-surfaces.md §2.2), and this keeps proxied mode
    /// resolving `-s` exactly as embedded mode's `get_store_by_name` does.
    /// (The looser id-or-name matching applies only to *tool* arguments,
    /// where #144's citation round-trip needs it.)
    ///
    /// The scope is resolved against the upstream's own `list_stores` — not
    /// `GET /v1/stores` — because the two can genuinely disagree: `/mcp`
    /// serves a startup-time snapshot (see `http.rs`), so a store added since
    /// then is in `/v1/stores` but not reachable over MCP. Validating against
    /// the set the tools will actually see is what makes an accepted `-s`
    /// name mean something.
    ///
    /// # Errors
    /// [`ProxyConnectError::Unreachable`] if the HTTP transport cannot be
    /// constructed, the upstream handshake fails (e.g. the daemon went down
    /// between `probe_daemon` succeeding in `cli` and this call), or its
    /// `list_stores` answer cannot be parsed;
    /// [`ProxyConnectError::Unauthorized`] if the handshake's or
    /// `list_stores`' bearer was rejected with no replacement;
    /// [`ProxyConnectError::RefreshRateLimited`] (via `connect_with_auth`)
    /// if the handshake's or `list_stores`' bearer was rejected and that
    /// request's refresh was rate-limited;
    /// [`ProxyConnectError::StoreNotFound`] if a requested name is absent
    /// from the upstream's store set. Redirects from the upstream are never
    /// followed, with or without a bearer.
    pub async fn connect(
        daemon_base_url: &str,
        scope_names: &[String],
    ) -> Result<Self, ProxyConnectError> {
        Self::connect_with_auth(daemon_base_url, scope_names, None).await
    }

    pub async fn connect_with_auth(
        daemon_base_url: &str,
        scope_names: &[String],
        bearer: Option<Arc<dyn BearerSource>>,
    ) -> Result<Self, ProxyConnectError> {
        let config =
            StreamableHttpClientTransportConfig::with_uri(format!("{daemon_base_url}/mcp"));
        let upstream = match bearer {
            // No `auth_header` on the config: `RefreshingHttpClient` asks
            // `source` for a token on every call instead, so a token
            // refreshed mid-session (by this process or another one) is
            // picked up on the very next request rather than only at the
            // next `connect`.
            Some(source) => {
                let transport = StreamableHttpClientTransport::with_client(
                    RefreshingHttpClient::new(source),
                    config,
                );
                rmcp::model::ClientConfig::default()
                    .serve(transport)
                    .await
                    .map_err(connect_error_from_initialize)?
            }
            None => {
                let transport =
                    StreamableHttpClientTransport::with_client(upstream_http_client(), config);
                rmcp::model::ClientConfig::default()
                    .serve(transport)
                    .await
                    .map_err(connect_error_from_initialize)?
            }
        };

        if scope_names.is_empty() {
            return Ok(Self {
                upstream,
                scope: None,
                search_dedup_supported: tokio::sync::Mutex::new(None),
            });
        }

        let upstream_stores = fetch_upstream_stores(&upstream).await?;

        let mut allowed_ids: Vec<String> = Vec::new();
        for name in scope_names {
            match upstream_stores.iter().find(|s| &s.name == name) {
                Some(store) => {
                    // Dedupe: `-s a -s a` is one store in scope, matching
                    // `resolve_store_scope_inner`'s explicit-name path.
                    if !allowed_ids.contains(&store.id) {
                        allowed_ids.push(store.id.clone());
                    }
                }
                None => return Err(ProxyConnectError::StoreNotFound(name.clone())),
            }
        }

        Ok(Self {
            upstream,
            search_dedup_supported: tokio::sync::Mutex::new(None),
            scope: Some(ProxyScope {
                upstream_stores,
                allowed_ids,
            }),
        })
    }

    /// Discover on the authenticated session; cache only completed discovery.
    async fn supports_search_dedup(&self) -> Result<bool, McpError> {
        let mut cached = self.search_dedup_supported.lock().await;
        if let Some(supported) = *cached {
            return Ok(supported);
        }
        let mut cursor = None;
        let mut seen = std::collections::HashSet::new();
        loop {
            let page = self
                .upstream
                .list_tools(
                    cursor
                        .map(|cursor| PaginatedRequestParams::default().with_cursor(Some(cursor))),
                )
                .await
                .map_err(upstream_error_to_mcp)?;
            if let Some(search) = page.tools.iter().find(|tool| tool.name == "search") {
                let supported = search
                    .input_schema
                    .get("properties")
                    .and_then(|v| v.as_object())
                    .is_some_and(|properties| properties.contains_key("dedup"));
                *cached = Some(supported);
                return Ok(supported);
            }
            match page.next_cursor {
                Some(next) if seen.insert(next.clone()) => cursor = Some(next),
                Some(_) => {
                    return Err(McpError::internal_error(
                        "mcp proxy: repeated tools/list pagination cursor",
                        None,
                    ))
                }
                None => {
                    *cached = Some(false);
                    return Ok(false);
                }
            }
        }
    }

    /// Relay a `tools/call` to the upstream unchanged.
    async fn relay(&self, request: CallToolRequestParams) -> Result<CallToolResult, McpError> {
        self.upstream
            .call_tool(request)
            .await
            .map_err(upstream_error_to_mcp)
    }

    /// `search`: intersect the caller's `stores` with the scope, or inject
    /// the whole scope when they named none.
    async fn call_search_scoped(
        &self,
        mut request: CallToolRequestParams,
        scope: &ProxyScope,
    ) -> Result<CallToolResult, McpError> {
        let args = request.arguments.get_or_insert_with(Default::default);

        // `null` is treated as absent, matching `#[serde(default)]` on
        // `SearchArgs::stores`. An explicitly empty array is *also* absent as
        // far as `select_mcp_stores` is concerned (it means "all stores"), so
        // it must be filled in too rather than passed through to mean "every
        // store the daemon has".
        let requested: Option<Vec<String>> = match args.get("stores") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::Array(items)) if items.is_empty() => None,
            Some(serde_json::Value::Array(items)) => {
                let mut names = Vec::new();
                for item in items {
                    match item.as_str() {
                        Some(s) => names.push(s.to_string()),
                        // A non-string entry can't name a store; let the
                        // upstream's own deserializer author that error
                        // rather than inventing a second dialect for it.
                        None => return self.relay(request).await,
                    }
                }
                Some(names)
            }
            // Wrong type entirely — same reasoning as above.
            Some(_) => return self.relay(request).await,
        };

        let effective: Vec<String> = match requested {
            None => scope.allowed_ids.clone(),
            Some(names) => {
                let mut ids = Vec::new();
                for name in &names {
                    match scope.canonicalize(name) {
                        Ok(id) => ids.push(id),
                        Err(rejection) => return Ok(rejection),
                    }
                }
                ids
            }
        };

        args.insert("stores".to_string(), serde_json::json!(effective));
        self.relay(request).await
    }

    /// `get_document` / `get_chunks`: each takes a single, optional `store`
    /// argument that defaults to scanning every available store.
    ///
    /// An explicit value is canonicalized and scope-checked. Rejecting an
    /// out-of-scope explicit value is the load-bearing half: injecting only
    /// when absent would let a caller name any store on the daemon and read
    /// it, which is the exact leak this scoping exists to prevent.
    ///
    /// `list_documents`' `store` is required, not optional, so it is not
    /// handled here — see `call_list_documents_scoped`, which never injects
    /// a store on the caller's behalf.
    async fn call_single_store_scoped(
        &self,
        mut request: CallToolRequestParams,
        scope: &ProxyScope,
    ) -> Result<CallToolResult, McpError> {
        let args = request.arguments.get_or_insert_with(Default::default);

        match args.get("store") {
            Some(serde_json::Value::String(value)) => {
                let id = match scope.canonicalize(value) {
                    Ok(id) => id,
                    Err(rejection) => return Ok(rejection),
                };
                args.insert("store".to_string(), serde_json::json!(id));
                self.relay(request).await
            }
            // Present but not a string: let the upstream's deserializer
            // author that error, as in `call_search_scoped`.
            Some(v) if !v.is_null() => self.relay(request).await,
            // Absent. These tools take one store, so a multi-store scope
            // can't be expressed in a single call — try each scoped store in
            // order and keep the first hit. That preserves the documented
            // "omitted store scans every available store, first match wins"
            // behavior (specs/05-surfaces.md §4), narrowed to the scope,
            // instead of degrading it into "you must now always pass store".
            _ => {
                let mut last: Option<CallToolResult> = None;
                for id in &scope.allowed_ids {
                    let mut attempt = request.clone();
                    attempt
                        .arguments
                        .get_or_insert_with(Default::default)
                        .insert("store".to_string(), serde_json::json!(id));
                    let result = self.relay(attempt).await?;
                    if result.is_error != Some(true) {
                        return Ok(result);
                    }
                    last = Some(result);
                }
                // Every scoped store said no — return the last store's own
                // error (a genuine `resource_not_found` from the upstream)
                // rather than inventing one. An empty scope has no upstream
                // answer at all, so it gets a scope rejection.
                Ok(last.unwrap_or_else(|| scope_rejection("<none>", &scope.allowed_names())))
            }
        }
    }

    /// `list_documents`: unlike `search`'s `stores` and `get_document`'s/
    /// `get_chunks`'s `store`, `ListDocumentsArgs::store` is required — there
    /// is no "scan every available store" default to fall back to. An
    /// omitted `store` must surface the same missing-required-argument error
    /// a caller would get in embedded mode or an unscoped proxy, not silently
    /// resolve to some scoped store, so this never injects one: an explicit
    /// value is canonicalized and scope-checked exactly like
    /// `call_single_store_scoped`'s explicit-value arm, and anything else
    /// (absent, `null`, or wrong-typed) is relayed unmodified, letting the
    /// upstream's own required-argument deserialization error surface.
    async fn call_list_documents_scoped(
        &self,
        mut request: CallToolRequestParams,
        scope: &ProxyScope,
    ) -> Result<CallToolResult, McpError> {
        let args = request.arguments.get_or_insert_with(Default::default);

        match args.get("store") {
            Some(serde_json::Value::String(value)) => {
                let id = match scope.canonicalize(value) {
                    Ok(id) => id,
                    Err(rejection) => return Ok(rejection),
                };
                args.insert("store".to_string(), serde_json::json!(id));
                self.relay(request).await
            }
            _ => self.relay(request).await,
        }
    }

    /// `list_stores`: relay, then drop out-of-scope stores from the answer.
    ///
    /// Filtering the *response* (rather than refusing the call) keeps the
    /// tool useful — an agent still discovers what it may read — while making
    /// stores it may not read unenumerable, so it cannot even learn their
    /// names to try them in `search`.
    async fn call_list_stores_scoped(
        &self,
        request: CallToolRequestParams,
        scope: &ProxyScope,
    ) -> Result<CallToolResult, McpError> {
        let result = self.relay(request).await?;
        if result.is_error == Some(true) {
            return Ok(result);
        }

        let Some(mut parsed) = parse_result_json(&result) else {
            // Unparseable payload: the upstream answered in a shape this
            // build doesn't recognize. Withhold it rather than pass an
            // unfiltered store list through — failing closed is the only
            // safe direction for an access-scoping filter.
            return Ok(scope_rejection(
                "<unfilterable list_stores response>",
                &scope.allowed_names(),
            ));
        };

        let Some(stores) = parsed.get_mut("stores").and_then(|s| s.as_array_mut()) else {
            return Ok(scope_rejection(
                "<unfilterable list_stores response>",
                &scope.allowed_names(),
            ));
        };
        stores.retain(|s| {
            s.get("id")
                .and_then(|i| i.as_str())
                .is_some_and(|id| scope.allows(id))
        });

        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&parsed).unwrap_or_default(),
        )]))
    }
}

/// Ask the upstream for its store set via its own `list_stores` tool.
async fn fetch_upstream_stores(
    upstream: &RunningService<RoleClient, rmcp::model::ClientConfig>,
) -> Result<Vec<UpstreamStore>, ProxyConnectError> {
    // A rejected bearer or a rate-limited refresh is read from this
    // request's own error, as during the handshake; anything else about the
    // call or its answer means the daemon is not usable as an upstream.
    let result = upstream
        .call_tool(CallToolRequestParams::new("list_stores"))
        .await
        .map_err(connect_error_from_service)?;
    parse_upstream_stores(&result).map_err(ProxyConnectError::Unreachable)
}

fn parse_upstream_stores(result: &CallToolResult) -> anyhow::Result<Vec<UpstreamStore>> {
    if result.is_error == Some(true) {
        anyhow::bail!("upstream list_stores returned an error result");
    }
    let parsed = parse_result_json(result)
        .ok_or_else(|| anyhow::anyhow!("upstream list_stores returned no parseable JSON"))?;
    let stores = parsed
        .get("stores")
        .and_then(|s| s.as_array())
        .ok_or_else(|| anyhow::anyhow!("upstream list_stores response has no `stores` array"))?;

    let mut out = Vec::with_capacity(stores.len());
    for s in stores {
        let (Some(id), Some(name)) = (
            s.get("id").and_then(|v| v.as_str()),
            s.get("name").and_then(|v| v.as_str()),
        ) else {
            anyhow::bail!("upstream list_stores entry is missing `id` or `name`");
        };
        out.push(UpstreamStore {
            id: id.to_string(),
            name: name.to_string(),
        });
    }
    Ok(out)
}

/// Parse the JSON body every localdb MCP tool returns as its single text
/// content item (see `tools::success_json`).
fn parse_result_json(result: &CallToolResult) -> Option<serde_json::Value> {
    let text = &result.content.first()?.as_text()?.text;
    serde_json::from_str(text).ok()
}

/// Unwrap a `Peer<RoleClient>` call's `ServiceError` back into the tier the
/// upstream itself chose.
///
/// `ServiceError::McpError` is the upstream's own protocol-level `ErrorData`
/// — e.g. the "tool not found" error `handler::McpHandler`'s macro-generated
/// dispatch returns for an unregistered name (see `lib.rs`'s two-tier error
/// model doc) — and is forwarded unchanged so that tier survives the extra
/// hop. Any other `ServiceError` variant (transport closed, timeout, ...) is
/// a failure of the proxy hop itself, not a re-tiering of an upstream
/// answer: the upstream never got to answer at all, so there is no tier of
/// *its* to preserve. Those become a fresh protocol-level `internal_error`.
fn upstream_error_to_mcp(err: ServiceError) -> McpError {
    match err {
        ServiceError::McpError(e) => e,
        other => {
            McpError::internal_error(format!("mcp proxy: upstream request failed: {other}"), None)
        }
    }
}

impl ServerHandler for ProxyHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("localdb", env!("CARGO_PKG_VERSION")))
    }

    /// Relayed unchanged in both modes: the tool *set* is store-independent
    /// — the same five read-only tools regardless of which stores are in
    /// scope — so there is nothing here to filter.
    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        self.upstream
            .list_tools(request)
            .await
            .map_err(upstream_error_to_mcp)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        // rmcp's handler returns `CallToolResponse`, which also models an
        // input-required reply; every path here completes the call.
        let result: Result<CallToolResult, McpError> = async {
            if request.name == "search" {
                let mode = match request
                    .arguments
                    .as_ref()
                    .and_then(|args| args.get("dedup"))
                {
                    None => localdb_core::SearchDedup::default(),
                    Some(value) => {
                        match serde_json::from_value::<localdb_core::SearchDedup>(value.clone()) {
                            Ok(mode) => mode,
                            Err(error) => {
                                return Ok(crate::tools::typed_error(
                                    "invalid_request",
                                    format!("invalid dedup mode: {error}"),
                                ))
                            }
                        }
                    }
                };
                if mode != localdb_core::SearchDedup::Off && !self.supports_search_dedup().await? {
                    return Ok(crate::tools::typed_error(
                        "daemon_capability_unavailable",
                        "the running daemon does not support search grouping; restart it, use \
                         embedded mode, or pass dedup: off",
                    ));
                }
            }
            let Some(scope) = &self.scope else {
                // Unscoped relay after search compatibility validation,
                // including unknown tool names — the upstream owns "tool not
                // found".
                return self.relay(request).await;
            };

            match request.name.as_ref() {
                "search" => self.call_search_scoped(request, scope).await,
                "get_document" | "get_chunks" => {
                    self.call_single_store_scoped(request, scope).await
                }
                "list_documents" => self.call_list_documents_scoped(request, scope).await,
                "list_stores" => self.call_list_stores_scoped(request, scope).await,
                // Deliberately a denylist-free allowlist: a scoped session
                // relays only the five tools whose store semantics are known
                // here. Falling through to a verbatim relay would mean the first
                // mutating tool ever added (`--allow-write`, specs/05-surfaces.md
                // §4) silently bypasses the scope on the day it lands. Making
                // that a compile-time-visible gap is the point — the tripwire is
                // `mcp_tool_set_identical_with_and_without_allow_write`.
                other => Ok(CallToolResult::error(vec![ContentBlock::text(
                    serde_json::to_string_pretty(&serde_json::json!({
                        "error": {
                            "code": "invalid_request",
                            "message": format!(
                                "tool '{other}' has no --store scoping rule, so it cannot be \
                                 served on a store-scoped MCP session; re-run `localdb mcp` \
                                 without --store to reach it"
                            ),
                        }
                    }))
                    .unwrap_or_default(),
                )])),
            }
        }
        .await;
        result.map(CallToolResponse::from)
    }
}

#[cfg(test)]
mod tests;
