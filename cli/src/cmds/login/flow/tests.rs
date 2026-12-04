use super::*;
use std::sync::{Arc, Mutex};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

const STATE: &str = "expected-state";

struct Attempt {
    listener: TcpListener,
    addr: String,
    redirect_uri: String,
}

async fn attempt() -> Attempt {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    let redirect_uri = format!("http://{addr}/callback");
    Attempt {
        listener,
        addr,
        redirect_uri,
    }
}

type WaitHandle = tokio::task::JoinHandle<Result<String, Error>>;

/// Every prompt `await_authorization` printed, plus a feed of them as they
/// happen, so a test can wait for a specific one instead of sleeping.
struct Prompts {
    all: Arc<Mutex<Vec<String>>>,
    feed: tokio::sync::mpsc::UnboundedReceiver<String>,
}

impl Prompts {
    /// Wait until a prompt containing `needle` has been printed.
    async fn wait_for(&mut self, needle: &str) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(prompt) = self.feed.recv().await {
                if prompt.contains(needle) {
                    return;
                }
            }
            panic!("the prompt feed ended before {needle:?} was printed");
        })
        .await
        .unwrap_or_else(|_| panic!("no prompt containing {needle:?} was printed"));
    }

    fn joined(&self) -> String {
        self.all.lock().unwrap().join("")
    }
}

/// A `redeem` stand-in: codes listed in `rejected` get `invalid_grant`, a
/// code equal to `failing` gets a 5xx-class failure, anything else redeems
/// to itself. Records every code it was given, in order.
fn fake_redeem(
    rejected: Vec<String>,
    failing: Option<String>,
    redeemed: Arc<Mutex<Vec<String>>>,
) -> impl FnMut(String) -> std::future::Ready<Result<String, ExchangeError>> {
    move |code: String| {
        redeemed.lock().unwrap().push(code.clone());
        std::future::ready(if rejected.contains(&code) {
            Err(ExchangeError::InvalidGrant("unknown code".to_string()))
        } else if failing.as_ref() == Some(&code) {
            Err(ExchangeError::Failed(Error::Internal {
                message: "daemon's /token endpoint returned 500".to_string(),
                correlation_id: "test".to_string(),
            }))
        } else {
            Ok(code)
        })
    }
}

/// Run `await_authorization` in the background with a redeem that accepts
/// every code, recording every prompt it prints.
fn spawn_wait(
    attempt: Attempt,
    paste: Option<PasteLines>,
    deadline: Duration,
) -> (WaitHandle, Prompts) {
    spawn_wait_with(
        attempt,
        paste,
        deadline,
        fake_redeem(vec![], None, Arc::default()),
    )
}

fn spawn_wait_with(
    attempt: Attempt,
    paste: Option<PasteLines>,
    deadline: Duration,
    redeem: impl FnMut(String) -> std::future::Ready<Result<String, ExchangeError>> + Send + 'static,
) -> (WaitHandle, Prompts) {
    let all = Arc::new(Mutex::new(Vec::new()));
    let (feed_tx, feed) = tokio::sync::mpsc::unbounded_channel();
    let recorded = all.clone();
    let deadline_at = tokio::time::Instant::now() + deadline;
    let handle = tokio::spawn(async move {
        await_authorization(
            Wait {
                listener: attempt.listener,
                redirect_uri: &attempt.redirect_uri,
                expected_state: STATE,
                deadline_at,
                paste,
                browser: None,
            },
            move |message| {
                recorded.lock().unwrap().push(message.to_string());
                let _ = feed_tx.send(message.to_string());
            },
            redeem,
        )
        .await
    });
    (handle, Prompts { all, feed })
}

