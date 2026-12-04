//! `localdb login` / `logout` (specs/05-surfaces.md §2, §3.1).
//!
//! `login` drives the first-party OAuth2 authorization-code + PKCE flow
//! (`flow`) against a running daemon's `/authorize` + `/token` routes and
//! caches the resulting access/refresh token pair in `credentials.json`
//! (`crate::credentials::write_entry`). `logout` revokes the cached tokens
//! (`/revoke`, best-effort) and clears the cached entry.
//!
//! No domain logic lives here (specs/01-architecture.md §1) — this module
//! is thin HTTP-client orchestration: PKCE/state generation is
//! `core::auth::generate_pkce_pair`, validating a pasted or received
//! authorization response is `core::auth::parse_pasted_authorization`, the
//! auth-code state machine and redirect-uri policy are `server`/`core::auth`;
//! this just drives the HTTP round trips a browser would.

use localdb_core::{
    config::loader::{load_config, LoadOptions},
    Error,
};
use serde_json::json;

use crate::{
    credentials::CredentialEntry,
    daemon_client::{
        build_http_client, encode_path_segment, probe_daemon, resolved_config_file, CliContext,
        DaemonState,
    },
    normalize::{exit_err, print_json},
};

mod callback;
mod flow;

use flow::perform_login;

const CLIENT_ID: &str = localdb_core::auth::LOCALDB_CLI_CLIENT_ID;

/// `localdb login [--url <base>] [--no-browser] [--invite <token>]
/// [--name <name>]`
///
/// `--invite` takes an entirely different, browser-free path
/// (`perform_invite_login`) — see its doc comment for why direct redemption
/// is primary over forwarding to the `/authorize?invite=` consent page.
pub fn run_login(
    ctx: &CliContext,
    url: Option<&str>,
    no_browser: bool,
    invite: Option<&str>,
    name: Option<&str>,
) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_login_async(ctx, url, no_browser, invite, name));
}

pub(crate) async fn run_login_async(
    ctx: &CliContext,
    url: Option<&str>,
    no_browser: bool,
    invite: Option<&str>,
    name: Option<&str>,
) {
    // Run the credentials-file preflight (the file, if present, is readable
    // and parses) before resolving the base URL:
    // `resolve_login_base_url` can itself fail (`Error::DaemonUnreachable`
    // when no `--url` was given and no daemon is reachable) or have a side
    // effect (cleaning up stale discovery files), and a malformed
    // `credentials.json` must win over either of those rather than being
    // masked by them. `perform_login`/`perform_invite_login` keep their own
    // preflight call too, since each is also reachable (and tested)
    // independently of this entry point.
    if let Err(e) = credentials_file_ready(ctx) {
        exit_err(&e, ctx.json);
    }

    let base_url = resolve_login_base_url(ctx, url).await;

    if let Some(token) = invite {
        match perform_invite_login(
            ctx,
            &base_url,
            token,
            name,
            std::time::Duration::from_secs(1),
        )
        .await
        {
            Ok((_joined_name, bearer)) => report_login_success(ctx, &base_url, &bearer).await,
            Err(e) => exit_err(&e, ctx.json),
        }
        return;
    }

    // Output suppression keeps a graphical browser's messages off stdout
    // (and so out of `--json`); `browser_auto_open_allowed` keeps text-mode
    // browsers, which the opener would run in this terminal, from starting.
    let opener = |u: &str| {
        webbrowser::open_browser_with_options(
            webbrowser::Browser::Default,
            u,
            webbrowser::BrowserOptions::new().with_suppress_output(true),
        )
        .is_ok()
    };

    match perform_login(
        ctx,
        &base_url,
        no_browser || !flow::browser_auto_open_allowed(),
        opener,
        flow::terminal_paste_lines(),
        std::time::Duration::from_secs(300),
    )
    .await
    {
        Ok(bearer) => report_login_success(ctx, &base_url, &bearer).await,
        Err(e) => exit_err(&e, ctx.json),
    }
}

