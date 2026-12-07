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
    auth::{parse_pasted_authorization, PasteError, PastedAuth},
    Error,
};

use super::{
    callback, credentials_file_ready, send_until_not_rate_limited, write_credential, CLIENT_ID,
};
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
/// not. That check cannot cover a read already waiting when the process
/// moves to the background (suspended at the prompt and resumed with `bg`),
/// so on Unix the thread also blocks `SIGTTIN` for itself: a background
/// read then fails with `EIO` instead of stopping the whole process, and
/// the failure ends the paste source like EOF.
pub(super) fn terminal_paste_lines() -> Option<PasteLines> {
    use std::io::IsTerminal as _;

    if !paste_reader_allowed(std::io::stdin().is_terminal(), in_terminal_foreground()) {
        return None;
    }
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let spawned = std::thread::Builder::new()
        .name("login-paste".to_string())
        .spawn(move || {
            block_sigttin_on_this_thread();
            forward_lines(std::io::stdin().lock(), in_terminal_foreground, &tx);
        });
    spawned.ok().map(|_| rx)
}

/// Send each line read from `reader` to `tx` while `in_foreground()` holds.
/// EOF, a read error (`EIO` from a background read) or a closed receiver
/// ends the loop, and dropping the caller's sender then reads as EOF.
pub(super) fn forward_lines(
    mut reader: impl std::io::BufRead,
    in_foreground: impl Fn() -> bool,
    tx: &tokio::sync::mpsc::UnboundedSender<String>,
) {
    while in_foreground() {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if tx.send(line).is_err() {
                    break;
                }
            }
        }
    }
}

/// Block `SIGTTIN` for the calling thread only. A terminal read from a
/// background process group then fails with `EIO` instead of stopping the
/// process (POSIX `read()`; checked against the thread's own mask on Linux
/// and macOS).
#[cfg(unix)]
fn block_sigttin_on_this_thread() {
    // SAFETY: `set` is a local, initialised by `sigemptyset` before use;
    // `pthread_sigmask` changes only this thread's mask and accepts a null
    // pointer for the old mask it does not need.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTTIN);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
}

#[cfg(not(unix))]
fn block_sigttin_on_this_thread() {}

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

/// Whether `localdb login` may open a browser by itself. Always on macOS
/// and Windows, whose openers hand the URL to a desktop application. On
/// other Unix systems only in a graphical session (see
/// [`graphical_session`]): without one no graphical browser can start, and
/// `xdg-open` could only fail or start a text-mode browser, which cannot
/// reach this terminal through inherited standard streams or `/dev/tty`
/// (see `xdg_open_command`) and so could not be used.
pub(super) fn browser_auto_open_allowed() -> bool {
    if !cfg!(unix) || cfg!(target_os = "macos") {
        return true;
    }
    graphical_session(
        std::env::var_os("DISPLAY").as_deref(),
        std::env::var_os("WAYLAND_DISPLAY").as_deref(),
    )
}

/// Whether a graphical session is present: `DISPLAY` or `WAYLAND_DISPLAY`
/// is set and not empty.
pub(super) fn graphical_session(
    display: Option<&std::ffi::OsStr>,
    wayland_display: Option<&std::ffi::OsStr>,
) -> bool {
    let set = |v: Option<&std::ffi::OsStr>| v.is_some_and(|v| !v.is_empty());
    set(display) || set(wayland_display)
}

/// Open `url` in the system browser and report whether that worked; runs
/// on the flow's detached opener thread. On Unix other than macOS this runs
/// `xdg-open` itself rather than through the `webbrowser` crate, which
/// starts a text-mode browser (from `$BROWSER`, or a desktop entry with
/// `Terminal=true`) in the foreground with this terminal's streams. See
/// [`xdg_open_command`] for how it is kept off the terminal.
#[cfg(all(unix, not(target_os = "macos")))]
pub(super) fn open_system_browser(url: &str) -> bool {
    run_opener(xdg_open_command(url))
}

