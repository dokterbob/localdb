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
//! paste is reported and the wait goes on; so is a pasted code `/token`
//! rejects as `invalid_grant`. The first code that redeems wins and the
//! other source is dropped, so success never waits for a keystroke.
//!
//! The setup code is never part of this flow's input: it is typed only into
//! the browser consent page, so it never appears in argv or a URL.

use std::future::Future;
use std::time::Duration;

use localdb_core::{
    auth::{escape_control_chars, parse_pasted_authorization, PasteError, PastedAuth},
    Error,
};

use super::{callback, credentials_file_ready, write_credential, CLIENT_ID};
use crate::{credentials::CredentialEntry, daemon_client::build_http_client};

/// Lines a user pastes into the login prompt. `None` from `recv` means the
/// source is exhausted (EOF); the loopback listener keeps waiting.
pub(super) type PasteLines = tokio::sync::mpsc::UnboundedReceiver<String>;

/// Paste lines from the terminal, or `None` when pastes cannot be read
/// safely (see [`paste_reader_allowed`]).
///
/// Lines are read on a detached OS thread that is never joined — a
/// blocking terminal read cannot be cancelled, so once a result wins the
/// thread is simply left behind and ends with the process instead of
/// holding it open. The thread re-checks that the process is still in the
/// terminal's foreground before each read and stops reading once it is
/// not.
pub(super) fn terminal_paste_lines() -> Option<PasteLines> {
    use std::io::{BufRead as _, IsTerminal as _};

    if !paste_reader_allowed(std::io::stdin().is_terminal(), in_terminal_foreground()) {
        return None;
    }
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let spawned = std::thread::Builder::new()
        .name("login-paste".to_string())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            loop {
                if !in_terminal_foreground() {
                    break;
                }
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

/// Whether the login reads pastes from stdin: only when stdin is a terminal
/// and this process is in that terminal's foreground process group.
/// Piped or redirected stdin is never read, and neither is the terminal of
/// a background job (`localdb login &`), where the first read would stop
/// the whole process with `SIGTTIN`. Otherwise login completes through the
/// loopback listener alone.
pub(super) fn paste_reader_allowed(stdin_is_terminal: bool, in_foreground: bool) -> bool {
    stdin_is_terminal && in_foreground
}

/// Whether this process's group is the foreground process group of the
/// terminal on stdin. `false` when stdin has no controlling terminal.
#[cfg(unix)]
fn in_terminal_foreground() -> bool {
    // SAFETY: `tcgetpgrp` and `getpgrp` only read process and terminal
    // state; neither touches memory owned by this program, and
    // `tcgetpgrp` reports an fd without a terminal as -1.
    let (foreground, own) = unsafe { (libc::tcgetpgrp(libc::STDIN_FILENO), libc::getpgrp()) };
    foreground != -1 && foreground == own
}

/// Windows has no job-control signal for reading the console from the
/// background, so a console stdin is always safe to read.
#[cfg(not(unix))]
fn in_terminal_foreground() -> bool {
    true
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
/// `|u| webbrowser::open(u).is_ok()`. It runs on a detached thread and is
/// never awaited: an opener that blocks — a text-mode browser such as
/// `lynx` running in this very terminal — cannot hold up the listener, the
/// paste prompt or the deadline. `no_browser` skips it; the URL is printed
/// either way. `paste` is the pasted-line source ([`terminal_paste_lines`]
/// in production, a channel in tests, `None` for none). `deadline` bounds
/// the whole wait, counted from the start of the flow (production: 5
/// minutes for a human to click through).
pub(super) async fn perform_login(
    ctx: &crate::daemon_client::CliContext,
    base_url: &str,
    no_browser: bool,
    open_browser: impl FnOnce(&str) -> bool + Send + 'static,
    paste: Option<PasteLines>,
    deadline: Duration,
) -> Result<String, Error> {
    let deadline_at = tokio::time::Instant::now() + deadline;
    // Before anything is spent: check that credentials.json, if present,
    // is readable and parses. A malformed file then fails here, before the
    // flow consumes a single-use authorization code (and, for the first
    // admin, the setup code). This does not check that the final write
    // will succeed.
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
    let browser = (!no_browser).then(|| launch_browser(open_browser, authorize_url));

    let (access_token, refresh_token, expires_in) = await_authorization(
        Wait {
            listener,
            redirect_uri: &redirect_uri,
            expected_state: &csrf_state,
            deadline_at,
            paste,
            browser,
        },
        |message| eprint!("{message}"),
        |code| {
            let redirect_uri = redirect_uri.clone();
            let verifier = verifier.clone();
            async move { exchange_code_for_tokens(base_url, &code, &redirect_uri, &verifier).await }
        },
    )
    .await?;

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

/// Run `open_browser(url)` on a detached thread, never joined, and report
/// through the returned receiver whether it succeeded. The thread enters
/// the current tokio runtime, so an opener may spawn tasks on it.
fn launch_browser(
    open_browser: impl FnOnce(&str) -> bool + Send + 'static,
    url: String,
) -> tokio::sync::oneshot::Receiver<bool> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let runtime = tokio::runtime::Handle::current();
    // If the thread cannot be spawned, the closure — `tx` with it — is
    // dropped, and the receiver reports the opener as failed.
    let _ = std::thread::Builder::new()
        .name("login-browser".to_string())
        .spawn(move || {
            let _runtime = runtime.enter();
            let _ = tx.send(open_browser(&url));
        });
    rx
}

/// The first prompt shown when pastes are read.
const PASTE_PROMPT: &str = "If the browser ends on a page that cannot be reached, copy its \
                            address (or the code it shows) and paste it here: ";

/// The prompt shown again after a rejected paste.
const REPASTE_PROMPT: &str = "Paste the redirect URL or code: ";

const BROWSER_FAILED: &str = "Could not open a browser automatically; open the URL above yourself.";

/// Why redeeming an authorization code at `/token` failed.
#[derive(Debug)]
pub(super) enum ExchangeError {
    /// `/token` answered `400 invalid_grant`: it did not accept the code
    /// (unknown, expired, already used, or issued to another attempt). A
    /// pasted code that fails this way leaves the login waiting.
    InvalidGrant(String),
    /// Anything else, including a network failure or an ambiguous answer:
    /// the daemon may have consumed the code, so the login ends.
    Failed(Error),
}

impl From<ExchangeError> for Error {
    fn from(error: ExchangeError) -> Self {
        match error {
            ExchangeError::InvalidGrant(message) => Error::Unauthorized { message },
            ExchangeError::Failed(error) => error,
        }
    }
}

/// One attempt's wait for an authorization result.
pub(super) struct Wait<'a> {
    /// The loopback listener for the browser's redirect.
    pub(super) listener: tokio::net::TcpListener,
    /// This attempt's redirect URI (`http://127.0.0.1:<port>/callback`).
    pub(super) redirect_uri: &'a str,
    /// This attempt's CSRF `state`.
    pub(super) expected_state: &'a str,
    /// When the wait ends. Counted from the start of the flow, it is not
    /// reset by a rejected paste; an exchange already under way runs to
    /// its own HTTP timeout.
    pub(super) deadline_at: tokio::time::Instant,
    /// Pasted lines, if pastes are read.
    pub(super) paste: Option<PasteLines>,
    /// Whether the browser opener succeeded, if one was launched.
    pub(super) browser: Option<tokio::sync::oneshot::Receiver<bool>>,
}

/// Wait for the first authorization code that redeems, from the loopback
/// listener or the paste source, before `wait.deadline_at`. `redeem`
/// exchanges a code at `/token`; exchanges run one at a time.
///
/// - An invalid paste is reported through `prompt` and the wait continues.
/// - A valid pasted code that `redeem` rejects as
///   [`ExchangeError::InvalidGrant`] is reported the same way: the
///   listener, the paste source and the deadline stay as they are. Any
///   other redemption failure ends the wait.
/// - A code from the listener is redeemed once; whatever that yields ends
///   the wait. Invalid listener connections are dropped by
///   [`callback::wait_for_callback`].
/// - A valid OAuth error (from either source) ends the wait as
///   `Unauthorized`.
///
/// Paste EOF leaves the listener running. Returning drops the listener and
/// the paste receiver, so whichever source lost stops immediately. When the
/// listener wins while a paste prompt is waiting for input, a newline ends
/// the prompt's line first, so the next message starts on its own.
pub(super) async fn await_authorization<T, Fut>(
    wait: Wait<'_>,
    prompt: impl Fn(&str),
    mut redeem: impl FnMut(String) -> Fut,
) -> Result<T, Error>
where
    Fut: Future<Output = Result<T, ExchangeError>>,
{
    let Wait {
        listener,
        redirect_uri,
        expected_state,
        deadline_at,
        mut paste,
        mut browser,
    } = wait;
    let callback = callback::wait_for_callback(listener, redirect_uri, expected_state, deadline_at);
    tokio::pin!(callback);

    // Whether the last prompt ends mid-line, waiting for a paste.
    let mut prompt_open = paste.is_some();
    if prompt_open {
        prompt(PASTE_PROMPT);
    } else {
        prompt("Waiting for the browser to finish signing in...\n");
    }

    loop {
        tokio::select! {
            result = &mut callback => {
                if prompt_open {
                    prompt("\n");
                }
                return Ok(redeem(result?).await?);
            }
            opened = recv_browser(&mut browser) => {
                browser = None;
                if !opened {
                    if prompt_open {
                        prompt("\n");
                    }
                    prompt(&format!("{BROWSER_FAILED}\n"));
                    prompt_open = paste.is_some();
                    if prompt_open {
                        prompt(REPASTE_PROMPT);
                    }
                }
            }
            line = recv_paste(&mut paste) => {
                let Some(line) = line else {
                    // EOF: stop reading, keep listening.
                    paste = None;
                    continue;
                };
                // Every outcome below either ends the wait or shows a new
                // prompt, which again waits mid-line.
                match parse_pasted_authorization(&line, redirect_uri, expected_state) {
                    Ok(PastedAuth::Code(code)) => match redeem(code).await {
                        Ok(tokens) => return Ok(tokens),
                        Err(ExchangeError::InvalidGrant(reason)) => prompt(&format!(
                            "The daemon did not accept that code: {reason}.\n{REPASTE_PROMPT}"
                        )),
                        Err(ExchangeError::Failed(error)) => return Err(error),
                    },
                    Ok(denied @ PastedAuth::Denied { .. }) => {
                        return Err(Error::Unauthorized { message: denied.to_string() });
                    }
                    Err(PasteError::Empty) => prompt(REPASTE_PROMPT),
                    Err(e) => prompt(&format!("{e}.\n{REPASTE_PROMPT}")),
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

/// Whether the browser opener succeeded (a dropped sender counts as a
/// failure), or a future that never resolves once it has been reported or
/// when no opener was launched.
async fn recv_browser(browser: &mut Option<tokio::sync::oneshot::Receiver<bool>>) -> bool {
    match browser {
        Some(rx) => rx.await.unwrap_or(false),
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

/// Redeem `code` at `/token`. A `400` whose `error` is `invalid_grant` is
/// [`ExchangeError::InvalidGrant`]; every other failure is
/// [`ExchangeError::Failed`], classified by [`classify_token_error`]. The
/// daemon's `error_description` is rendered through
/// [`escape_control_chars`] before it reaches the terminal.
pub(super) async fn exchange_code_for_tokens(
    base_url: &str,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<(String, Option<String>, i64), ExchangeError> {
    let client = build_http_client(Duration::from_secs(30)).map_err(ExchangeError::Failed)?;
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
        .map_err(|_| ExchangeError::Failed(Error::DaemonUnreachable))?;

    let status = resp.status();
    let json: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        let error_code = json.get("error").and_then(|v| v.as_str());
        let msg = escape_control_chars(
            json.get("error_description")
                .and_then(|v| v.as_str())
                .or(error_code)
                .unwrap_or("token exchange failed"),
        );
        if status == reqwest::StatusCode::BAD_REQUEST && error_code == Some("invalid_grant") {
            return Err(ExchangeError::InvalidGrant(msg));
        }
        return Err(ExchangeError::Failed(classify_token_error(status, msg)));
    }

    let access_token = json
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            ExchangeError::Failed(Error::Internal {
                message: "token response is missing access_token".to_string(),
                correlation_id: "login_token_response".to_string(),
            })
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
