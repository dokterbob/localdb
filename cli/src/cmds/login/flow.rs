//! The first-party login flow: OAuth2 authorization code + PKCE against the
//! built-in `localdb-cli` client (specs/05-surfaces.md §3.1, "First-party
//! login").
//!
//! One flow serves every first-party client. It binds a loopback listener,
//! prints the authorize URL, offers to open it in the system browser, and
//! then waits for whichever arrives first: the browser's redirect on the
//! listener, or the user pasting the redirect URL (or the bare code) back.
//! Both go through the same validation, `localdb_core::auth`'s
//! `parse_authorization_response`/`parse_pasted_authorization`. An invalid
//! paste is reported and the wait goes on; the first valid result wins and
//! the other source is dropped, so success never waits for a keystroke.
//!
//! The setup code is never part of this flow's input: it is typed only into
//! the browser consent page, so it never appears in argv or a URL.

use std::time::Duration;

use localdb_core::{
    auth::{parse_pasted_authorization, PastedAuth},
    Error,
};

use super::{callback, credentials_file_ready, write_credential, CLIENT_ID};
use crate::{credentials::CredentialEntry, daemon_client::build_http_client};

/// Lines a user pastes into the login prompt. `None` from `recv` means the
/// source is exhausted (EOF); the loopback listener keeps waiting.
pub(super) type PasteLines = tokio::sync::mpsc::UnboundedReceiver<String>;

/// Paste lines from the terminal, or `None` when stdin is not a terminal.
///
/// Piped or redirected stdin is never read: login then completes only
/// through the loopback listener. Lines are read on a detached OS thread
/// that is never joined — a blocking terminal read cannot be cancelled,
/// so once a result wins the thread is simply left behind and ends with
/// the process instead of holding it open.
pub(super) fn terminal_paste_lines() -> Option<PasteLines> {
    use std::io::{BufRead as _, IsTerminal as _};

    if !std::io::stdin().is_terminal() {
        return None;
    }
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let spawned = std::thread::Builder::new()
        .name("login-paste".to_string())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            loop {
                let mut line = String::new();
                match stdin.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    spawned.ok().map(|_| rx)
}

/// Drive the login flow end to end, returning the access token it just
/// obtained (and persisted) so the caller can use that exact bearer for an
/// immediate follow-up request, such as the identity lookup in
/// `report_login_success`, instead of re-resolving a bearer from
/// `ctx`/`credentials.json`, which could pick a different credential (e.g.
/// an `LOCALDB_API_KEY` left in the environment).
///
/// `open_browser` is injected so tests can substitute a fake "browser" (an
/// HTTP client that submits the consent form); production passes
/// `|u| webbrowser::open(u).is_ok()`. `no_browser` skips it; the URL is
/// printed either way. `paste` is the pasted-line source
/// ([`terminal_paste_lines`] in production, a channel in tests, `None` for
/// none). `deadline` bounds the whole wait (production: 5 minutes for a
/// human to click through).
pub(super) async fn perform_login(
    ctx: &crate::daemon_client::CliContext,
    base_url: &str,
    no_browser: bool,
    open_browser: impl Fn(&str) -> bool,
    paste: Option<PasteLines>,
    deadline: Duration,
) -> Result<String, Error> {
    // Before anything is spent: the flow consumes a single-use
    // authorization code (and, for the first admin, the setup code), so an
    // unwritable credentials file must fail first.
    let credentials_file = credentials_file_ready(ctx)?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| Error::Internal {
            message: format!("cannot bind a local callback listener: {e}"),
            correlation_id: "login_listener_bind".to_string(),
        })?;
    let port = listener
        .local_addr()
        .map_err(|e| Error::Internal {
            message: format!("cannot read the local callback listener's address: {e}"),
            correlation_id: "login_listener_addr".to_string(),
        })?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let (verifier, challenge) = localdb_core::auth::generate_pkce_pair();
    let (csrf_state, _) = localdb_core::auth::generate_pkce_pair();
    let authorize_url = build_authorize_url(base_url, &redirect_uri, &csrf_state, &challenge);

    // Everything but the final result goes to stderr: `--json` guarantees
    // stdout is pure JSON.
    eprintln!("Open this URL to sign in:\n\n  {authorize_url}\n");
    if !no_browser && !open_browser(&authorize_url) {
        eprintln!("Could not open a browser automatically; open the URL above yourself.");
    }

    let code = await_authorization(
        listener,
        &redirect_uri,
        &csrf_state,
        paste,
        deadline,
        |message| eprint!("{message}"),
    )
    .await?;

    let (access_token, refresh_token, expires_in) =
        exchange_code_for_tokens(base_url, &code, &redirect_uri, &verifier).await?;

    let entry = CredentialEntry {
        secret: None,
        access_token: Some(access_token.clone()),
        refresh_token,
        access_expires_at: Some(localdb_core::auth::rfc3339_from_now(expires_in)),
    };
    write_credential(&credentials_file, base_url, entry)
        .await
        .map_err(|e| Error::Internal {
            message: format!("failed to write credentials.json: {e}"),
            correlation_id: "login_persist_write".to_string(),
        })?;

    Ok(access_token)
}