/// Open `url` in the system browser and report whether that worked. On
/// macOS and Windows the `webbrowser` crate hands the URL to the desktop;
/// its output is suppressed, so nothing reaches stdout (`--json`).
#[cfg(not(all(unix, not(target_os = "macos"))))]
pub(super) fn open_system_browser(url: &str) -> bool {
    webbrowser::open_browser_with_options(
        webbrowser::Browser::Default,
        url,
        webbrowser::BrowserOptions::new().with_suppress_output(true),
    )
    .is_ok()
}

/// `xdg-open <url>` with stdin, stdout and stderr all `/dev/null`, in a
/// new session without a controlling terminal, so whatever it starts,
/// including a text-mode browser, cannot reach this terminal through
/// inherited streams or `/dev/tty`.
#[cfg(all(unix, any(test, not(target_os = "macos"))))]
pub(super) fn xdg_open_command(url: &str) -> std::process::Command {
    let mut command = std::process::Command::new("xdg-open");
    command.arg(url);
    detach_from_terminal(&mut command);
    command
}

/// Give `command` null stdio and a new session, which leaves it without a
/// controlling terminal.
#[cfg(all(unix, any(test, not(target_os = "macos"))))]
pub(super) fn detach_from_terminal(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;

    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: the closure runs in the forked child before `exec`, where
    // only async-signal-safe calls are allowed. It calls only `setsid`,
    // which is async-signal-safe, reads `errno` on failure, and builds an
    // OS-error `io::Error`, which does not allocate. A forked child is
    // never a process-group leader, so `setsid` succeeds there.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Spawn `command` and wait for it: `true` when it exits successfully,
/// `false` when it cannot be started (no `xdg-open` installed) or exits
/// otherwise. Waiting only reaps it; the opener thread is never joined, so
/// a command that does not exit holds up nothing.
#[cfg(all(unix, any(test, not(target_os = "macos"))))]
pub(super) fn run_opener(mut command: std::process::Command) -> bool {
    command
        .spawn()
        .and_then(|mut child| child.wait())
        .is_ok_and(|status| status.success())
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
/// [`open_system_browser`]. It runs on a detached thread and is never awaited,
/// so an opener that blocks cannot hold up the listener, the paste prompt
/// or the deadline. `no_browser` skips it (production also sets it when
/// [`browser_auto_open_allowed`] does not hold); the URL is printed either
/// way. `paste` is the pasted-line source ([`terminal_paste_lines`]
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
    let credentials_file = credentials_file_ready(ctx, "logging in")?;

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
            async move {
                exchange_code_for_tokens(base_url, &code, &redirect_uri, &verifier, deadline_at)
                    .await
            }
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
    /// The last moment a result may arrive and start an exchange. Counted
    /// from the start of the flow, it is not reset by a rejected paste,
    /// and it never interrupts an exchange already under way.
    pub(super) deadline_at: tokio::time::Instant,
    /// Pasted lines, if pastes are read.
    pub(super) paste: Option<PasteLines>,
    /// Whether the browser opener succeeded, if one was launched.
    pub(super) browser: Option<tokio::sync::oneshot::Receiver<bool>>,
}

/// Wait for the first authorization code that redeems, from the loopback
/// listener or the paste source. `redeem` exchanges a code at `/token`;
/// exchanges run one at a time.
///
/// The listener ([`callback::serve_callbacks`]) runs concurrently with
/// [`decide`], an exchange in flight included: a browser that arrives
/// meanwhile is answered at once and its result is queued. Only the first
/// valid callback is queued — the wait ends on it — and later ones are
/// answered and discarded. Returning drops the listener and the paste
/// receiver, so whichever source lost stops immediately.
pub(super) async fn await_authorization<T, Fut>(
    wait: Wait<'_>,
    prompt: impl Fn(&str),
    redeem: impl FnMut(String) -> Fut,
) -> Result<T, Error>
where
    Fut: Future<Output = Result<T, ExchangeError>>,
{
    let (results, callbacks) = tokio::sync::mpsc::channel(1);
    let serve = callback::serve_callbacks(
        wait.listener,
        wait.redirect_uri,
        wait.expected_state,
        results,
    );
    let sources = Sources {
        callbacks,
        paste: wait.paste,
        browser: wait.browser,
        redirect_uri: wait.redirect_uri,
        expected_state: wait.expected_state,
        deadline_at: wait.deadline_at,
    };

    // The listener is polled alongside the decision, exchanges included,
    // and dropped (closing its port) as soon as the decision is made.
    tokio::select! {
        decided = decide(sources, prompt, redeem) => decided,
        failed = serve => Err(failed),
    }
}

/// What [`decide`] waits on: [`Wait`] with the listener replaced by the
/// results it publishes.
pub(super) struct Sources<'a> {
    /// Valid callbacks from the listener, stamped with when they arrived.
    pub(super) callbacks: tokio::sync::mpsc::Receiver<callback::Received>,
    pub(super) paste: Option<PasteLines>,
    pub(super) browser: Option<tokio::sync::oneshot::Receiver<bool>>,
    pub(super) redirect_uri: &'a str,
    pub(super) expected_state: &'a str,
    pub(super) deadline_at: tokio::time::Instant,
}

