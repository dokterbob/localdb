use std::collections::HashSet;
use std::path::{Path, PathBuf};

use localdb_core::Error;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};

/// Parsed global CLI flags, forwarded to every command handler.
#[derive(Clone)]
pub struct CliContext {
    /// Path to config file (if --config was given).
    pub config: Option<PathBuf>,
    /// Whether --json was specified.
    pub json: bool,
    /// Store name filters (from --store flags).
    pub stores: Vec<String>,
    /// Whether --yes was given (skip confirmation prompts).
    pub yes: bool,
    /// Daemon URL override, read once from `LOCALDB_DAEMON_URL` at startup.
    pub daemon_url: Option<String>,
    /// Config file path from `LOCALDB_CONFIG` env var, read once at startup.
    pub config_env: Option<PathBuf>,
    /// Bearer secret from `LOCALDB_API_KEY`, read once at startup. Overrides
    /// any `credentials.json` entry for daemon-attached requests
    /// (specs/03-config.md §6).
    pub api_key: Option<String>,
}

/// Redacts `api_key`: a derived `Debug` would print the bearer secret into
/// logs and test failure output.
impl std::fmt::Debug for CliContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CliContext")
            .field("config", &self.config)
            .field("json", &self.json)
            .field("stores", &self.stores)
            .field("yes", &self.yes)
            .field("daemon_url", &self.daemon_url)
            .field("config_env", &self.config_env)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Result of probing the daemon socket.
pub enum DaemonState {
    /// A daemon is running and reachable.
    Running { base_url: String },
    /// No daemon detected; use embedded mode.
    NotRunning,
}

/// Check whether a daemon HTTP endpoint is reachable by probing its TCP port.
///
/// Returns `true` if a TCP connection to the host:port can be established within
/// 2 seconds, indicating the daemon process is alive. Returns `false` on
/// connection refused, timeout, or parse failure (stale / never-started socket).
///
/// We use a plain `std::net::TcpStream` so this function is safe to call from
/// both sync and async contexts (no nested tokio runtime needed).
fn probe_daemon_health(base_url: &str) -> bool {
    probe_daemon_health_inner(base_url).unwrap_or(false)
}

pub(crate) fn probe_daemon_health_inner(base_url: &str) -> Option<bool> {
    use std::net::ToSocketAddrs;

    // Strip scheme prefix and path to extract the host:port portion.
    let host_port = base_url
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()?;

    // Detect port robustly, handling bracketed IPv6 (e.g. [::1], [::1]:8080).
    let addr_str: String = if host_port.starts_with('[') {
        // Bracketed IPv6 literal.
        if host_port.contains("]:") {
            // Port present: [::1]:8080 — use as-is.
            host_port.to_string()
        } else {
            // No port: [::1] — add default.
            format!("{}:80", host_port)
        }
    } else if host_port.contains(':') {
        // host:port
        host_port.to_string()
    } else {
        format!("{}:80", host_port)
    };

    // Resolve to a socket address (handles both IP literals and hostnames).
    let sock_addr = addr_str.to_socket_addrs().ok()?.next()?;

    Some(
        std::net::TcpStream::connect_timeout(&sock_addr, std::time::Duration::from_secs(2)).is_ok(),
    )
}

