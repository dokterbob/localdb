//! `localdb login` / `logout` (specs/05-surfaces.md §2, §3.1).
//!
//! `login` drives the first-party OAuth2 authorization-code + PKCE flow
//! (`flow`) against a running daemon's `/authorize` + `/token` routes and
//! caches the resulting access/refresh token pair in `credentials.json`
//! (`crate::credentials::write_entry`). `logout` revokes the cached tokens
//! (`/revoke`, waiting out the daemon's rate limiter within a deadline) and
//! clears the cached entry only once every one is revoked.
//!
//! No domain logic lives here (specs/01-architecture.md §1) — this module
//! is thin HTTP-client orchestration: PKCE/state generation is
//! `core::auth::generate_pkce_pair`, validating a pasted or received
//! authorization response is `core::auth::parse_pasted_authorization`, the
//! auth-code state machine and redirect-uri policy are `server`/`core::auth`;
//! this just drives the HTTP round trips a browser would.

use localdb_core::{
    auth::escape_control_chars,
    config::loader::{load_config, LoadOptions},
    Error,
};
use serde_json::json;

use crate::{
    credentials::CredentialEntry,
    daemon_client::{
        build_http_client, encode_path_segment, probe_daemon, resolved_config_file,
        response_was_throttled, retry_after_duration, CliContext, DaemonState,
    },
    normalize::{exit_err, print_json},
};

mod callback;
mod flow;

use flow::perform_login;

const CLIENT_ID: &str = localdb_core::auth::LOCALDB_CLI_CLIENT_ID;

/// `localdb login [--url <base>] [--no-browser] [--invite <token>|-]
/// [--name <name>]`
///
/// `--invite` takes an entirely different, browser-free path
/// (`perform_invite_login`) — see its doc comment for why direct redemption
/// is primary over forwarding to the `/authorize?invite=` consent page.
/// `--invite -` reads the token from stdin ([`INVITE_FROM_STDIN`]).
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
    // The invitee's name is checked first, before the credentials file, a
    // daemon or the token: a name the daemon would refuse is a usage error
    // that leaves the invite unspent and is reported as such. The OS login
    // name is consulted only when an invite needs a name and `--name` was
    // omitted (clap refuses `--name` without `--invite`), so a plain login
    // never depends on `$USER`.
    let requested_name = match invite.map(|_| resolve_requested_name(name)).transpose() {
        Ok(requested_name) => requested_name,
        Err(e) => exit_err(&e, ctx.json),
    };

    // Run the credentials-file preflight (the file, if present, is readable
    // and parses) before resolving the base URL:
    // `resolve_login_base_url` can itself fail (`Error::DaemonUnreachable`
    // when no `--url` was given and no daemon is reachable) or have a side
    // effect (cleaning up stale discovery files), and a malformed
    // `credentials.json` must win over either of those rather than being
    // masked by them. `perform_login`/`perform_invite_login` keep their own
    // preflight call too, since each is also reachable (and tested)
    // independently of this entry point.
    if let Err(e) = credentials_file_ready(ctx, "logging in") {
        exit_err(&e, ctx.json);
    }

    let base_url = resolve_login_base_url(ctx, url).await;

    if let Some(token) = invite {
        let token = if token == INVITE_FROM_STDIN {
            match read_invite_token_from_stdin() {
                Ok(token) => token,
                Err(e) => exit_err(&e, ctx.json),
            }
        } else {
            token.to_string()
        };
        match perform_invite_login(
            ctx,
            &base_url,
            &token,
            requested_name.as_deref(),
            std::time::Duration::from_secs(1),
        )
        .await
        {
            Ok((_joined_name, bearer)) => report_login_success(ctx, &base_url, &bearer).await,
            Err(e) => exit_err(&e, ctx.json),
        }
        return;
    }

    match perform_login(
        ctx,
        &base_url,
        no_browser || !flow::browser_auto_open_allowed(),
        flow::open_system_browser,
        flow::terminal_paste_lines(),
        std::time::Duration::from_secs(300),
    )
    .await
    {
        Ok(bearer) => report_login_success(ctx, &base_url, &bearer).await,
        Err(e) => exit_err(&e, ctx.json),
    }
}

