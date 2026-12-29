use super::*;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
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

fn spawn_wait_with<Fut>(
    attempt: Attempt,
    paste: Option<PasteLines>,
    deadline: Duration,
    redeem: impl FnMut(String) -> Fut + Send + 'static,
) -> (WaitHandle, Prompts)
where
    Fut: Future<Output = Result<String, ExchangeError>> + Send + 'static,
{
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

/// Whether connecting to `addr` becomes refused within a few seconds of
/// the (unpaused) clock, probing every 20 ms until it does.
///
/// A single probe is not enough on any Unix. Other tests in this binary
/// fork and exec child processes, and between `fork` and `exec` the child
/// holds duplicates of every parent fd, `O_CLOEXEC` ones included —
/// close-on-exec only acts at `exec`. A fork that lands while this test's
/// listener is open keeps the kernel socket listening after the parent
/// drops its fd, until the child execs or exits, and one `connect()` in
/// that window lands in the backlog instead of being refused. So the
/// property under test is "closed within a few seconds", not "closed at
/// the first probe". Retrying cannot hide a real leak: a listener that is
/// still owned keeps accepting for the full deadline and the probe reports
/// false.
async fn listener_closed(addr: &str) -> bool {
    async fn refused(addr: &str) -> bool {
        matches!(
            TcpStream::connect(addr).await,
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused
        )
    }
    let probe = async {
        while !refused(addr).await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        true
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    tokio::time::timeout_at(deadline, probe)
        .await
        .unwrap_or(false)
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
        listener_closed(&addr).await,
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
    assert!(
        finish(handle).await.unwrap() == code,
        "the pasted code is returned trimmed"
    );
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
        assert!(
            prompts.contains(&error.to_string()),
            "the prompts must report: {error}"
        );
    }
    assert_eq!(
        prompts.matches(PASTE_PROMPT).count(),
        1,
        "the long prompt is shown once"
    );
    assert_eq!(
        prompts.matches(REPASTE_PROMPT).count(),
        3,
        "each rejected paste is followed by the short prompt"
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
    assert!(
        *redeemed.lock().unwrap() == vec!["good".to_string()],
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
    assert!(
        *redeemed.lock().unwrap() == vec![wrong, "good".to_string()],
        "the pasted code is redeemed first, then the callback's"
    );
    let prompts = prompts.joined();
    assert!(
        prompts.contains("unknown code"),
        "the prompts must say the code was unknown"
    );
    assert!(
        prompts.contains(REPASTE_PROMPT),
        "the prompts must ask for the code again"
    );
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
    let Err(error) = finish(handle).await else {
        panic!("a 5xx must end the login");
    };
    assert!(matches!(error, Error::Internal { .. }), "{error:?}");
    assert!(
        listener_closed(&addr).await,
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
    let Err(error) = finish(handle).await else {
        panic!("must fail");
    };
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

    let Err(error) = finish(handle).await else {
        panic!("a denial must fail");
    };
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
    let Err(error) = finish(handle).await else {
        panic!("the deadline must fire");
    };
    assert!(matches!(error, Error::Unauthorized { .. }), "{error:?}");
}

/// A redeem whose first call signals `started` and then stays pending
/// until the test sends its result on the returned sender; later calls
/// redeem the code to itself. Every code it was given is recorded, in order.
#[allow(clippy::type_complexity)]
fn held_first_redeem(
    redeemed: Arc<Mutex<Vec<String>>>,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<Result<String, ExchangeError>>,
    impl FnMut(
            String,
        )
            -> std::pin::Pin<Box<dyn Future<Output = Result<String, ExchangeError>> + Send>>
        + Send
        + 'static,
) {
    let (started_tx, started) = tokio::sync::oneshot::channel();
    let mut started_tx = Some(started_tx);
    let (release, held) = tokio::sync::oneshot::channel();
    let mut held = Some(held);
    let redeem = move |code: String| {
        redeemed.lock().unwrap().push(code.clone());
        if let Some(started_tx) = started_tx.take() {
            let _ = started_tx.send(());
        }
        let held = held.take();
        Box::pin(async move {
            match held {
                Some(held) => held.await.expect("the test releases the held exchange"),
                None => Ok(code),
            }
        }) as std::pin::Pin<Box<dyn Future<Output = _> + Send>>
    };
    (started, release, redeem)
}

/// The listener keeps serving while a pasted code is being redeemed: the
/// browser that arrives meanwhile is answered at once, and when the pasted
/// code then fails with `invalid_grant`, the callback completes the login.
#[tokio::test]
async fn a_callback_during_a_pasted_exchange_is_answered_and_wins() {
    let attempt = attempt().await;
    let addr = attempt.addr.clone();
    let redeemed = Arc::new(Mutex::new(Vec::new()));
    let (started, release, redeem) = held_first_redeem(redeemed.clone());
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (handle, _) = spawn_wait_with(attempt, Some(rx), Duration::from_secs(30), redeem);

    let wrong = code();
    tx.send(format!("{wrong}\n")).unwrap();
    tokio::time::timeout(Duration::from_secs(5), started)
        .await
        .expect("the pasted code must reach redeem")
        .unwrap();

    // The browser is answered while the exchange is still pending.
    let mut browser = TcpStream::connect(&addr).await.unwrap();
    browser
        .write_all(
            format!(
                "GET /callback?code=from-browser&state={STATE} HTTP/1.1\r\nHost: {addr}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut reply = String::new();
    tokio::time::timeout(Duration::from_secs(5), browser.read_to_string(&mut reply))
        .await
        .expect("the browser must be answered during the exchange")
        .unwrap();
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");

    release
        .send(Err(ExchangeError::InvalidGrant("unknown code".to_string())))
        .unwrap();
    assert_eq!(finish(handle).await.unwrap(), "from-browser");
    assert!(
        *redeemed.lock().unwrap() == vec![wrong, "from-browser".to_string()],
        "the pasted code is redeemed first, then the callback's"
    );
}

/// The deadline tests below drive [`decide`] directly on a paused clock:
/// callbacks are published by hand, stamped with an explicit arrival time,
/// and the clock moves only when the test advances it.
struct Decision {
    handle: WaitHandle,
    callbacks: tokio::sync::mpsc::Sender<callback::Received>,
    paste: tokio::sync::mpsc::UnboundedSender<String>,
    deadline_at: tokio::time::Instant,
}

const PAUSED_DEADLINE: Duration = Duration::from_secs(60);

fn spawn_decide<Fut>(redeem: impl FnMut(String) -> Fut + Send + 'static) -> Decision
where
    Fut: Future<Output = Result<String, ExchangeError>> + Send + 'static,
{
    let (callbacks_tx, callbacks) = tokio::sync::mpsc::channel(1);
    let (paste_tx, paste) = tokio::sync::mpsc::unbounded_channel();
    let deadline_at = tokio::time::Instant::now() + PAUSED_DEADLINE;
    let handle = tokio::spawn(async move {
        decide(
            Sources {
                callbacks,
                paste: Some(paste),
                browser: None,
                redirect_uri: "http://127.0.0.1:1/callback",
                expected_state: STATE,
                deadline_at,
            },
            |_| {},
            redeem,
        )
        .await
    });
    Decision {
        handle,
        callbacks: callbacks_tx,
        paste: paste_tx,
        deadline_at,
    }
}

/// Publish a code from the listener, received `at`, already answered.
fn publish(callbacks: &tokio::sync::mpsc::Sender<callback::Received>, at: tokio::time::Instant) {
    let (answered_tx, answered) = tokio::sync::oneshot::channel();
    answered_tx.send(()).unwrap();
    callbacks
        .try_send(callback::Received {
            at,
            auth: PastedAuth::Code("from-browser".to_string()),
            answered,
        })
        .unwrap();
}

/// A callback received before the deadline, while a pasted code's exchange
/// is in flight, is redeemed once that exchange fails with `invalid_grant`
/// — even though the deadline has passed by then.
#[tokio::test(start_paused = true)]
async fn a_callback_during_a_pasted_exchange_is_kept_past_the_deadline() {
    let redeemed = Arc::new(Mutex::new(Vec::new()));
    let (started, release, redeem) = held_first_redeem(redeemed.clone());
    let decision = spawn_decide(redeem);

    let wrong = code();
    decision.paste.send(format!("{wrong}\n")).unwrap();
    started.await.expect("the pasted code must reach redeem");
    publish(&decision.callbacks, tokio::time::Instant::now());
    tokio::time::advance(2 * PAUSED_DEADLINE).await;
    assert!(tokio::time::Instant::now() > decision.deadline_at);
    release
        .send(Err(ExchangeError::InvalidGrant("unknown code".to_string())))
        .unwrap();

    assert_eq!(decision.handle.await.unwrap().unwrap(), "from-browser");
    assert!(
        *redeemed.lock().unwrap() == vec![wrong, "from-browser".to_string()],
        "the pasted code is redeemed first, then the callback's"
    );
}

/// No exchange starts after the deadline: a paste read once an exchange
/// has ended past the deadline is not redeemed, and the login times out.
#[tokio::test(start_paused = true)]
async fn no_exchange_starts_after_the_deadline() {
    let redeemed = Arc::new(Mutex::new(Vec::new()));
    let (started, release, redeem) = held_first_redeem(redeemed.clone());
    let decision = spawn_decide(redeem);

    let first = code();
    decision.paste.send(format!("{first}\n")).unwrap();
    started.await.expect("the pasted code must reach redeem");
    tokio::time::advance(2 * PAUSED_DEADLINE).await;
    decision.paste.send(format!("{}\n", code())).unwrap();
    release
        .send(Err(ExchangeError::InvalidGrant("unknown code".to_string())))
        .unwrap();

    let Err(error) = decision.handle.await.unwrap() else {
        panic!("the deadline has passed");
    };
    assert!(error.to_string().contains("timed out"), "{error}");
    assert!(
        *redeemed.lock().unwrap() == vec![first],
        "only the first pasted code is redeemed: no second exchange"
    );
}

/// A callback the listener received at or after the deadline starts no
/// exchange, even when it is taken before the deadline branch fires.
#[tokio::test(start_paused = true)]
async fn a_callback_received_after_the_deadline_starts_nothing() {
    let redeemed = Arc::new(Mutex::new(Vec::new()));
    let decision = spawn_decide(fake_redeem(vec![], None, redeemed.clone()));

    publish(&decision.callbacks, decision.deadline_at);
    let Err(error) = decision.handle.await.unwrap() else {
        panic!("received too late");
    };
    assert!(error.to_string().contains("timed out"), "{error}");
    assert!(redeemed.lock().unwrap().is_empty(), "no exchange");
}

/// At the deadline a connection task can queue an on-time callback after
/// the callback branch found the queue empty, in the same poll that the
/// deadline branch wins. `decide`'s biased `select!` takes anything queued
/// before that poll, so the interleaving cannot be forced through it; the
/// check that closes it is tested directly instead: a callback received
/// before the deadline is taken, one received at the deadline is not.
#[tokio::test(start_paused = true)]
async fn a_callback_queued_on_time_is_still_taken_at_the_deadline() {
    let deadline_at = tokio::time::Instant::now() + PAUSED_DEADLINE;
    let (tx, mut callbacks) = tokio::sync::mpsc::channel(1);
    assert!(
        queued_on_time(&mut callbacks, deadline_at).is_none(),
        "empty"
    );

    publish(&tx, deadline_at - Duration::from_millis(1));
    tokio::time::advance(PAUSED_DEADLINE).await;
    let received = queued_on_time(&mut callbacks, deadline_at).expect("received on time");
    assert!(matches!(received.auth, PastedAuth::Code(ref code) if code == "from-browser"));

    publish(&tx, deadline_at);
    assert!(
        queued_on_time(&mut callbacks, deadline_at).is_none(),
        "received at the deadline"
    );
}

/// A read error ends the paste source like EOF: with `SIGTTIN` blocked, a
/// read from the background fails with `EIO`, and the login keeps waiting
/// on the listener instead of failing or stopping.
#[cfg(unix)]
#[test]
fn a_read_error_ends_the_paste_source_like_eof() {
    struct LineThenEio(bool);
    impl std::io::Read for LineThenEio {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if std::mem::replace(&mut self.0, true) {
                return Err(std::io::Error::from_raw_os_error(libc::EIO));
            }
            let line = b"first\n";
            buf[..line.len()].copy_from_slice(line);
            Ok(line.len())
        }
    }

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    forward_lines(std::io::BufReader::new(LineThenEio(false)), || true, &tx);
    drop(tx);
    assert_eq!(rx.try_recv().unwrap(), "first\n");
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
    ));
}

/// The paste source ends as soon as the process leaves the foreground.
#[test]
fn lines_are_forwarded_only_in_the_foreground() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    forward_lines(&b"never read\n"[..], || false, &tx);
    drop(tx);
    assert!(rx.try_recv().is_err());
}

/// On non-macOS Unix a browser is opened by itself only in a graphical
/// session.
#[test]
fn the_browser_opens_by_itself_only_in_a_graphical_session() {
    use std::ffi::OsStr;
    let graphical = |display: Option<&str>, wayland: Option<&str>| {
        graphical_session(display.map(OsStr::new), wayland.map(OsStr::new))
    };
    assert!(graphical(Some(":0"), None), "X11");
    assert!(graphical(None, Some("wayland-0")), "Wayland");
    assert!(graphical(Some(":0"), Some("wayland-0")));
    assert!(graphical(Some(""), Some("wayland-0")), "one is enough");
    assert!(!graphical(None, None), "headless");
    assert!(!graphical(Some(""), Some("")), "empty means unset");
}

/// The opener runs `xdg-open <url>`, the URL as its only argument.
#[cfg(unix)]
#[test]
fn the_opener_runs_xdg_open_with_the_url() {
    let url = "http://127.0.0.1:7700/authorize?a=1&b=2";
    let command = xdg_open_command(url);
    assert_eq!(command.get_program(), "xdg-open");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        vec![std::ffi::OsStr::new(url)]
    );
}

/// The opener's process starts with null standard streams, leading a new
/// session without a controlling terminal, so it cannot reach this terminal
/// through inherited streams or `/dev/tty`.
#[cfg(unix)]
#[test]
fn the_opener_runs_off_the_terminal_in_its_own_session() {
    let mut command = std::process::Command::new("/bin/sh");
    command.args([
        "-c",
        r#"
        [ -t 0 ] || [ -t 1 ] || [ -t 2 ] && exit 1
        read -r line && exit 2
        ( exec </dev/tty ) 2>/dev/null && exit 3
        sleep 1
        "#,
    ]);
    detach_from_terminal(&mut command);
    let mut child = command.spawn().expect("/bin/sh must start");
    let pid = libc::pid_t::try_from(child.id()).unwrap();
    // SAFETY: `getsid` only reads the session id of a process; the child
    // is not reaped yet, so `pid` still names it.
    let sid = unsafe { libc::getsid(pid) };
    let status = child.wait().unwrap();
    assert!(
        status.success(),
        "stdin must be at EOF and /dev/tty unopenable: {status}"
    );
    assert_eq!(sid, pid, "the opener must lead a session of its own");
}

/// A failed opener — one that cannot be started, or exits non-zero — is
/// reported as a failure, which the flow turns into the "open the URL
/// yourself" message.
#[cfg(unix)]
#[test]
fn a_failed_opener_is_reported() {
    let ok = |program: &str| {
        let mut command = std::process::Command::new(program);
        detach_from_terminal(&mut command);
        run_opener(command)
    };
    assert!(ok("true"));
    assert!(!ok("false"), "a non-zero exit");
    assert!(!ok("/nonexistent/xdg-open"), "cannot be started");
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
    // The opener stays gated until the login has finished; the bounded wait
    // keeps a regression from parking the thread forever.
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let (returned, opener_returned) = std::sync::mpsc::channel::<()>();
    let opener = move |url: &str| -> bool {
        submit_consent(url);
        let _ = gate.recv_timeout(Duration::from_secs(30));
        let _ = returned.send(());
        true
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
    assert!(
        opener_returned.try_recv().is_err(),
        "the login must finish while the opener is still gated"
    );
    release.send(()).unwrap();
    opener_returned
        .recv_timeout(Duration::from_secs(5))
        .expect("the opener thread ends once released");
}

/// `/token` answers an unknown code with `400 invalid_grant`, which the
/// exchange reports as such — the one failure a pasted code may retry.
#[tokio::test]
async fn an_unknown_code_is_an_invalid_grant() {
    let (_dir, _state, base_url) = spawn_test_daemon().await;
    let (verifier, _) = localdb_core::auth::generate_pkce_pair();
    let deadline_at = tokio::time::Instant::now() + Duration::from_secs(30);
    let result = exchange_code_for_tokens(
        &base_url,
        &code(),
        "http://127.0.0.1:1/callback",
        &verifier,
        deadline_at,
    )
    .await;
    assert!(
        matches!(result, Err(ExchangeError::InvalidGrant(_))),
        "an unknown code must be rejected as invalid_grant"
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
    assert!(
        entry.access_token.as_deref() == Some(bearer.as_str()),
        "the persisted access token is the login's bearer"
    );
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
    assert!(
        !pairs.contains_key("setup_code"),
        "the setup code must not travel in the authorize URL"
    );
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