async fn send_callback(addr: &str, query: &str) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(format!("GET /callback?{query} HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes())
        .await
        .unwrap();
}

async fn finish(handle: WaitHandle) -> Result<String, Error> {
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("the wait must end promptly once a valid result arrives")
        .expect("task must not panic")
}

/// A code with the exact syntax of one this server issues.
fn code() -> String {
    localdb_core::auth::mint_secret().secret
}

#[tokio::test]
async fn a_valid_paste_wins_and_closes_the_listener() {
    let attempt = attempt().await;
    let addr = attempt.addr.clone();
    let url = format!("{}?code=pasted&state={STATE}\n", attempt.redirect_uri);
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (handle, _) = spawn_wait(attempt, Some(rx), Duration::from_secs(30));

    tx.send(url).unwrap();
    assert_eq!(finish(handle).await.unwrap(), "pasted");

    // The losing source is gone: nothing listens on the port any more, so
    // a late browser redirect cannot keep the process alive.
    assert!(
        TcpStream::connect(&addr).await.is_err(),
        "the listener must be closed once a paste wins"
    );
}

#[tokio::test]
async fn a_pasted_bare_code_wins() {
    let attempt = attempt().await;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (handle, _) = spawn_wait(attempt, Some(rx), Duration::from_secs(30));
    let code = code();
    tx.send(format!("  {code} \n")).unwrap();
    assert_eq!(finish(handle).await.unwrap(), code);
}

/// The callback completes the wait while the paste source stays open and
/// silent — success needs no keystroke. The prompt's line is ended first,
/// so the next message does not land on it.
#[tokio::test]
async fn the_callback_wins_while_the_paste_source_is_idle() {
    let attempt = attempt().await;
    let addr = attempt.addr.clone();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (handle, prompts) = spawn_wait(attempt, Some(rx), Duration::from_secs(30));

    send_callback(&addr, &format!("code=from-browser&state={STATE}")).await;
    assert_eq!(finish(handle).await.unwrap(), "from-browser");
    assert!(
        prompts.joined().ends_with(&format!("{PASTE_PROMPT}\n")),
        "the open prompt line must be ended: {:?}",
        prompts.joined()
    );
    drop(tx);
}

/// Invalid pastes are reported, with the reason and the short re-prompt,
/// and the wait continues; the callback that arrives afterwards still wins.
#[tokio::test]
async fn bad_pastes_then_a_good_callback() {
    let attempt = attempt().await;
    let addr = attempt.addr.clone();
    let redirect_uri = attempt.redirect_uri.clone();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (handle, mut prompts) = spawn_wait(attempt, Some(rx), Duration::from_secs(30));

    tx.send("127.0.0.1/callback?code=x\n".to_string()).unwrap();
    tx.send("/callback?state=abc\n".to_string()).unwrap();
    tx.send(format!("{redirect_uri}?code=x&state=other\n"))
        .unwrap();
    // The last rejection: once it is printed, every paste was processed.
    prompts
        .wait_for(&localdb_core::auth::PasteError::StateMismatch.to_string())
        .await;
    send_callback(&addr, &format!("code=good&state={STATE}")).await;

    assert_eq!(finish(handle).await.unwrap(), "good");
    let prompts = prompts.joined();
    for error in [
        localdb_core::auth::PasteError::MalformedUrl,
        localdb_core::auth::PasteError::NotACode,
        localdb_core::auth::PasteError::StateMismatch,
    ] {
        assert!(prompts.contains(&error.to_string()), "{prompts}");
    }
    assert_eq!(
        prompts.matches(PASTE_PROMPT).count(),
        1,
        "the long prompt is shown once: {prompts}"
    );
    assert_eq!(
        prompts.matches(REPASTE_PROMPT).count(),
        3,
        "each rejected paste is followed by the short prompt: {prompts}"
    );
}

/// A truncated redirect URL is not a code: it is rejected, and the
/// listener stays live for the browser's callback.
#[tokio::test]
async fn a_truncated_paste_then_a_good_callback() {
    let attempt = attempt().await;
    let addr = attempt.addr.clone();
    let redeemed = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (handle, mut prompts) = spawn_wait_with(
        attempt,
        Some(rx),
        Duration::from_secs(30),
        fake_redeem(vec![], None, redeemed.clone()),
    );

    tx.send("/callback?state=abc\n".to_string()).unwrap();
    prompts
        .wait_for(&localdb_core::auth::PasteError::NotACode.to_string())
        .await;
    send_callback(&addr, &format!("code=good&state={STATE}")).await;

    assert_eq!(finish(handle).await.unwrap(), "good");
    assert_eq!(
        *redeemed.lock().unwrap(),
        vec!["good".to_string()],
        "the truncated paste must never reach /token"
    );
}

/// A pasted code `/token` rejects as `invalid_grant` does not end the
/// login: the reason is shown, the prompt repeats, and the browser's
/// callback still completes it.
#[tokio::test]
async fn an_invalid_grant_paste_then_a_good_callback() {
    let attempt = attempt().await;
    let addr = attempt.addr.clone();
    let wrong = code();
    let redeemed = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (handle, mut prompts) = spawn_wait_with(
        attempt,
        Some(rx),
        Duration::from_secs(30),
        fake_redeem(vec![wrong.clone()], None, redeemed.clone()),
    );

    tx.send(format!("{wrong}\n")).unwrap();
    prompts.wait_for("did not accept that code").await;
    send_callback(&addr, &format!("code=good&state={STATE}")).await;

    assert_eq!(finish(handle).await.unwrap(), "good");
    assert_eq!(*redeemed.lock().unwrap(), vec![wrong, "good".to_string()]);
    let prompts = prompts.joined();
    assert!(prompts.contains("unknown code"), "{prompts}");
    assert!(prompts.contains(REPASTE_PROMPT), "{prompts}");
}

/// A failed exchange that is not an explicit `invalid_grant` (a 5xx, a
/// network failure) is terminal: the daemon may have consumed the code.
#[tokio::test]
async fn a_server_error_on_a_pasted_code_is_terminal() {
    let attempt = attempt().await;
    let addr = attempt.addr.clone();
    let failing = code();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (handle, _) = spawn_wait_with(
        attempt,
        Some(rx),
        Duration::from_secs(30),
        fake_redeem(vec![], Some(failing.clone()), Arc::default()),
    );

    tx.send(format!("{failing}\n")).unwrap();
    let error = finish(handle).await.expect_err("a 5xx must end the login");
    assert!(matches!(error, Error::Internal { .. }), "{error:?}");
    assert!(
        TcpStream::connect(&addr).await.is_err(),
        "the listener is gone once the login has failed"
    );
}

/// A code from the listener is redeemed once; an `invalid_grant` for it
/// ends the login (there is no other callback to wait for).
#[tokio::test]
async fn an_invalid_grant_for_the_callback_code_is_terminal() {
    let attempt = attempt().await;
    let addr = attempt.addr.clone();
    let (handle, _) = spawn_wait_with(
        attempt,
        None,
        Duration::from_secs(30),
        fake_redeem(vec!["from-browser".to_string()], None, Arc::default()),
    );
    send_callback(&addr, &format!("code=from-browser&state={STATE}")).await;
    let error = finish(handle).await.expect_err("must fail");
    assert!(matches!(error, Error::Unauthorized { .. }), "{error:?}");
}

/// A pasted OAuth error for this attempt is terminal, like the same error
/// arriving on the listener.
#[tokio::test]
async fn a_pasted_denial_ends_the_wait() {
    let attempt = attempt().await;
    let url = format!(
        "{}?error=access_denied&error_description=no+thanks&state={STATE}\n",
        attempt.redirect_uri
    );
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (handle, _) = spawn_wait(attempt, Some(rx), Duration::from_secs(30));
    tx.send(url).unwrap();

    let error = finish(handle).await.expect_err("a denial must fail");
    assert!(matches!(error, Error::Unauthorized { .. }), "{error:?}");
    assert!(
        error.to_string().contains("access_denied: no thanks"),
        "{error}"
    );
}

/// EOF on the paste source stops reading but keeps the listener live.
#[tokio::test]
async fn paste_eof_keeps_the_listener_alive() {
    let attempt = attempt().await;
    let addr = attempt.addr.clone();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    drop(tx);
    let (handle, _) = spawn_wait(attempt, Some(rx), Duration::from_secs(30));

    tokio::time::sleep(Duration::from_millis(20)).await;
    send_callback(&addr, &format!("code=after-eof&state={STATE}")).await;
    assert_eq!(finish(handle).await.unwrap(), "after-eof");
}

#[tokio::test]
async fn without_a_paste_source_only_the_callback_counts() {
    let attempt = attempt().await;
    let addr = attempt.addr.clone();
    let (handle, prompts) = spawn_wait(attempt, None, Duration::from_secs(30));
    send_callback(&addr, &format!("code=only&state={STATE}")).await;
    assert_eq!(finish(handle).await.unwrap(), "only");
    assert!(
        !prompts.joined().contains(PASTE_PROMPT),
        "no paste prompt without a paste source"
    );
}

#[tokio::test]
async fn the_deadline_bounds_the_wait_even_with_an_idle_paste_source() {
    let attempt = attempt().await;
    let (_tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (handle, _) = spawn_wait(attempt, Some(rx), Duration::from_millis(100));
    let error = finish(handle).await.expect_err("the deadline must fire");
    assert!(matches!(error, Error::Unauthorized { .. }), "{error:?}");
}

/// Pastes are read only from a terminal in the foreground: never from a
/// pipe, and never from a background job, whose first read would stop it.
#[test]
fn pastes_are_read_only_from_a_foreground_terminal() {
    assert!(paste_reader_allowed(true, true));
    assert!(!paste_reader_allowed(true, false), "background job");
    assert!(!paste_reader_allowed(false, true), "piped stdin");
    assert!(!paste_reader_allowed(false, false));
}

// -----------------------------------------------------------------
// `perform_login` against a real daemon
// -----------------------------------------------------------------

use super::super::tests::{ctx_for, fake_browser_opener, spawn_test_daemon};
use localdb_core::auth::Role;

async fn admin_key(state: &server::AppState, name: &str) -> String {
    let user = state.auth().create_user(name, Role::Admin).await.unwrap();
    state.auth().issue_api_key(&user.id).await.unwrap().secret
}

/// The browser opener runs detached: one that never returns (a text-mode
/// browser holding the terminal) does not stop the browser's callback from
/// completing the login.
#[tokio::test]
async fn a_browser_opener_that_never_returns_does_not_block_the_login() {
    let (dir, state, base_url) = spawn_test_daemon().await;
    let api_key = admin_key(&state, "lynx-user").await;
    let ctx = ctx_for(&dir);

    let submit_consent = fake_browser_opener(api_key);
    let opener = move |url: &str| -> bool {
        submit_consent(url);
        loop {
            std::thread::park();
        }
    };
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        perform_login(
            &ctx,
            &base_url,
            false,
            opener,
            None,
            Duration::from_secs(15),
        ),
    )
    .await
    .expect("a blocked opener must not hold up the login");
    assert!(result.is_ok(), "{:?}", result.err());
}

/// `/token` answers an unknown code with `400 invalid_grant`, which the
/// exchange reports as such — the one failure a pasted code may retry.
#[tokio::test]
async fn an_unknown_code_is_an_invalid_grant() {
    let (_dir, _state, base_url) = spawn_test_daemon().await;
    let (verifier, _) = localdb_core::auth::generate_pkce_pair();
    let result =
        exchange_code_for_tokens(&base_url, &code(), "http://127.0.0.1:1/callback", &verifier)
            .await;
    assert!(
        matches!(result, Err(ExchangeError::InvalidGrant(_))),
        "{result:?}"
    );
}

/// End to end: a well-formed but wrong pasted code is rejected by the real
/// `/token`, the login keeps waiting, and the browser's callback completes
/// it — persisting the credential once.
#[tokio::test]
async fn perform_login_survives_a_rejected_pasted_code() {
    let (dir, state, base_url) = spawn_test_daemon().await;
    let api_key = admin_key(&state, "retry-user").await;
    let ctx = ctx_for(&dir);

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let submit_consent = fake_browser_opener(api_key);
    // The wrong code is queued before the consent form is even submitted,
    // so it reaches `/token` well before the browser's callback can.
    let opener = move |url: &str| {
        tx.send(format!("{}\n", code())).unwrap();
        submit_consent(url)
    };
    let bearer = perform_login(
        &ctx,
        &base_url,
        false,
        opener,
        Some(rx),
        Duration::from_secs(30),
    )
    .await
    .expect("a rejected paste must not end the login");

    let credentials_file = crate::credentials::credentials_path(&dir.path().join("config.yaml"));
    let entry = crate::credentials::lookup_entry(&credentials_file, &base_url)
        .expect("credentials.json must have an entry");
    assert_eq!(entry.access_token.as_deref(), Some(bearer.as_str()));
}

#[test]
fn the_authorize_url_carries_no_setup_code_and_a_loopback_redirect() {
    let url = build_authorize_url(
        "http://127.0.0.1:7700",
        "http://127.0.0.1:5555/callback",
        "state1",
        "challenge1",
    );
    let parsed = reqwest::Url::parse(&url).unwrap();
    let pairs: std::collections::HashMap<String, String> =
        parsed.query_pairs().into_owned().collect();
    assert_eq!(parsed.path(), "/authorize");
    assert_eq!(pairs["client_id"], "localdb-cli");
    assert_eq!(pairs["redirect_uri"], "http://127.0.0.1:5555/callback");
    assert_eq!(pairs["state"], "state1");
    assert_eq!(pairs["code_challenge"], "challenge1");
    assert_eq!(pairs["code_challenge_method"], "S256");
    assert!(!pairs.contains_key("setup_code"), "{url}");
}

// -----------------------------------------------------------------
// `/token` error classification (5xx must not report as Unauthorized)
// -----------------------------------------------------------------

#[test]
fn classify_token_error_5xx_is_not_unauthorized() {
    for status in [500, 502, 503] {
        let error = classify_token_error(
            reqwest::StatusCode::from_u16(status).unwrap(),
            "boom".to_string(),
        );
        assert!(
            !matches!(error, Error::Unauthorized { .. }),
            "a {status} /token response must not classify as Unauthorized: {error:?}"
        );
    }
}

#[test]
fn classify_token_error_4xx_oauth_errors_are_unauthorized() {
    for status in [400, 401] {
        let error = classify_token_error(
            reqwest::StatusCode::from_u16(status).unwrap(),
            "invalid_grant".to_string(),
        );
        assert!(
            matches!(error, Error::Unauthorized { .. }),
            "a {status} /token response must classify as Unauthorized: {error:?}"
        );
    }
}