/// Report a completed login: look up the caller's resolved identity via
/// `GET /v1/auth/me`, using `bearer` — the credential the login flow that
/// just ran (OAuth or invite) obtained directly, not re-resolved through
/// `fresh_bearer_for_url`/`ctx.api_key`, which could belong to an entirely
/// different user (a `LOCALDB_API_KEY`/`--api-key` left over from another
/// session) and would then report the wrong identity, or fail, regardless
/// of whether the login that just ran succeeded. Shared by both the OAuth
/// and invite login paths, so the two report identically rather than the
/// invite path only ever knowing the name it asked for (not the daemon's
/// actual, possibly different, resolved role).
///
/// The identity lookup is best-effort: by the time this runs, the
/// credential is already persisted, so a failure here (timeout, error
/// status, malformed body) must not turn a successful login into a
/// non-zero exit — that would make automation re-run a login whose side
/// effect (e.g. consuming a single-use invite) already happened.
async fn report_login_success(ctx: &CliContext, base_url: &str, bearer: &str) {
    let result = build_login_result(ctx, base_url, bearer).await;
    print_login_result(ctx, &result);
}

/// The outcome of a completed login: the same `base_url`/`name`/`role`
/// fields both the `--json` envelope and the human-readable confirmation
/// use. Built once by [`build_login_result`] so a test can assert on
/// `name`/`role` by calling it directly, rather than by capturing stdout
/// or driving a process exit.
struct LoginResult {
    base_url: String,
    name: Option<String>,
    role: Option<String>,
}

/// Resolve the identity behind a completed login and build the result that
/// gets printed. `bearer` is the credential the login flow that just ran
/// (OAuth or invite — both call sites in `run_login_async` route through
/// this one function) obtained directly; it is never re-resolved through
/// `ctx`/`credentials.json`, which could hold an entirely different
/// credential (e.g. a `LOCALDB_API_KEY` left over from another session)
/// and would then report the wrong identity regardless of who just logged
/// in.
async fn build_login_result(_ctx: &CliContext, base_url: &str, bearer: &str) -> LoginResult {
    let identity = resolve_identity_best_effort(base_url, bearer).await;
    LoginResult {
        base_url: base_url.to_string(),
        name: identity.as_ref().map(|(name, _)| name.clone()),
        role: identity.as_ref().map(|(_, role)| role.clone()),
    }
}

/// Look up the identity behind `bearer`, warning on stderr and returning
/// `None` instead of propagating an error — see [`build_login_result`]
/// for why a failure here must not be fatal.
async fn resolve_identity_best_effort(base_url: &str, bearer: &str) -> Option<(String, String)> {
    match fetch_identity(base_url, bearer).await {
        Ok(identity) => Some(identity),
        Err(e) => {
            eprintln!("warning: login succeeded but could not resolve the logged-in identity: {e}");
            None
        }
    }
}

/// Print/emit a completed login's result. With no resolved identity (the
/// lookup failed), `--json` carries explicit `null`s and human output
/// falls back to a plain confirmation rather than naming a user or role it
/// couldn't confirm.
fn print_login_result(ctx: &CliContext, result: &LoginResult) {
    if ctx.json {
        print_json(&json!({
            "status": "ok",
            "base_url": result.base_url,
            "name": result.name,
            "role": result.role,
        }));
    } else {
        match (&result.name, &result.role) {
            (Some(name), Some(role)) => {
                println!("Logged in to {} as '{name}' ({role}).", result.base_url)
            }
            _ => println!("Logged in to {}.", result.base_url),
        }
    }
}