/// Probe the daemon socket for a given data directory.
///
/// Returns `DaemonState::Running` if the socket file is present (MVP check).
/// The base_url is resolved in priority order:
///   1. `daemon_url_override` (from `LOCALDB_DAEMON_URL`, read once at startup)
///   2. Content of `daemon.url` (the discovery file the daemon writes at startup
///      with its actual client-reachable base URL — see `server::socket::UrlFileGuard`)
///   3. Default `http://127.0.0.1:7700`, for daemons started before `daemon.url`
///      existed or if the file is missing/unreadable
///
/// Returns `DaemonState::NotRunning` if neither the override is set nor the
/// socket file exists.
///
/// The returned `base_url` has no trailing `/`, whichever source it came
/// from: it is both the credentials key and the prefix every endpoint path
/// is appended to, so `https://gateway.example/team/` must yield
/// `https://gateway.example/team` — the key `login` stored — and
/// `…/team/token`, not `…/team//token`.
pub fn probe_daemon(data_dir: &Path, daemon_url_override: Option<&str>) -> DaemonState {
    if let Some(url) = daemon_url_override {
        return DaemonState::Running {
            base_url: crate::credentials::normalize_base_url(url).to_string(),
        };
    }

    let socket_path = data_dir.join("daemon.sock");
    let url_path = data_dir.join("daemon.url");
    if socket_path.exists() {
        // `daemon.sock` itself is a live Unix socket, not a text file — the
        // daemon records its actual base URL separately in `daemon.url` so
        // discovery works for non-default binds/ports, not just 127.0.0.1:7700.
        let base_url = std::fs::read_to_string(&url_path)
            .ok()
            .map(|s| crate::credentials::normalize_base_url(s.trim()).to_string())
            .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
            .unwrap_or_else(|| "http://127.0.0.1:7700".to_string());

        // Probe the daemon with a health check to detect stale socket files.
        // A stale socket exists when a previous daemon crashed without cleaning up.
        // We perform the probe via a one-shot tokio runtime (same pattern as daemon_request).
        let health_url = format!("{}/v1/status", base_url);
        let reachable = probe_daemon_health(&health_url);

        if reachable {
            DaemonState::Running { base_url }
        } else {
            // Stale socket: remove it (and any discovery URL file) and report not running.
            let _ = std::fs::remove_file(&socket_path);
            let _ = std::fs::remove_file(&url_path);
            DaemonState::NotRunning
        }
    } else {
        DaemonState::NotRunning
    }
}

// ---------------------------------------------------------------------------
// Daemon HTTP client — specs/05-surfaces.md §2, specs/01-architecture.md §3
// ---------------------------------------------------------------------------
//
// When a daemon is running, mutating commands route to its REST API instead of
// writing directly to the embedded store. This thin client issues the
// appropriate HTTP requests and maps responses to exit codes.

/// Expiry margin for proactively refreshing a still-valid access token
/// before it is actually used: a request that would otherwise land just
/// past expiry (network latency, clock skew) gets a fresh token instead of
/// a guaranteed 401. Applied by the `needs_refresh`
/// check, shared by every call site through `fresh_bearer_for_url`.
const REFRESH_MARGIN_SECS: i64 = 30;

pub(crate) fn resolved_config_file(ctx: &CliContext) -> Option<std::path::PathBuf> {
    let options = localdb_core::config::loader::LoadOptions {
        config_path: ctx.config.clone(),
        ..Default::default()
    };
    localdb_core::config::loader::resolve_config_path(&options, ctx.config_env.as_deref()).ok()
}

/// Build a `reqwest::Client` with a fixed request timeout. The one place
/// every daemon-bound HTTP exchange in `cli` builds its client, so a change
/// to client defaults only has to happen here instead of at each call site.
///
/// Redirects are never followed: the daemon's API never redirects, so a
/// `3xx` comes from something in front of it — an SSO gateway, say — and is
/// returned to the caller as the unsuccessful response it is. Followed, a
/// `302` on `/revoke` would turn into a `GET` of the gateway's sign-in page,
/// whose `200` would read as a successful revocation and let logout delete
/// tokens that are still live.
pub(crate) fn build_http_client(timeout: std::time::Duration) -> Result<reqwest::Client, Error> {
    reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| Error::Internal {
            message: format!("cannot build HTTP client: {}", e),
            correlation_id: "daemon_client_build".to_string(),
        })
}