/// The `--invite` value that reads the token from stdin instead, so it never
/// appears in argv, where other local users can see it (`ps`,
/// `/proc/<pid>/cmdline`).
const INVITE_FROM_STDIN: &str = "-";

/// Read the `--invite -` token. Whether to prompt is decided by stdin alone:
/// when stdin is a terminal, the token is typed or pasted at a hidden prompt
/// on the process's controlling terminal (which need not be the one stdin is
/// attached to), so it never lands on screen or in the scrollback, wherever
/// stderr goes; with no controlling terminal that is a usage error naming the
/// pipe form. From a pipe it is the first line, with no prompt.
fn read_invite_token_from_stdin() -> Result<String, Error> {
    use std::io::IsTerminal as _;
    if std::io::stdin().is_terminal() {
        return read_invite_token_from_terminal(rpassword::ConfigBuilder::new().build());
    }
    read_invite_token(std::io::stdin().lock())
}

/// Prompt for the invite token and read it with echo off. `config` names
/// the terminal; the default is the process's controlling terminal
/// (`/dev/tty`, or the console's `CONIN$`/`CONOUT$` on Windows). Ending the
/// input with no token (Enter or end-of-file) is a usage error, as from a
/// pipe. No controlling terminal, or one that cannot be put into no-echo
/// mode — a pseudo-terminal that is not a real console, such as mintty's —
/// is a usage error naming the pipe form, never a fallback to a read that
/// would show the token.
fn read_invite_token_from_terminal(config: rpassword::Config) -> Result<String, Error> {
    match rpassword::prompt_password_with_config("Invite token: ", config) {
        Ok(line) => invite_token_from_line(&line),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => invite_token_from_line(""),
        Err(e) => Err(Error::InvalidRequest {
            message: format!(
                "cannot read the invite token from the terminal without echoing it ({e}); \
                 pipe it in instead: `... | localdb login --invite -`"
            ),
        }),
    }
}

fn read_error(e: std::io::Error) -> Error {
    Error::InvalidRequest {
        message: format!("cannot read the invite token from stdin: {e}"),
    }
}

/// Read the invite token from the first line of `reader`, trimmed. An empty
/// line or no input at all is a usage error (exit 2).
fn read_invite_token(mut reader: impl std::io::BufRead) -> Result<String, Error> {
    let mut line = String::new();
    reader.read_line(&mut line).map_err(read_error)?;
    invite_token_from_line(&line)
}