const PASTE_PROMPT: &str = "If the browser ends on a page that cannot be reached, copy its \
                            address (or the code it shows) and paste it here: ";

/// Wait for the first valid authorization result from the loopback
/// `listener` or the `paste` source, within `deadline`. Returns the
/// authorization code; a valid OAuth error response (from either source)
/// ends the wait as `Unauthorized`.
///
/// An invalid paste is reported through `prompt` and the wait continues;
/// invalid listener connections are dropped silently by
/// [`callback::wait_for_callback`]. Paste EOF leaves the listener running.
/// Returning drops the listener and the paste receiver, so whichever source
/// lost stops immediately.
pub(super) async fn await_authorization(
    listener: tokio::net::TcpListener,
    redirect_uri: &str,
    expected_state: &str,
    mut paste: Option<PasteLines>,
    deadline: Duration,
    prompt: impl Fn(&str),
) -> Result<String, Error> {
    let callback = callback::wait_for_callback(listener, redirect_uri, expected_state, deadline);
    tokio::pin!(callback);

    if paste.is_some() {
        prompt(PASTE_PROMPT);
    } else {
        prompt("Waiting for the browser to finish signing in...\n");
    }

    loop {
        tokio::select! {
            result = &mut callback => return result,
            line = recv_paste(&mut paste) => {
                let Some(line) = line else {
                    // EOF: stop reading, keep listening.
                    paste = None;
                    continue;
                };
                match parse_pasted_authorization(&line, redirect_uri, expected_state) {
                    Ok(PastedAuth::Code(code)) => return Ok(code),
                    Ok(denied @ PastedAuth::Denied { .. }) => {
                        return Err(Error::Unauthorized { message: denied.to_string() });
                    }
                    Err(localdb_core::auth::PasteError::Empty) => prompt(PASTE_PROMPT),
                    Err(e) => prompt(&format!("{e}.\n{PASTE_PROMPT}")),
                }
            }
        }
    }
}

/// The next pasted line, or a future that never resolves when there is no
/// paste source — so the `select!` above simply keeps waiting on the
/// listener.
async fn recv_paste(paste: &mut Option<PasteLines>) -> Option<String> {
    match paste {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

pub(super) fn build_authorize_url(
    base_url: &str,
    redirect_uri: &str,
    state: &str,
    challenge: &str,
) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", redirect_uri),
            ("state", state),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
        ])
        .finish();
    format!("{base_url}/authorize?{query}")
}

async fn exchange_code_for_tokens(
    base_url: &str,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<(String, Option<String>, i64), Error> {
    let client = build_http_client(Duration::from_secs(30))?;
    let resp = client
        .post(format!("{base_url}/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", CLIENT_ID),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .map_err(|_| Error::DaemonUnreachable)?;

    let status = resp.status();
    let json: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        let msg = json
            .get("error_description")
            .and_then(|v| v.as_str())
            .or_else(|| json.get("error").and_then(|v| v.as_str()))
            .unwrap_or("token exchange failed")
            .to_string();
        return Err(classify_token_error(status, msg));
    }

    let access_token = json
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::Internal {
            message: "token response is missing access_token".to_string(),
            correlation_id: "login_token_response".to_string(),
        })?
        .to_string();
    let refresh_token = json
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let expires_in = json
        .get("expires_in")
        .and_then(|v| v.as_i64())
        .unwrap_or(3600);

    Ok((access_token, refresh_token, expires_in))
}

/// Classify an unsuccessful `/token` response by HTTP status, rather than
/// collapsing every failure into `Unauthorized`: a `5xx` means the daemon
/// itself broke while handling the exchange — the caller's credentials were
/// never actually judged — so it is reported as an internal failure, not a
/// rejected login. Every other status (RFC 6749's `/token` errors —
/// `invalid_grant`, `invalid_client`, etc. — are all `4xx`) is a genuine
/// authentication failure.
fn classify_token_error(status: reqwest::StatusCode, message: String) -> Error {
    if status.is_server_error() {
        Error::Internal {
            message: format!(
                "daemon's /token endpoint returned {}: {message}",
                status.as_u16()
            ),
            correlation_id: "login_token_server_error".to_string(),
        }
    } else {
        Error::Unauthorized { message }
    }
}

#[cfg(test)]
mod tests;