/// Issue one HTTP request, with an explicit bearer override (rather than
/// re-resolving it from `ctx`/`credentials.json`) so a post-refresh retry
/// can use the freshly rotated access token without a second file lookup.
async fn send_once(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    body: Option<&serde_json::Value>,
    bearer: Option<&str>,
) -> Result<(reqwest::StatusCode, serde_json::Value), Error> {
    let mut req = client.request(method, url);
    if let Some(secret) = bearer {
        req = req.bearer_auth(secret);
    }
    if let Some(b) = body {
        req = req.json(b);
    }
    let resp = req.send().await.map_err(|_| Error::DaemonUnreachable)?;
    let status = resp.status();
    let json: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    Ok((status, json))
}

/// Parse a response's `Retry-After` header in either form RFC 9110 allows:
/// delay-seconds (`"7"`) or an HTTP-date (`"Wed, 21 Oct 2026 07:28:00
/// GMT"`), a date in the past reading as a zero wait. `None` for a missing
/// or unparseable header, so a caller can fall back to its own interval
/// rather than fail on a header it cannot read. The result is not clamped
/// to anything a caller needs — callers apply their own bound (see
/// `cmds::login`'s `MAX_RATE_LIMIT_WAIT`).
pub(crate) fn retry_after_duration(
    headers: &reqwest::header::HeaderMap,
) -> Option<std::time::Duration> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(fetch::http::retry::parse_retry_after)
}

/// Whether the daemon turned a request away before its handler ran: a `429`
/// from the per-address rate limiter, or a `503` carrying a readable
/// `Retry-After` from the public auth routes' in-flight cap. Either way the
/// request had no effect and the identical request may be sent again later.
/// A `503` without `Retry-After` is an ordinary failure.
pub(crate) fn response_was_throttled(
    status: reqwest::StatusCode,
    retry_after: Option<std::time::Duration>,
) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || (status == reqwest::StatusCode::SERVICE_UNAVAILABLE && retry_after.is_some())
}

/// Why [`redeem_refresh_token`] produced no new token.
enum RedeemFailure {
    /// `/token` was throttled ([`response_was_throttled`]): the daemon
    /// refused the request before the refresh token was looked at, so it is
    /// unspent and the session is not over — only this attempt is.
    RateLimited,
    /// Anything else: the daemon unreachable, the refresh token rejected
    /// (expired or revoked), or an unusable answer.
    Failed,
}

/// Redeem `refresh_token` against `base_url`'s `/token` endpoint, returning
/// the new access token and the rotated `CredentialEntry` to persist. Pure
/// HTTP exchange — callers own the credentials-file lookup and write so
/// this can be shared by both the retry-on-401 path
/// (`try_refresh_and_persist`) and the proactive pre-connect path
/// (`fresh_bearer_for_url`).
async fn redeem_refresh_token(
    base_url: &str,
    refresh_token: &str,
) -> Result<(String, crate::credentials::CredentialEntry), RedeemFailure> {
    let client =
        build_http_client(std::time::Duration::from_secs(30)).map_err(|_| RedeemFailure::Failed)?;
    let token_url = format!("{base_url}/token");
    let resp = client
        .post(&token_url)
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            // The daemon binds every session to the client that logged
            // in, and `localdb login` always logs in as this one.
            ("client_id", localdb_core::auth::LOCALDB_CLI_CLIENT_ID),
        ])
        .send()
        .await
        .map_err(|_| RedeemFailure::Failed)?;
    if response_was_throttled(resp.status(), retry_after_duration(resp.headers())) {
        return Err(RedeemFailure::RateLimited);
    }
    if !resp.status().is_success() {
        return Err(RedeemFailure::Failed);
    }
    let json: serde_json::Value = resp.json().await.map_err(|_| RedeemFailure::Failed)?;
    let access_token = json
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or(RedeemFailure::Failed)?
        .to_string();
    let new_refresh_token = json
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let expires_in = json
        .get("expires_in")
        .and_then(|v| v.as_i64())
        .unwrap_or(3600);

    let new_entry = crate::credentials::CredentialEntry {
        secret: None,
        access_token: Some(access_token.clone()),
        refresh_token: new_refresh_token.or_else(|| Some(refresh_token.to_string())),
        access_expires_at: Some(localdb_core::auth::rfc3339_from_now(expires_in)),
    };
    Ok((access_token, new_entry))
}