/// The trimmed token on `line`; an empty one is a usage error (exit 2).
fn invite_token_from_line(line: &str) -> Result<String, Error> {
    let token = line.trim();
    if token.is_empty() {
        return Err(Error::InvalidRequest {
            message: "--invite - expects the invite token on stdin, but none was given".to_string(),
        });
    }
    Ok(token.to_string())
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
            (Some(name), Some(role)) => println!(
                "Logged in to {} as '{}' ({}).",
                result.base_url,
                escape_control_chars(name),
                escape_control_chars(role)
            ),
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
/// `credentials::describe_parse_error`). `action` completes the error's
/// "fix or remove the file before …" hint.
fn credentials_file_ready(ctx: &CliContext, action: &str) -> Result<std::path::PathBuf, Error> {
    let config_file = resolved_config_file(ctx).ok_or_else(|| Error::InvalidConfig {
        message: "cannot resolve the config file path to write credentials.json".to_string(),
    })?;
    let credentials_file = crate::credentials::credentials_path(&config_file);
    crate::credentials::ensure_loadable_for_write(&credentials_file).map_err(|e| {
        Error::InvalidConfig {
            message: format!("{e}; fix or remove the file before {action}"),
        }
    })?;
    Ok(credentials_file)
}

/// The requested user name for an invite redemption: `--name` if given,
/// else the OS login name (`$USER`/`%USERNAME%`) as a friendly default so
/// the common case doesn't require typing a name twice (once to log into
/// the OS, once to join localdb). The OS name stands in only for an omitted
/// `--name`: an explicit one is the caller's choice, so one that is blank
/// (or otherwise fails `validate_user_name`) is a usage error (exit 2)
/// rather than a reason to join under some other name. Either way the name
/// is validated here, before the daemon is contacted, so a rejected name
/// never spends the invite.
fn resolve_requested_name(name: Option<&str>) -> Result<String, Error> {
    resolve_requested_name_with(name, || {
        std::env::var("USER")
            .ok()
            .or_else(|| std::env::var("USERNAME").ok())
    })
}

/// [`resolve_requested_name`] with the OS login-name lookup injected, so a
/// test can pin what the environment would supply without mutating the
/// process environment.
fn resolve_requested_name_with(
    name: Option<&str>,
    os_login_name: impl FnOnce() -> Option<String>,
) -> Result<String, Error> {
    let name = match name {
        Some(n) => n.to_string(),
        None => os_login_name()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| Error::InvalidRequest {
                message: "no name given and none could be inferred from the environment; \
                          pass --name"
                    .to_string(),
            })?,
    };
    localdb_core::auth::validate_user_name(&name).map(str::to_string)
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
    credentials_file_ready(ctx, "logging in")?;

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
                "Waiting for admin approval (request id: {id})... \
                 ask an admin to run `localdb invite approve {id}`.",
                id = escape_control_chars(&request_id)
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

/// Upper bound on how long a single `Retry-After`-driven wait may stretch
/// a login or logout (the invite poll loop, a rate-limited `/token`
/// exchange, or a rate-limited `/revoke`),
/// regardless of what value the header carries — a hostile or merely broken
/// daemon must not be able to stall `login` indefinitely with one absurd
/// value (e.g. `Retry-After: 315360000`).
const MAX_RATE_LIMIT_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// How long to wait before resending a request the daemon's per-address
/// rate limiter answered with `429`: its `Retry-After` (`retry_after`),
/// never less than `floor` — so a `Retry-After: 0` or a missing header
/// cannot turn the retry into a hot loop — and never more than
/// [`MAX_RATE_LIMIT_WAIT`]. `floor` must not exceed `MAX_RATE_LIMIT_WAIT`.
fn rate_limit_wait(
    retry_after: Option<std::time::Duration>,
    floor: std::time::Duration,
) -> std::time::Duration {
    retry_after
        .unwrap_or(floor)
        .clamp(floor, MAX_RATE_LIMIT_WAIT)
}

/// The shortest wait before resending a request the daemon's rate limiter
/// refused, whatever its `Retry-After` says.
const RATE_LIMIT_RETRY_FLOOR: std::time::Duration = std::time::Duration::from_secs(1);

#[cfg(test)]
tokio::task_local! {
    /// Test-only signal, notified once a rate-limited request has passed
    /// [`send_until_not_rate_limited`]'s pre-sleep deadline check and
    /// created its backoff sleep, so a test can pause and jump the clock
    /// while that sleep is pending.
    static RATE_LIMIT_RETRY_SLEEPING: std::sync::Arc<tokio::sync::Notify>;
}

/// Send the request `send` builds until the daemon answers with anything
/// but `429`, and return that response. The daemon's per-address rate
/// limiter answers before any handler runs, so a `429`'d request had no
/// effect and the identical request is sent again after [`rate_limit_wait`]
/// (its `Retry-After`, at least [`RATE_LIMIT_RETRY_FLOOR`]). A `429`'s body
/// is never read: a proxy that stalls it must not hold up the retry.
///
/// `Ok(None)` means the daemon is still rate-limiting and `deadline_at`
/// leaves no room for another attempt: either the next wait would end past
/// it (nothing is slept), or the sleep woke at or past it (a suspended
/// machine, a stalled runtime) — nothing is resent either way. `Err` is a
/// transport failure from `send`, returned as-is.
async fn send_until_not_rate_limited<F, Fut>(
    mut send: F,
    deadline_at: tokio::time::Instant,
) -> Result<Option<reqwest::Response>, reqwest::Error>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Response, reqwest::Error>>,
{
    loop {
        let resp = send().await?;
        if resp.status() != reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Ok(Some(resp));
        }
        let wait = rate_limit_wait(retry_after_duration(resp.headers()), RATE_LIMIT_RETRY_FLOOR);
        if tokio::time::Instant::now() + wait > deadline_at {
            return Ok(None);
        }
        let sleep = tokio::time::sleep(wait);
        #[cfg(test)]
        let _ = RATE_LIMIT_RETRY_SLEEPING.try_with(|sleeping| sleeping.notify_one());
        sleep.await;
        if tokio::time::Instant::now() >= deadline_at {
            return Ok(None);
        }
    }
}