/// `GET /v1/auth/me` with the given bearer, returning `(name, role)`.
async fn fetch_identity(base_url: &str, bearer: &str) -> Result<(String, String), Error> {
    let client = build_http_client(std::time::Duration::from_secs(10))?;
    let resp = client
        .get(format!("{base_url}/v1/auth/me"))
        .bearer_auth(bearer)
        .send()
        .await
        .map_err(|_| Error::DaemonUnreachable)?;
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        return Err(crate::daemon_client::daemon_response_error(status, &body));
    }
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::Internal {
            message: "auth/me response is missing name".to_string(),
            correlation_id: "login_identity_response".to_string(),
        })?
        .to_string();
    let role = body
        .get("role")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::Internal {
            message: "auth/me response is missing role".to_string(),
            correlation_id: "login_identity_response".to_string(),
        })?
        .to_string();
    Ok((name, role))
}

/// Resolve `credentials.json`'s path for `ctx` and check that the file, if
/// present, is readable and parses: a missing file is fine (the first write
/// creates it), but an unreadable or malformed one fails here, before
/// either login flow (browser or `--invite`) starts. Both flows have an
/// irreversible side effect ahead of their final write — the browser flow
/// consumes a single-use authorization code (and, for the first admin, a
/// one-time bootstrap setup code), the invite flow consumes an invite's
/// one-time use — so finding out the file is malformed only at that final
/// write burns a credential that can never be un-consumed. Nothing here
/// checks that the file or its directory is writable, so the final write
/// can still fail. The returned error never quotes the file's contents (see
/// `credentials::describe_parse_error`).
fn credentials_file_ready(ctx: &CliContext) -> Result<std::path::PathBuf, Error> {
    let config_file = resolved_config_file(ctx).ok_or_else(|| Error::InvalidConfig {
        message: "cannot resolve the config file path to write credentials.json".to_string(),
    })?;
    let credentials_file = crate::credentials::credentials_path(&config_file);
    crate::credentials::ensure_loadable_for_write(&credentials_file).map_err(|e| {
        Error::InvalidConfig {
            message: format!("{e}; fix or remove the file before logging in"),
        }
    })?;
    Ok(credentials_file)
}

/// The requested user name for an invite redemption: `--name` if given,
/// else the OS login name (`$USER`/`%USERNAME%`) as a friendly default so
/// the common case doesn't require typing a name twice (once to log into
/// the OS, once to join localdb). Empty/missing either way is a usage
/// error (exit 2) — there is no further fallback that wouldn't be
/// surprising.
fn resolve_requested_name(name: Option<&str>) -> Result<String, Error> {
    if let Some(n) = name {
        let trimmed = n.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    if let Some(n) = std::env::var("USER")
        .ok()
        .or_else(|| std::env::var("USERNAME").ok())
        .filter(|s| !s.trim().is_empty())
    {
        return Ok(n.trim().to_string());
    }
    Err(Error::InvalidRequest {
        message: "no name given and none could be inferred from the environment; pass --name"
            .to_string(),
    })
}

/// `localdb login --invite <token>` redeems the invite directly
/// against `POST /v1/invites/redeem` — no browser round trip needed. This
/// is the *primary* closed-mode path (the consent page's invite branch,
/// `server::auth::oauth::handle_invite_authorize`, exists too, but only for
/// the browser flow; it can't drive a poll loop the way this can). `open`
/// mode: one request, done. `closed` mode: polls
/// `POST /v1/invites/requests/{id}/poll` every `poll_interval` until an
/// admin decides. `poll_interval` is injected (production: 1s) so tests can
/// drive the loop with a much shorter interval instead of a multi-second
/// sleep. Returns the requested name together with the minted API key, so
/// the caller can use that exact credential for an immediate follow-up
/// request instead of re-resolving a bearer from `ctx`.
async fn perform_invite_login(
    ctx: &CliContext,
    base_url: &str,
    invite_token: &str,
    name: Option<&str>,
    poll_interval: std::time::Duration,
) -> Result<(String, String), Error> {
    let requested_name = resolve_requested_name(name)?;
    credentials_file_ready(ctx)?;

    let client = build_http_client(std::time::Duration::from_secs(30))?;

    let resp = client
        .post(format!("{base_url}/v1/invites/redeem"))
        .json(&json!({ "token": invite_token, "requested_name": requested_name }))
        .send()
        .await
        .map_err(|_| Error::DaemonUnreachable)?;

    let status = resp.status();
    let body: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);

    if status == reqwest::StatusCode::CREATED {
        // Open mode: the credential is ready immediately.
        let api_key = body
            .get("api_key")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::Internal {
                message: "redeem response is missing api_key".to_string(),
                correlation_id: "login_invite_open_response".to_string(),
            })?
            .to_string();
        persist_api_key(ctx, base_url, &api_key).await?;
        return Ok((requested_name, api_key));
    }

    if status == reqwest::StatusCode::ACCEPTED {
        let request_id = body
            .get("request_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::Internal {
                message: "redeem response is missing request_id".to_string(),
                correlation_id: "login_invite_closed_response".to_string(),
            })?
            .to_string();
        let request_secret = body
            .get("request_secret")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::Internal {
                message: "redeem response is missing request_secret".to_string(),
                correlation_id: "login_invite_closed_response".to_string(),
            })?
            .to_string();

        if !ctx.json {
            println!(
                "Waiting for admin approval (request id: {request_id})... \
                 ask an admin to run `localdb invite approve {request_id}`."
            );
        }

        let api_key = poll_until_decided(
            &client,
            base_url,
            &request_id,
            &request_secret,
            poll_interval,
        )
        .await?;
        persist_api_key(ctx, base_url, &api_key).await?;
        return Ok((requested_name, api_key));
    }

    Err(crate::daemon_client::daemon_response_error(status, &body))
}