/// A reactive refresh the daemon throttled (rate limiter or in-flight cap):
/// the session may well be fine, so this is "retry later" (exit 5), not
/// "log in again".
fn refresh_rate_limited() -> Error {
    Error::RateLimited {
        message: "the daemon is rate-limiting or too busy to refresh tokens; retry later"
            .to_string(),
    }
}

/// The bearer configured through `LOCALDB_API_KEY`, if any; an empty value
/// counts as unset.
fn env_api_key(ctx: &CliContext) -> Option<&str> {
    ctx.api_key.as_deref().filter(|key| !key.is_empty())
}

/// The error for a `401` that no refresh recovered from. The one place its
/// wording lives, so every daemon-attached command and the MCP proxy
/// explain the same state the same way: no credential sent, a rejected
/// `LOCALDB_API_KEY` (which `localdb login` alone cannot fix, since the
/// variable overrides the cached login), or a rejected cached credential.
pub(crate) fn unauthorized_error(ctx: &CliContext, credential_sent: bool) -> Error {
    let message = if !credential_sent {
        "not authenticated; run `localdb login` or set LOCALDB_API_KEY"
    } else if env_api_key(ctx).is_some() {
        "LOCALDB_API_KEY rejected or expired; set a valid key, or unset it and run `localdb login`"
    } else {
        "credentials rejected or expired; run `localdb login` to re-authenticate"
    };
    Error::Unauthorized {
        message: message.to_string(),
    }
}

/// Attempt a refresh-grant exchange for the refresh token stored (if any)
/// under exactly `base_url` — the daemon's base URL, never a request URL —
/// against that daemon's `/token` endpoint, persisting the rotated pair on
/// success. Returns the new access token to retry with, or `None` if there
/// was nothing to refresh, no entry is stored for `base_url`, or the
/// refresh itself failed — either way
/// the caller falls through to surfacing the original rejection (a 401 for
/// `daemon_request_async`, the presented bearer for
/// `cmds::surface::CliBearerSource::refresh`). `Err` is
/// `Error::RateLimited`: `/token` was throttled (a `429`, or a `503` with
/// `Retry-After`), so the session was not judged at all.
///
/// Skipped entirely when `ctx.api_key` (`LOCALDB_API_KEY`) is set: a
/// statically configured bearer isn't part of the login token-pair rotation
/// model, so there is nothing to refresh.
pub(crate) async fn try_refresh_and_persist(
    ctx: &CliContext,
    base_url: &str,
    rejected: Option<&str>,
) -> Result<Option<String>, Error> {
    refresh_cached_bearer(ctx, base_url, rejected).await
}