/// How many consecutive `429`s this loop tolerates before giving up.
/// Waiting for a human's approval is legitimately open-ended, so this loop
/// has no overall deadline on `pending` — but a `429` means this loop
/// itself is being throttled, not that the request is still undecided, and
/// repeated `429`s must not be able to extend the wait without bound
/// either (a `Retry-After: 0`, honored literally, would otherwise hot-loop
/// forever just as easily as a huge one stalls forever). After this many
/// in a row — each one waited out in full — the loop gives up with a
/// clear, retryable error instead of continuing forever.
const MAX_CONSECUTIVE_RATE_LIMITS: u32 = 20;

/// Poll `POST /v1/invites/requests/{id}/poll` every `poll_interval` until
/// the request is decided. Returns the credential on approval; `denied` is
/// a terminal `Unauthorized` with a clear message, per specs/05-surfaces.md
/// §2. The secret is sent in the JSON body, never the URL — see
/// `server::handlers::invites::poll_request`'s doc comment for why.
///
/// Delegates the actual loop to [`poll_loop`], supplying the real HTTP
/// request and `tokio::time::sleep` as its two effects — see that
/// function's doc comment for why the loop itself lives there.
async fn poll_until_decided(
    client: &reqwest::Client,
    base_url: &str,
    request_id: &str,
    request_secret: &str,
    poll_interval: std::time::Duration,
) -> Result<String, Error> {
    let encoded_id = encode_path_segment(request_id);
    poll_loop(
        poll_interval,
        || async {
            let resp = client
                .post(format!("{base_url}/v1/invites/requests/{encoded_id}/poll"))
                .json(&json!({ "secret": request_secret }))
                .send()
                .await
                .map_err(|_| Error::DaemonUnreachable)?;
            let status = resp.status();
            let retry_after = retry_after_duration(resp.headers());
            let body = if poll_response_needs_body(status, retry_after) {
                resp.json().await.unwrap_or(serde_json::Value::Null)
            } else {
                serde_json::Value::Null
            };
            Ok(PollResponse {
                status,
                retry_after,
                body,
            })
        },
        |wait| tokio::time::sleep(wait),
    )
    .await
}

/// One real poll request's full outcome: status, the parsed `Retry-After`
/// header, and the response body (parsed as JSON; `Value::Null` if parsing
/// fails). Bundling the whole response as a single value — rather than
/// fetching the body only once the status has been examined — is what lets
/// a test script a sequence of these directly, with no socket.
struct PollResponse {
    status: reqwest::StatusCode,
    retry_after: Option<std::time::Duration>,
    body: serde_json::Value,
}

