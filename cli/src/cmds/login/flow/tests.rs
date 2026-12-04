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
type Prompts = Arc<Mutex<Vec<String>>>;

/// Run `await_authorization` in the background, recording every prompt it
/// prints.
fn spawn_wait(
    attempt: Attempt,
    paste: Option<PasteLines>,
    deadline: Duration,
) -> (WaitHandle, Prompts) {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let recorded = prompts.clone();
    let handle = tokio::spawn(async move {
        await_authorization(
            attempt.listener,
            &attempt.redirect_uri,
            STATE,
            paste,
            deadline,
            move |message| recorded.lock().unwrap().push(message.to_string()),
        )
        .await
    });
    (handle, prompts)
}

async fn send_callback(addr: &str, query: &str) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(format!("GET /callback?{query} HTTP/1.1\r\n\r\n").as_bytes())
        .await
        .unwrap();
}

async fn finish(handle: WaitHandle) -> Result<String, Error> {
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("the wait must end promptly once a valid result arrives")
        .expect("task must not panic")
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
    tx.send("  ldb_bare \n".to_string()).unwrap();
    assert_eq!(finish(handle).await.unwrap(), "ldb_bare");
}

/// The callback completes the wait while the paste source stays open and
/// silent — success needs no keystroke.
#[tokio::test]
async fn the_callback_wins_while_the_paste_source_is_idle() {
    let attempt = attempt().await;
    let addr = attempt.addr.clone();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (handle, _) = spawn_wait(attempt, Some(rx), Duration::from_secs(30));

    send_callback(&addr, &format!("code=from-browser&state={STATE}")).await;
    assert_eq!(finish(handle).await.unwrap(), "from-browser");
    drop(tx);
}

/// Invalid pastes are reported, with the reason, and the wait continues;
/// the callback that arrives afterwards still wins.
#[tokio::test]
async fn bad_pastes_then_a_good_callback() {
    let attempt = attempt().await;
    let addr = attempt.addr.clone();
    let redirect_uri = attempt.redirect_uri.clone();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (handle, prompts) = spawn_wait(attempt, Some(rx), Duration::from_secs(30));

    tx.send("127.0.0.1/callback?code=x\n".to_string()).unwrap();
    tx.send(format!("{redirect_uri}?code=x&state=other\n"))
        .unwrap();
    tx.send("\n".to_string()).unwrap();
    // Let the bad pastes be processed before the callback lands.
    tokio::time::sleep(Duration::from_millis(50)).await;
    send_callback(&addr, &format!("code=good&state={STATE}")).await;

    assert_eq!(finish(handle).await.unwrap(), "good");
    let prompts = prompts.lock().unwrap().join("");
    assert!(
        prompts.contains(&localdb_core::auth::PasteError::MalformedUrl.to_string()),
        "{prompts}"
    );
    assert!(
        prompts.contains(&localdb_core::auth::PasteError::StateMismatch.to_string()),
        "{prompts}"
    );
    assert_eq!(
        prompts.matches(PASTE_PROMPT).count(),
        4,
        "the prompt is shown once, then again after each rejected paste: {prompts}"
    );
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
        !prompts.lock().unwrap().join("").contains(PASTE_PROMPT),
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