/// Test-only rendezvous between two concurrent callers of
/// `refresh_cached_bearer`, used to prove the credential lock genuinely
/// serializes a race rather than the test merely running sequentially.
/// A no-op unless `LOCALDB_TEST_REFRESH_READY_DIR` is set (it never is
/// outside `concurrent_processes_share_one_refresh_and_preserve_other_origins`'s
/// own child processes): writes this process's marker file, named after
/// `LOCALDB_TEST_REFRESH_WORKER_ID`, then blocks until the sibling worker's
/// marker also appears, bounded so a stuck sibling fails the test loudly
/// instead of hanging it.
#[cfg(test)]
fn rendezvous_before_credential_lock() {
    let Ok(dir) = std::env::var("LOCALDB_TEST_REFRESH_READY_DIR") else {
        return;
    };
    let my_id = std::env::var("LOCALDB_TEST_REFRESH_WORKER_ID").unwrap();
    let sibling_id = if my_id == "0" { "1" } else { "0" };
    std::fs::write(
        std::path::Path::new(&dir).join(format!("prelock-{my_id}")),
        b"",
    )
    .unwrap();
    let sibling_marker = std::path::Path::new(&dir).join(format!("prelock-{sibling_id}"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !sibling_marker.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "sibling worker did not reach the pre-lock rendezvous in time"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// One serialized path for reactive HTTP refresh and proactive refresh
/// alike. `rejected` is the bearer sent by the failed request, not a new
/// cache lookup. `base_url` is the daemon's base URL, looked up as an exact
/// credentials-file key (modulo a trailing slash), never a request URL.
///
/// `Err` only for a reactive refresh (`rejected` set) that `/token`
/// rate-limited; a proactive one keeps the current token instead.
pub(crate) async fn refresh_cached_bearer(
    ctx: &CliContext,
    base_url: &str,
    rejected: Option<&str>,
) -> Result<Option<String>, Error> {
    if let Some(key) = env_api_key(ctx) {
        return Ok(rejected.is_none().then(|| key.to_string()));
    }
    let Some(config_file) = resolved_config_file(ctx) else {
        return Ok(None);
    };
    let path = crate::credentials::credentials_path(&config_file);
    // Ordinary reads need no writable directory or lock: rename makes them atomic.
    let Some(entry) = crate::credentials::lookup_entry(&path, base_url) else {
        return Ok(None);
    };
    if !needs_refresh(&entry, rejected) {
        return Ok(entry.access_token.or(entry.secret));
    }
    let current = entry.access_token.clone().or_else(|| entry.secret.clone());
    #[cfg(test)]
    rendezvous_before_credential_lock();
    let Some(lock) = crate::credentials::CredentialLock::acquire(&path)
        .await
        .ok()
    else {
        // A still-usable token must not be dropped just because a proactive
        // refresh can't take the lock (read-only credentials dir, or
        // something else occupying the lock path) — only a bearer the
        // daemon already rejected must never be reused.
        return Ok(if rejected.is_none() { current } else { None });
    };
    refresh_under_lock(&lock, base_url, rejected).await
}

/// Whether `entry`'s bearer must be replaced before use: its access token
/// expires within `REFRESH_MARGIN_SECS`, or it is the bearer the daemon just
/// `rejected`.
fn needs_refresh(entry: &crate::credentials::CredentialEntry, rejected: Option<&str>) -> bool {
    let current = entry.access_token.as_deref().or(entry.secret.as_deref());
    let due = entry.access_token.is_some()
        && entry
            .access_expires_at
            .as_deref()
            .is_some_and(|at| localdb_core::auth::expires_within(at, REFRESH_MARGIN_SECS));
    due || rejected.is_some_and(|old| current == Some(old))
}

/// The part of `refresh_cached_bearer` that runs with the credential lock
/// held: re-read the entry, redeem its refresh token if it still needs one,
/// and persist the rotated pair. Borrows the lock so the caller keeps holding
/// it until the result is final.
async fn refresh_under_lock(
    lock: &crate::credentials::CredentialLock,
    base_url: &str,
    rejected: Option<&str>,
) -> Result<Option<String>, Error> {
    let Some(entry) = lock.lookup(base_url) else {
        return Ok(None);
    };
    let current = entry.access_token.clone().or_else(|| entry.secret.clone());
    // A process that waited for the lock must recheck the replacement entry.
    if needs_refresh(&entry, rejected) {
        if let Some(refresh) = entry.refresh_token {
            match redeem_refresh_token(base_url, &refresh).await {
                Ok((access, updated)) => {
                    return Ok(lock.write(base_url, updated).ok().map(|()| access));
                }
                Err(RedeemFailure::RateLimited) if rejected.is_some() => {
                    return Err(refresh_rate_limited());
                }
                Err(_) => {}
            }
        }
        return Ok(if rejected.is_none() { current } else { None });
    }
    Ok(current)
}

/// Resolve a fresh bearer for a request to `url`, refreshing an expired or
/// soon-to-expire cached access token before handing it back instead of
/// after a guaranteed 401:
///
/// 1. A non-empty `ctx.api_key` (`LOCALDB_API_KEY`/`--api-key`) wins
///    unchanged, with no refresh — a statically configured bearer isn't
///    part of the login token-pair rotation model.
/// 2. Otherwise, the `credentials.json` entry stored under exactly
///    `base_url` — the daemon's base URL, not the request URL — is looked
///    up. A credential is only ever sent to the daemon it was issued for:
///    an entry for `https://example.com` is not used for a daemon served
///    at `https://example.com/team`, which may be a different daemon with
///    different users. No entry means no bearer at all (fine against an
///    open-mode daemon).
/// 3. The matched entry is then run through `refresh_cached_bearer`'s
///    proactive-refresh check, so a token that is expired or due to expire
///    within `REFRESH_MARGIN_SECS` is redeemed before use.
///
/// Used by every daemon-bound CLI request: `daemon_request_async` (which
/// keeps its own 401 retry as a backstop for a token that expires mid-flight
/// or is revoked out of band), the job-attach SSE path, and the MCP
/// daemon-proxy's `current()` bearer.
pub(crate) async fn fresh_bearer_for_url(ctx: &CliContext, base_url: &str) -> Option<String> {
    if let Some(key) = env_api_key(ctx) {
        return Some(key.to_string());
    }
    // A proactive refresh never fails: it falls back to the current token.
    refresh_cached_bearer(ctx, base_url, None)
        .await
        .ok()
        .flatten()
}

/// Send one request to `url` on the daemon at `base_url` (`url` is built
/// from `base_url`; the credential is selected by `base_url` alone, see
/// [`fresh_bearer_for_url`]), retrying once with a refreshed token on a
/// `401`.
pub(crate) async fn daemon_request_async(
    ctx: &CliContext,
    base_url: &str,
    method: reqwest::Method,
    url: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, Error> {
    debug_assert!(url.starts_with(base_url), "request URL outside the daemon");
    let client = build_http_client(std::time::Duration::from_secs(30))?;
    let bearer = fresh_bearer_for_url(ctx, base_url).await;
    let (status, json) = send_once(
        &client,
        method.clone(),
        url,
        body.as_ref(),
        bearer.as_deref(),
    )
    .await?;

    if status == reqwest::StatusCode::UNAUTHORIZED {
        if let Some(new_access) = try_refresh_and_persist(ctx, base_url, bearer.as_deref()).await? {
            let (status2, json2) =
                send_once(&client, method, url, body.as_ref(), Some(&new_access)).await?;
            return if status2.is_success() {
                Ok(json2)
            } else if status2 == reqwest::StatusCode::UNAUTHORIZED {
                Err(unauthorized_error(ctx, true))
            } else {
                Err(daemon_response_error(status2, &json2))
            };
        }
        return Err(unauthorized_error(ctx, bearer.is_some()));
    }

    if status.is_success() {
        Ok(json)
    } else {
        Err(daemon_response_error(status, &json))
    }
}

/// The show-once secret in the `2xx` response to a request that created it
/// (`key create`'s `secret`, `invite create`'s `token`), from the field
/// `field`. A response without a non-empty one — a body that is not JSON
/// at all (a gateway's page, a truncated read), or one lacking the field —
/// is an error rather than a success with an empty secret: the daemon may
/// well have created the credential, so the error says how to revoke it
/// (`localdb {command} revoke <id>`, naming the id when the response
/// carries one). Never retried: a retry would create a second one.
pub(crate) fn created_secret(
    response: &serde_json::Value,
    field: &str,
    command: &str,
) -> Result<String, Error> {
    if let Some(secret) = response
        .get(field)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        return Ok(secret.to_string());
    }
    let id = response
        .get("id")
        .and_then(|v| v.as_str())
        .map(localdb_core::auth::escape_control_chars);
    let hint = match id {
        Some(id) => format!("revoke {command} {id} with `localdb {command} revoke {id}`"),
        None => {
            format!("check `localdb {command} list` and revoke any {command} you do not expect")
        }
    };
    Err(Error::Internal {
        message: format!(
            "the daemon created the {command} but its response was incomplete (no {field}); {hint}"
        ),
        correlation_id: "daemon_incomplete_secret".to_string(),
    })
}

/// Map a daemon HTTP error body's stable `code` string (see
/// `server/src/error.rs` and specs/05-surfaces.md §5) to a `core::Error`.
///
/// Delegates the code -> variant mapping to [`Error::from_code`] — the same
/// mapping `cli::job_attach::finish_job` uses to reconstruct a failed daemon
/// job's typed error from its `error_code`/`error` fields, so the two
/// boundaries (HTTP error bodies, job terminal state) never drift apart. Only
/// the fallback for a code `from_code` doesn't recognize (an unknown/newer
/// code, or `internal`/`unsupported_format`/`extraction_failed`, none of
/// which round-trip through a single message string) is specific to this
/// call site: it folds the HTTP status into the message, which `from_code`
/// has no access to.
pub(crate) fn daemon_response_error(
    status: reqwest::StatusCode,
    body: &serde_json::Value,
) -> Error {
    decode_daemon_error(
        body.get("code")
            .and_then(|v| v.as_str())
            .unwrap_or("internal"),
        body.get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("daemon error")
            .to_string(),
        status,
    )
}

fn decode_daemon_error(code: &str, msg: String, status: reqwest::StatusCode) -> Error {
    Error::from_code(code, msg.clone()).unwrap_or_else(|| Error::Internal {
        message: format!("daemon returned {}: {}", status.as_u16(), msg),
        correlation_id: "daemon_http".to_string(),
    })
}

/// RFC 3986 "unreserved" characters (`ALPHA / DIGIT / "-" / "." / "_" /
/// "~"`) are left unencoded; everything else is percent-encoded.
const PATH_SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Percent-encode a single user- or daemon-controlled value for safe
/// inclusion in a daemon request URL — whether as a path segment (a store
/// name, a source id) or a query value (a pagination cursor).
///
/// Without this, a store name containing a URL-structural character (`#`,
/// `?`, `/`) interpolated raw via `format!` silently retargets the request:
/// `"a#b"` in `format!("{base_url}/v1/stores/{name}/sources")` parses as
/// path `/v1/stores/a` with fragment `b/sources` — the fragment is never
/// sent to the server at all, so the request hits `GET /v1/stores/a`
/// instead. The unreserved-only encoding here is safe in both the
/// path-segment and query-value position: percent-encoding round-trips
/// through `axum`'s `Path`/`Query` extractors regardless of which delimiter
/// the raw value happened to contain, so a value can never be split across a
/// URL structural boundary it didn't ask to cross. Over-encoding a character
/// that didn't strictly need it is harmless; under-encoding one that did is
/// this bug.
pub(crate) fn encode_path_segment(s: &str) -> String {
    utf8_percent_encode(s, PATH_SEGMENT).to_string()
}

/// Upper bound on pages walked by [`walk_daemon_pages`] — defense in depth
/// beyond the cursor-repeat guard below: even a daemon that never repeats a
/// cursor value cannot make the CLI paginate forever.
const MAX_DAEMON_PAGES: usize = 10_000;

/// Walk a paginated daemon list endpoint (`GET {base_url}{path}`, optionally
/// suffixed with `?cursor=<encoded>` or, when `path` already carries a query
/// string of its own, `&cursor=<encoded>`) to exhaustion, invoking `on_page` with
/// each page's raw `items` array. `on_page` returns `true` to stop walking
/// early (e.g. once a sought item has been found) or `false` to continue to
/// the next page. `path` must already be fully formed (any dynamic segment,
/// e.g. a store name or an existing `?filter=value` query string, pre-encoded
/// via [`encode_path_segment`]) — this function only ever appends the
/// cursor's query value itself, joined with `?` when `path` carries no query
/// string yet or `&` when it already does (e.g. `path` already ending in
/// `?source=<id>`), so the cursor is never merged into the same key as an
/// existing query parameter.
///
/// Shared by every daemon-routed command that paginates a list endpoint
/// (`resolve_daemon_store_scope`'s `GET /v1/stores` walk, `index`'s
/// `GET /v1/stores/{name}/sources` owner walk) so the two guards below can't
/// drift out of sync between call sites.
///
/// Guards against two failure modes a hostile or broken daemon response can
/// trigger:
/// - **Malformed page shape**: a response with a missing or non-array
///   `items` field is `Error::Internal`, not a silently-empty page. Without
///   this, a request that lands on the wrong endpoint (e.g. the
///   fragment-truncation bug `encode_path_segment` fixes) gets back a
///   differently-shaped body — a single resource object, say — and the old
///   `.unwrap_or_default()` swallowed that into an empty item list, which
///   `daemon_store_has_source` then read as a legitimate "not found in this
///   store" rather than an error.
/// - **Cursor cycles**: every `next_cursor` value returned is recorded in a
///   `HashSet`; a repeat of *any* previously-seen value — not just the
///   immediately-preceding one — is `Error::Internal` rather than an
///   infinite loop. A single "does this equal the previous cursor" check
///   only catches an immediate repeat; a daemon alternating between two (or
///   more) cursors never triggers it and loops forever. `MAX_DAEMON_PAGES`
///   additionally bounds the walk even against a daemon that never repeats a
///   cursor value at all.
pub(crate) async fn walk_daemon_pages(
    ctx: &CliContext,
    base_url: &str,
    path: &str,
    mut on_page: impl FnMut(&[serde_json::Value]) -> bool,
) -> Result<(), Error> {
    let mut cursor: Option<String> = None;
    let mut seen_cursors: HashSet<String> = HashSet::new();

    for _ in 0..MAX_DAEMON_PAGES {
        let url = match &cursor {
            Some(c) => {
                let sep = if path.contains('?') { '&' } else { '?' };
                format!("{base_url}{path}{sep}cursor={}", encode_path_segment(c))
            }
            None => format!("{base_url}{path}"),
        };
        let resp = daemon_request_async(ctx, base_url, reqwest::Method::GET, &url, None).await?;
        let items = resp
            .get("items")
            .and_then(|v| v.as_array())
            .ok_or_else(|| Error::Internal {
                message: format!(
                    "unexpected response shape from GET {path} (missing or non-array 'items' \
                     field)"
                ),
                correlation_id: "daemon_pagination_shape".to_string(),
            })?;

        if on_page(items) {
            return Ok(());
        }

        let next_cursor = resp
            .get("next_cursor")
            .and_then(|c| c.as_str())
            .map(str::to_string);
        match next_cursor {
            None => return Ok(()),
            Some(next) => {
                if !seen_cursors.insert(next.clone()) {
                    return Err(Error::Internal {
                        message: format!(
                            "daemon returned a repeating pagination cursor '{next}' for GET \
                             {path} — a cursor value was seen twice, which a well-behaved daemon \
                             never produces"
                        ),
                        correlation_id: "daemon_pagination_cycle".to_string(),
                    });
                }
                cursor = Some(next);
            }
        }
    }

    Err(Error::Internal {
        message: format!(
            "daemon pagination for GET {path} did not terminate within {MAX_DAEMON_PAGES} pages"
        ),
        correlation_id: "daemon_pagination_page_cap".to_string(),
    })
}

#[cfg(test)]
mod tests;