/// `poll_until_decided`'s state machine, taking the two effects it needs —
/// "perform one poll request" (`poll_one`) and "sleep for a duration"
/// (`sleep`) — as parameters instead of calling a real socket and
/// `tokio::time::sleep` directly. This is what makes the loop's own
/// behavior unit-testable with no socket and no real time: that the
/// consecutive-429 counter carries across iterations, resets on a non-429
/// response, and the exact number of requests and sleeps before giving up
/// (`cli::cmds::login::rate_limit_tests`). The production caller
/// (`poll_until_decided`) passes the real HTTP call and
/// `tokio::time::sleep`; this function has no knowledge of either.
async fn poll_loop<PollFut, SleepFut>(
    poll_interval: std::time::Duration,
    mut poll_one: impl FnMut() -> PollFut,
    mut sleep: impl FnMut(std::time::Duration) -> SleepFut,
) -> Result<String, Error>
where
    PollFut: std::future::Future<Output = Result<PollResponse, Error>>,
    SleepFut: std::future::Future<Output = ()>,
{
    let mut consecutive_rate_limits = 0u32;
    loop {
        let resp = poll_one().await?;
        // A throttled poll (`response_was_throttled`: a 429 from the daemon's
        // per-IP rate limiter, or a 503 with `Retry-After` from its
        // in-flight cap — specs/05-surfaces.md §3.1) is not a decision
        // failure: it never reached the handler, so the request is still
        // undecided and the same poll can be sent again. Wait the suggested
        // delay, clamped to a sane range, and keep polling rather than
        // surfacing an error — giving up would lose the poll secret of a
        // single-use invite — unless it keeps happening (see
        // `MAX_CONSECUTIVE_RATE_LIMITS`).
        match next_poll_step(
            resp.status,
            resp.retry_after,
            poll_interval,
            consecutive_rate_limits,
        ) {
            PollStep::GiveUp => {
                return Err(Error::RateLimited {
                    message: format!(
                        "the daemon rate-limited this poll {MAX_CONSECUTIVE_RATE_LIMITS} times \
                         in a row; retry login later"
                    ),
                });
            }
            PollStep::WaitAndRetry { wait, new_count } => {
                consecutive_rate_limits = new_count;
                sleep(wait).await;
                continue;
            }
            PollStep::Proceed => {
                consecutive_rate_limits = 0;
            }
        }
        if !resp.status.is_success() {
            return Err(crate::daemon_client::daemon_response_error(
                resp.status,
                &resp.body,
            ));
        }
        match resp.body.get("state").and_then(|v| v.as_str()) {
            Some("approved") => {
                return resp
                    .body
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
            Some("pending") => sleep(poll_interval).await,
            _ => {
                return Err(Error::Internal {
                    message: "invalid approval response".into(),
                    correlation_id: "login_invite_poll_response".into(),
                })
            }
        }
    }
}

/// Whether a poll response's body is worth reading at all. A throttled
/// poll's body is never inspected — `next_poll_step` decides purely from
/// `status` and `Retry-After` — so the caller skips reading it: a proxy
/// that returns the status and headers promptly but stalls the body can
/// otherwise hold up a retry for as long as the request timeout, every time
/// it happens.
fn poll_response_needs_body(
    status: reqwest::StatusCode,
    retry_after: Option<std::time::Duration>,
) -> bool {
    !response_was_throttled(status, retry_after)
}

/// What `poll_until_decided`'s loop does next for one poll response. Pure
/// (no I/O, no clock), so the decision — clamping, the give-up threshold,
/// the counter reset on a non-429 — is unit-testable without a socket or
/// paused time.
#[cfg_attr(test, derive(Debug, PartialEq))]
enum PollStep {
    /// Sleep `wait`, then poll again; the loop's consecutive-429 counter
    /// becomes `new_count`.
    WaitAndRetry {
        wait: std::time::Duration,
        new_count: u32,
    },
    /// Too many consecutive throttled polls — give up.
    GiveUp,
    /// Not rate-limited: interpret the response body; the counter resets.
    Proceed,
}

/// Decide the next `PollStep` for a poll response with the given `status`
/// and parsed `Retry-After` (`retry_after`), given the poll loop's
/// `poll_interval` and how many `429`s it has already seen in a row
/// (`consecutive_rate_limits`, before this response).
fn next_poll_step(
    status: reqwest::StatusCode,
    retry_after: Option<std::time::Duration>,
    poll_interval: std::time::Duration,
    consecutive_rate_limits: u32,
) -> PollStep {
    if !response_was_throttled(status, retry_after) {
        return PollStep::Proceed;
    }
    let new_count = consecutive_rate_limits + 1;
    if new_count >= MAX_CONSECUTIVE_RATE_LIMITS {
        return PollStep::GiveUp;
    }
    // The floor is `poll_interval` itself: never poll faster than this
    // login would poll anyway.
    let wait = rate_limit_wait(retry_after, poll_interval);
    PollStep::WaitAndRetry { wait, new_count }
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
    // The same preflight as login, before resolving the base URL: discovery
    // can exit 5 or delete stale discovery files, and an unusable
    // credentials cache must fail with exit 2 before either. The check
    // repeats under the lock in `revoke_and_remove_within`, for a file
    // changed in between.
    let credentials_file = match credentials_file_ready(ctx, "logging out") {
        Ok(path) => path,
        Err(e) => exit_err(&e, ctx.json),
    };
    let base_url = resolve_login_base_url(ctx, url).await;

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

/// The most time logout spends on its `/revoke` requests, rate-limit
/// backoff included, before giving up with the cache retained. Long enough
/// to wait out a `Retry-After` for each cached secret under the daemon's
/// default limits, short enough that a daemon refusing every request still
/// lets `logout` fail promptly with a retryable error.
const LOGOUT_REVOKE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

/// Revoke every cached secret for `base_url` at `/revoke`, then remove the
/// cache entry. Any secret that cannot be revoked — a non-success status, a
/// daemon still rate-limiting at [`LOGOUT_REVOKE_DEADLINE`], or an
/// unreachable daemon — keeps the entry so a later logout can retry. Each
/// secret is dropped from the cached entry as soon as its revocation
/// succeeds, so a retained entry never holds a refresh token the daemon has
/// already revoked — a later command presenting it would only fail.
///
/// The refresh token goes first: revoking it revokes its whole rotation
/// family, the paired access token included, so the session ends with the
/// first revocation the daemon accepts, and a rate limit hit later in the
/// logout can only leave an already-dead token unconfirmed — never a live
/// refresh token. The access token is still sent afterwards, for a session
/// whose tokens do not share a family.
async fn revoke_and_remove(path: &std::path::Path, base_url: &str) -> Result<bool, Error> {
    revoke_and_remove_within(path, base_url, LOGOUT_REVOKE_DEADLINE).await
}

/// [`revoke_and_remove`] with the deadline as a parameter, so a test can
/// bound a stalled request without waiting the production deadline out.
/// `deadline` bounds every `/revoke` request in flight as well as the
/// rate-limit backoff between them: a request still unanswered when it
/// passes is abandoned with the cache retained. A daemon still
/// rate-limiting at the deadline is `Error::RateLimited` (exit 5); every
/// other failure to revoke is the "cache retained, retry logout" error.
async fn revoke_and_remove_within(
    path: &std::path::Path,
    base_url: &str,
    deadline: std::time::Duration,
) -> Result<bool, Error> {
    let storage_error = |e: std::io::Error| Error::Internal {
        message: format!("credential cache: {e}"),
        correlation_id: "logout_cache".into(),
    };
    let lock = crate::credentials::CredentialLock::acquire(path)
        .await
        .map_err(storage_error)?;
    // An unusable file (malformed, an unsupported version, or readable by
    // other users) is a usage error naming the fix, as it is for login —
    // not "nothing cached", which a plain lookup would report.
    crate::credentials::ensure_loadable_for_write(path).map_err(|e| Error::InvalidConfig {
        message: format!("{e}; fix or remove the file before logging out"),
    })?;
    if let Some(mut entry) = lock.lookup(base_url) {
        let client = build_http_client(std::time::Duration::from_secs(10))?;
        let deadline_at = tokio::time::Instant::now() + deadline;
        let not_revoked = || Error::Internal {
            message: "logout could not revoke credentials; cache retained, retry logout".into(),
            correlation_id: "logout_revoke".into(),
        };
        type Slot = fn(&mut CredentialEntry) -> &mut Option<String>;
        let slots: [Slot; 3] = [
            |e| &mut e.refresh_token,
            |e| &mut e.access_token,
            |e| &mut e.secret,
        ];
        for slot in slots {
            let Some(secret) = slot(&mut entry).clone() else {
                continue;
            };
            let sent = send_until_not_rate_limited(
                || {
                    client
                        .post(format!("{base_url}/revoke"))
                        .form(&[("token", secret.as_str())])
                        .send()
                },
                deadline_at,
            );
            let response = match tokio::time::timeout_at(deadline_at, sent).await {
                Err(_elapsed) => return Err(not_revoked()),
                Ok(Err(_)) => return Err(Error::DaemonUnreachable),
                Ok(Ok(None)) => {
                    return Err(Error::RateLimited {
                        message: "the daemon is still rate-limiting logout; cache retained, \
                                  retry logout later"
                            .into(),
                    })
                }
                Ok(Ok(Some(response))) => response,
            };
            if !response.status().is_success() {
                return Err(not_revoked());
            }
            *slot(&mut entry) = None;
            lock.write(base_url, entry.clone()).map_err(storage_error)?;
        }
    }
    lock.remove(base_url).map_err(storage_error)
}

/// Resolve the daemon base URL to log in/out against: `--url` wins, then
/// `LOCALDB_DAEMON_URL`; else probe for a running daemon (login/logout only
/// make sense against a daemon — there is no auth to log into without one,
/// specs/05-surfaces.md §2). Neither explicit URL needs a config file, so a
/// first login on a machine with no `config.yaml` yet works with either.
async fn resolve_login_base_url(ctx: &CliContext, url: Option<&str>) -> String {
    let explicit = url
        .map(|u| (u, "--url"))
        .or_else(|| ctx.daemon_url.as_deref().map(|u| (u, "LOCALDB_DAEMON_URL")));
    if let Some((u, source)) = explicit {
        return match checked_base_url(u, source) {
            Ok(base_url) => base_url,
            Err(e) => exit_err(&e, ctx.json),
        };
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

/// Check a daemon base URL given to `login`/`logout` (`source` names where
/// it came from, for the error), before it is printed,
/// requested or used as a credentials key, and return it without a trailing
/// `/`. It must be an absolute `http`/`https` URL with no user info, query
/// or fragment: user info would put a password on the terminal and in
/// `credentials.json`, and a query or fragment cannot be part of a base URL
/// the daemon's routes are appended to. The error does not repeat the URL,
/// which may hold a password.
fn checked_base_url(url: &str, source: &str) -> Result<String, Error> {
    let invalid = |problem: &str| Error::InvalidRequest {
        message: format!(
            "{source} {problem}; pass the daemon's base URL, e.g. http://127.0.0.1:7700"
        ),
    };
    let parsed = url::Url::parse(url).map_err(|_| invalid("is not an absolute URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(invalid("must use http or https"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(invalid("must not contain a user name or password"));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(invalid("must not contain a query (?) or fragment (#)"));
    }
    Ok(url.trim_end_matches('/').to_string())
}

#[cfg(test)]
mod logout_tests;
#[cfg(test)]
mod rate_limit_tests;
#[cfg(test)]
mod tests;