/// Poll `POST /v1/invites/requests/{id}/poll` every `poll_interval` until
/// the request is decided. Returns the credential on approval; `denied` is
/// a terminal `Unauthorized` with a clear message, per specs/05-surfaces.md
/// §2. The secret is sent in the JSON body, never the URL — see
/// `server::handlers::invites::poll_request`'s doc comment for why.
async fn poll_until_decided(
    client: &reqwest::Client,
    base_url: &str,
    request_id: &str,
    request_secret: &str,
    poll_interval: std::time::Duration,
) -> Result<String, Error> {
    let encoded_id = encode_path_segment(request_id);
    loop {
        let resp = client
            .post(format!("{base_url}/v1/invites/requests/{encoded_id}/poll"))
            .json(&json!({ "secret": request_secret }))
            .send()
            .await
            .map_err(|_| Error::DaemonUnreachable)?;
        let status = resp.status();
        let body: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
        if !status.is_success() {
            return Err(crate::daemon_client::daemon_response_error(status, &body));
        }
        match body.get("state").and_then(|v| v.as_str()) {
            Some("approved") => {
                return body
                    .get("api_key")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .ok_or_else(|| Error::Internal {
                        message: "poll response is missing api_key on approval".to_string(),
                        correlation_id: "login_invite_poll_response".to_string(),
                    });
            }
            Some("denied") => {
                return Err(Error::Unauthorized {
                    message: "the access request was denied by an admin".to_string(),
                });
            }
            Some("collected") => {
                // Should not normally happen (this loop is the one and only
                // collector), but fail closed rather than loop forever.
                return Err(Error::Internal {
                    message: "the request's credential was already collected".to_string(),
                    correlation_id: "login_invite_poll_already_collected".to_string(),
                });
            }
            Some("pending") => tokio::time::sleep(poll_interval).await,
            _ => {
                return Err(Error::Internal {
                    message: "invalid approval response".into(),
                    correlation_id: "login_invite_poll_response".into(),
                })
            }
        }
    }
}