/// Decide the login from the callbacks, the pastes and the deadline.
///
/// - An exchange starts only for a result that arrived before
///   `deadline_at` — a callback by the time the listener validated it, a
///   paste by the time it is read here. An exchange in flight when the
///   deadline passes runs to completion.
/// - An invalid paste is reported through `prompt` and the wait continues.
/// - A valid pasted code that `redeem` rejects as
///   [`ExchangeError::InvalidGrant`] is reported the same way: the
///   callbacks, the paste source and the deadline stay as they are. Any
///   other redemption failure ends the wait.
/// - A callback ends the wait: its browser answer is let finish first, then
///   its code is redeemed once, and whatever that yields is the result.
/// - A valid OAuth error (from either source) ends the wait as
///   `Unauthorized`.
///
/// Paste EOF, or a read error such as `EIO` from a background read, leaves
/// the callbacks waited on. When a callback wins while a paste prompt is
/// waiting for input, a newline ends the prompt's line first, so the next
/// message starts on its own.
pub(super) async fn decide<T, Fut>(
    sources: Sources<'_>,
    prompt: impl Fn(&str),
    mut redeem: impl FnMut(String) -> Fut,
) -> Result<T, Error>
where
    Fut: Future<Output = Result<T, ExchangeError>>,
{
    let Sources {
        mut callbacks,
        mut paste,
        mut browser,
        redirect_uri,
        expected_state,
        deadline_at,
    } = sources;
    let timed_out = || Error::Unauthorized {
        message: "timed out waiting for the browser to complete login".to_string(),
    };

    // Whether the last prompt ends mid-line, waiting for a paste.
    let mut prompt_open = paste.is_some();
    if prompt_open {
        prompt(PASTE_PROMPT);
    } else {
        prompt("Waiting for the browser to finish signing in...\n");
    }

    let received = loop {
        // Biased: a callback queued during an exchange is taken before
        // the deadline branch, which may already be ready.
        tokio::select! {
            biased;
            Some(received) = callbacks.recv() => break received,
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
                    // EOF or a read error: stop reading, keep listening.
                    paste = None;
                    continue;
                };
                if tokio::time::Instant::now() >= deadline_at {
                    if let Some(received) = queued_on_time(&mut callbacks, deadline_at) {
                        break received;
                    }
                    return Err(timed_out());
                }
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
            () = tokio::time::sleep_until(deadline_at) => {
                if let Some(received) = queued_on_time(&mut callbacks, deadline_at) {
                    break received;
                }
                if prompt_open {
                    prompt("\n");
                }
                return Err(timed_out());
            }
        }
    };

    if prompt_open {
        prompt("\n");
    }
    // The browser's answer finishes before anything can end the wait and
    // drop the listener under it.
    let _ = received.answered.await;
    if received.at >= deadline_at {
        return Err(timed_out());
    }
    match received.auth {
        PastedAuth::Code(code) => Ok(redeem(code).await?),
        denied @ PastedAuth::Denied { .. } => Err(Error::Unauthorized {
            message: denied.to_string(),
        }),
    }
}