/// Persist a redeemed invite's API key into `credentials.json` under the
/// legacy `secret` shape (D1: API keys have no default expiry, unlike the
/// OAuth access/refresh pair `perform_login` writes).
async fn persist_api_key(ctx: &CliContext, base_url: &str, api_key: &str) -> Result<(), Error> {
    let config_file = resolved_config_file(ctx).ok_or_else(|| Error::InvalidConfig {
        message: "cannot resolve the config file path to write credentials.json".to_string(),
    })?;
    let credentials_file = crate::credentials::credentials_path(&config_file);
    let entry = CredentialEntry {
        secret: Some(api_key.to_string()),
        access_token: None,
        refresh_token: None,
        access_expires_at: None,
    };
    write_credential(&credentials_file, base_url, entry)
        .await
        .map_err(|e| Error::Internal {
            message: format!("failed to write credentials.json: {e}"),
            correlation_id: "login_invite_persist_write".to_string(),
        })
}

async fn write_credential(
    path: &std::path::Path,
    base_url: &str,
    entry: CredentialEntry,
) -> std::io::Result<()> {
    crate::credentials::CredentialLock::acquire(path)
        .await?
        .write(base_url, entry)
}

/// `localdb logout [--url <base>]`
pub fn run_logout(ctx: &CliContext, url: Option<&str>) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_logout_async(ctx, url));
}

pub(crate) async fn run_logout_async(ctx: &CliContext, url: Option<&str>) {
    let base_url = resolve_login_base_url(ctx, url).await;
    let Some(config_file) = resolved_config_file(ctx) else {
        exit_err(
            &Error::InvalidConfig {
                message: "cannot resolve the config file path to locate credentials.json"
                    .to_string(),
            },
            ctx.json,
        );
    };
    let credentials_file = crate::credentials::credentials_path(&config_file);

    let removed = match revoke_and_remove(&credentials_file, &base_url).await {
        Ok(removed) => removed,
        Err(error) => exit_err(&error, ctx.json),
    };
    if ctx.json {
        print_json(&json!({ "status": "ok", "base_url": base_url, "removed": removed }));
    } else if removed {
        println!("Logged out of {base_url}.");
    } else {
        println!("No cached credentials found for {base_url}.");
    }
}

async fn revoke_and_remove(path: &std::path::Path, base_url: &str) -> Result<bool, Error> {
    let storage_error = |e: std::io::Error| Error::Internal {
        message: format!("credential cache: {e}"),
        correlation_id: "logout_cache".into(),
    };
    let lock = crate::credentials::CredentialLock::acquire(path)
        .await
        .map_err(storage_error)?;
    if let Some(entry) = lock.lookup(base_url) {
        let client = build_http_client(std::time::Duration::from_secs(10))?;
        for secret in [entry.access_token, entry.refresh_token, entry.secret]
            .into_iter()
            .flatten()
        {
            let response = client
                .post(format!("{base_url}/revoke"))
                .form(&[("token", secret)])
                .send()
                .await
                .map_err(|_| Error::DaemonUnreachable)?;
            if !response.status().is_success() {
                return Err(Error::Internal {
                    message: "logout could not revoke credentials; cache retained, retry logout"
                        .into(),
                    correlation_id: "logout_revoke".into(),
                });
            }
        }
    }
    lock.remove(base_url).map_err(storage_error)
}

/// Resolve the daemon base URL to log in/out against: `--url` wins; else
/// probe for a running daemon (login/logout only make sense against a
/// daemon — there is no auth to log into without one, specs/05-surfaces.md
/// §2).
async fn resolve_login_base_url(ctx: &CliContext, url: Option<&str>) -> String {
    if let Some(u) = url {
        return u.trim_end_matches('/').to_string();
    }
    let options = LoadOptions {
        config_path: ctx.config.clone(),
        ..Default::default()
    };
    let config_loader = match load_config(&options, ctx.config_env.as_deref()) {
        Ok(c) => c,
        Err(e) => exit_err(&e, ctx.json),
    };
    match probe_daemon(&config_loader.paths.data_dir, ctx.daemon_url.as_deref()) {
        DaemonState::Running { base_url } => base_url,
        DaemonState::NotRunning => exit_err(&Error::DaemonUnreachable, ctx.json),
    }
}

#[cfg(test)]
mod tests;