/// A callback already queued that the listener received before
/// `deadline_at`. Checked once more before a timeout is returned: within one
/// poll of the `select!` above the callback branch can find the queue empty,
/// a connection task can then publish an on-time result, and the deadline
/// branch can still win that same poll.
pub(super) fn queued_on_time(
    callbacks: &mut tokio::sync::mpsc::Receiver<callback::Received>,
    deadline_at: tokio::time::Instant,
) -> Option<callback::Received> {
    callbacks
        .try_recv()
        .ok()
        .filter(|received| received.at < deadline_at)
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
/// message is chosen locally from the OAuth `error` code
/// ([`token_error_message`]); the response's `error_description` is never
/// printed, since whatever answers `/token` — a gateway in front of the
/// daemon included — controls its text.
///
/// A `429` comes from the daemon's per-address rate limiter, which answers
/// before the `/token` handler runs, so the code is still unredeemed: the
/// same exchange is sent again by [`send_until_not_rate_limited`] for as
/// long as `deadline_at` allows. Once it gives up, so does the exchange,
/// with `Error::RateLimited` and without resending.
pub(super) async fn exchange_code_for_tokens(
    base_url: &str,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
    deadline_at: tokio::time::Instant,
) -> Result<(String, Option<String>, i64), ExchangeError> {
    let client = build_http_client(Duration::from_secs(30)).map_err(ExchangeError::Failed)?;
    let resp = send_until_not_rate_limited(
        || {
            client
                .post(format!("{base_url}/token"))
                .form(&[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", redirect_uri),
                    ("client_id", CLIENT_ID),
                    ("code_verifier", verifier),
                ])
                .send()
        },
        deadline_at,
    )
    .await
    .map_err(|_| ExchangeError::Failed(Error::DaemonUnreachable))?
    .ok_or_else(token_rate_limited)?;

    let status = resp.status();
    let json: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        let error_code = json.get("error").and_then(|v| v.as_str());
        let msg = token_error_message(error_code);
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

/// The message for a failed `/token` exchange, chosen from its OAuth
/// `error` code (RFC 6749 §5.2). An unrecognised code is named only when
/// it has the shape of one — at most 40 lowercase letters, digits or `_` —
/// so a server-chosen string cannot put arbitrary text on the terminal.
pub(super) fn token_error_message(error_code: Option<&str>) -> String {
    let known = match error_code {
        Some("invalid_grant") => {
            "the code is wrong, expired, already used, or from another login attempt"
        }
        Some("invalid_client") => "the daemon does not recognise this client",
        Some("invalid_request") => "the daemon rejected the token request as malformed",
        Some("unauthorized_client" | "unsupported_grant_type") => {
            "the daemon does not allow this client to sign in this way"
        }
        Some(code)
            if !code.is_empty()
                && code.len() <= 40
                && code
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') =>
        {
            return format!("token exchange failed ({code})");
        }
        _ => "token exchange failed",
    };
    known.to_string()
}

/// The `/token` exchange gave up on the daemon's rate limiter within the
/// login deadline.
fn token_rate_limited() -> ExchangeError {
    ExchangeError::Failed(Error::RateLimited {
        message: "the daemon is rate-limiting sign-in requests from this address; \
                  retry login later"
            .to_string(),
    })
}

/// Classify an unsuccessful `/token` response by HTTP status, rather than
/// collapsing every failure into `Unauthorized`: a `5xx` means the daemon
/// itself broke while handling the exchange — the caller's credentials were
/// never actually judged — so it is reported as an internal failure, not a
/// rejected login. Every other status (RFC 6749's `/token` errors —
/// `invalid_grant`, `invalid_client`, etc. — are all `4xx`) is a genuine
/// authentication failure.
fn classify_token_error(status: reqwest::StatusCode, message: String) -> Error {
    if status.is_redirection() {
        // Redirects are never followed (`build_http_client`): the daemon
        // never sends one, so this is a proxy or gateway in front of it.
        Error::Internal {
            message: format!(
                "the /token request was redirected (HTTP {}); something in front of the daemon \
                 may require its own sign-in",
                status.as_u16()
            ),
            correlation_id: "login_token_redirect".to_string(),
        }
    } else if status.is_server_error() {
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
