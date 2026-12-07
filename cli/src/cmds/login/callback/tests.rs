use super::*;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

async fn bound_listener() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, format!("127.0.0.1:{}", addr.port()))
}

fn redirect_for(addr: &str) -> String {
    format!("http://{addr}/callback")
}

/// `deadline` from now.
fn in_(deadline: std::time::Duration) -> tokio::time::Instant {
    tokio::time::Instant::now() + deadline
}

/// Serve callbacks until the first valid result or `deadline_at`: a code
/// is `Ok`, a denial or the deadline an `Unauthorized` error. Serving
/// continues until that result's browser answer has been written, so a
/// test reading the full response never sees it cut short.
async fn wait_for_callback(
    listener: TcpListener,
    redirect_uri: &str,
    expected_state: &str,
    deadline_at: tokio::time::Instant,
) -> Result<String, Error> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let serve = serve_callbacks(listener, redirect_uri, expected_state, tx);
    tokio::pin!(serve);
    let Received { auth, answered, .. } = tokio::select! {
        failed = &mut serve => return Err(failed),
        Some(received) = rx.recv() => received,
        () = tokio::time::sleep_until(deadline_at) => return Err(Error::Unauthorized {
            message: "timed out".to_string(),
        }),
    };
    tokio::select! {
        failed = &mut serve => return Err(failed),
        _ = answered => {}
    }
    match auth {
        PastedAuth::Code(code) => Ok(code),
        denied => Err(Error::Unauthorized {
            message: denied.to_string(),
        }),
    }
}

/// A well-formed callback request for `target`, as a browser sends it.
fn request(addr: &str, target: &str) -> Vec<u8> {
    format!("GET {target} HTTP/1.1\r\nHost: {addr}\r\nAccept: text/html\r\n\r\n").into_bytes()
}

/// A connection that never sends anything must not hang the whole exchange
/// forever — the overall deadline still has to fire.
#[tokio::test]
async fn connect_and_send_nothing_times_out_on_the_overall_deadline() {
    let (listener, addr) = bound_listener().await;
    let _silent_client = TcpStream::connect(&addr).await.unwrap();

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        wait_for_callback(
            listener,
            &redirect_for(&addr),
            "expected-state",
            in_(std::time::Duration::from_millis(100)),
        ),
    )
    .await
    .expect("wait_for_callback must return once its own deadline passes, not hang");

    assert!(
        result.is_err(),
        "a silent connection must not succeed the login"
    );
}

/// Nothing connecting at all must also time out via the overall deadline,
/// not the per-`accept()` call alone.
#[tokio::test]
async fn no_connection_at_all_times_out() {
    let (listener, addr) = bound_listener().await;

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        wait_for_callback(
            listener,
            &redirect_for(&addr),
            "expected-state",
            in_(std::time::Duration::from_millis(100)),
        ),
    )
    .await
    .expect("wait_for_callback must return once its own deadline passes");

    assert!(result.is_err());
}

/// A bogus first connection (wrong `state`) must not decide the outcome —
/// the listener keeps accepting and a subsequent, correct callback still
/// succeeds.
#[tokio::test]
async fn a_bogus_first_connection_does_not_prevent_the_real_callback_from_succeeding() {
    let (listener, addr) = bound_listener().await;

    let redirect_uri = redirect_for(&addr);
    let waiter = tokio::spawn(async move {
        wait_for_callback(
            listener,
            &redirect_uri,
            "expected-state",
            in_(std::time::Duration::from_secs(5)),
        )
        .await
    });

    let mut bogus = TcpStream::connect(&addr).await.unwrap();
    bogus
        .write_all(request(&addr, "/callback?code=wrong&state=not-the-state").as_slice())
        .await
        .unwrap();
    drop(bogus);

    // Give the listener a moment to process (and discard) the bogus
    // connection before sending the real one.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let mut real = TcpStream::connect(&addr).await.unwrap();
    real.write_all(request(&addr, "/callback?code=the-real-code&state=expected-state").as_slice())
        .await
        .unwrap();

    let result = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
        .await
        .expect("wait_for_callback must return promptly once the real callback arrives")
        .expect("task must not panic");

    assert_eq!(result.unwrap(), "the-real-code");
}

/// A first connection that connects and then sends nothing at all must not
/// block a later, real callback: each connection gets its own short read
/// deadline and is handled concurrently with accepting further
/// connections, so the valid callback completes promptly — well before the
/// (deliberately long) overall deadline — instead of waiting out the first
/// connection's silence.
#[tokio::test]
async fn a_silent_first_connection_does_not_block_a_later_real_callback() {
    let (listener, addr) = bound_listener().await;

    let redirect_uri = redirect_for(&addr);
    let waiter = tokio::spawn(async move {
        wait_for_callback(
            listener,
            &redirect_uri,
            "expected-state",
            in_(std::time::Duration::from_secs(30)),
        )
        .await
    });

    let silent = TcpStream::connect(&addr).await.unwrap();

    let mut real = TcpStream::connect(&addr).await.unwrap();
    real.write_all(request(&addr, "/callback?code=good&state=expected-state").as_slice())
        .await
        .unwrap();

    let result = tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
        .await
        .expect(
            "a silent connection must not block the real callback from completing \
             well short of the 30s overall deadline",
        )
        .expect("task must not panic");

    assert_eq!(result.unwrap(), "good");
    drop(silent);
}

/// An oversized request line (no terminator within the byte cap) must be
/// discarded rather than buffered without limit — and must not abort the
/// whole exchange, so a later well-formed callback can still succeed.
#[tokio::test]
async fn an_oversized_request_line_is_discarded_and_listening_continues() {
    let (listener, addr) = bound_listener().await;

    let redirect_uri = redirect_for(&addr);
    let waiter = tokio::spawn(async move {
        wait_for_callback(
            listener,
            &redirect_uri,
            "expected-state",
            in_(std::time::Duration::from_secs(5)),
        )
        .await
    });

    let mut oversized = TcpStream::connect(&addr).await.unwrap();
    let junk = vec![b'a'; MAX_REQUEST_LINE_BYTES * 2];
    // No trailing newline: this line alone must trip the size cap.
    let _ = oversized.write_all(&junk).await;
    drop(oversized);

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let mut real = TcpStream::connect(&addr).await.unwrap();
    real.write_all(request(&addr, "/callback?code=good&state=expected-state").as_slice())
        .await
        .unwrap();

    let result = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
        .await
        .expect("an oversized connection must not stall the exchange")
        .expect("task must not panic");

    assert_eq!(result.unwrap(), "good");
}

/// A callback that *does* carry the expected `state` but reports `error`
/// (e.g. the user denied consent) is terminal — it must fail immediately
/// rather than be discarded as a non-matching connection.
#[tokio::test]
async fn a_matching_callback_reporting_error_fails_immediately() {
    let (listener, addr) = bound_listener().await;

    let redirect_uri = redirect_for(&addr);
    let waiter = tokio::spawn(async move {
        wait_for_callback(
            listener,
            &redirect_uri,
            "expected-state",
            in_(std::time::Duration::from_secs(5)),
        )
        .await
    });

    let mut denied = TcpStream::connect(&addr).await.unwrap();
    denied
        .write_all(request(&addr, "/callback?error=access_denied&state=expected-state").as_slice())
        .await
        .unwrap();

    let result = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
        .await
        .expect("a denied, matching callback must fail promptly, not wait out the deadline")
        .expect("task must not panic");

    let Err(error) = result else {
        panic!("a denied callback must be an error");
    };
    assert!(error.to_string().contains("access_denied"), "{error}");
}

/// A request for another path (a browser's `/favicon.ico`, say) carrying a
/// valid-looking query is not the callback: it is discarded, answered with
/// a 400, and the real callback still wins.
#[tokio::test]
async fn a_request_for_another_path_is_discarded() {
    let (listener, addr) = bound_listener().await;
    let redirect_uri = redirect_for(&addr);
    let waiter = tokio::spawn(async move {
        wait_for_callback(
            listener,
            &redirect_uri,
            "expected-state",
            in_(std::time::Duration::from_secs(5)),
        )
        .await
    });

    let mut stray = TcpStream::connect(&addr).await.unwrap();
    stray
        .write_all(request(&addr, "/favicon.ico?code=stray&state=expected-state").as_slice())
        .await
        .unwrap();
    let mut reply = String::new();
    stray.read_to_string(&mut reply).await.unwrap();
    assert!(reply.starts_with("HTTP/1.1 400"), "{reply}");

    let mut real = TcpStream::connect(&addr).await.unwrap();
    real.write_all(request(&addr, "/callback?code=good&state=expected-state").as_slice())
        .await
        .unwrap();
    let mut reply = String::new();
    real.read_to_string(&mut reply).await.unwrap();
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");

    let result = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
        .await
        .expect("the real callback must win promptly")
        .expect("task must not panic");
    assert_eq!(result.unwrap(), "good");
}

/// A callback with the expected `state` but two `code` parameters fails the
/// shared validation and is discarded rather than picking one.
#[tokio::test]
async fn a_callback_with_duplicate_codes_is_discarded() {
    let (listener, addr) = bound_listener().await;
    let redirect_uri = redirect_for(&addr);
    let waiter = tokio::spawn(async move {
        wait_for_callback(
            listener,
            &redirect_uri,
            "expected-state",
            in_(std::time::Duration::from_millis(300)),
        )
        .await
    });

    let mut dup = TcpStream::connect(&addr).await.unwrap();
    dup.write_all(request(&addr, "/callback?code=a&code=b&state=expected-state").as_slice())
        .await
        .unwrap();

    let result = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
        .await
        .expect("the overall deadline must still fire")
        .expect("task must not panic");
    assert!(result.is_err(), "a duplicate-code callback must not win");
}

/// Send `raw` on a fresh connection, close the sending half, and return the
/// listener's reply.
async fn exchange(addr: &str, raw: &[u8]) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(raw).await.unwrap();
    stream.shutdown().await.unwrap();
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply).await;
    reply
}

/// Only `GET <origin-form target> HTTP/1.x` with a complete header block and
/// the listener's own `Host` is a callback. Everything else carrying an
/// otherwise valid code and state is answered 400 and never wins; the real
/// callback after them still does.
#[tokio::test]
async fn malformed_requests_get_400_and_the_listener_keeps_going() {
    let (listener, addr) = bound_listener().await;
    let redirect_uri = redirect_for(&addr);
    let waiter = tokio::spawn(async move {
        wait_for_callback(
            listener,
            &redirect_uri,
            "expected-state",
            in_(std::time::Duration::from_secs(10)),
        )
        .await
    });

    let q = "code=bad&state=expected-state";
    let port = addr.rsplit(':').next().unwrap().to_string();
    let cases: Vec<(&str, String)> = vec![
        (
            "POST method",
            format!("POST /callback?{q} HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
        ),
        (
            "lowercase method",
            format!("get /callback?{q} HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
        ),
        (
            "HTTP/2.0 version",
            format!("GET /callback?{q} HTTP/2.0\r\nHost: {addr}\r\n\r\n"),
        ),
        (
            "no version",
            format!("GET /callback?{q}\r\nHost: {addr}\r\n\r\n"),
        ),
        (
            "extra request-line word",
            format!("GET /callback?{q} HTTP/1.1 x\r\nHost: {addr}\r\n\r\n"),
        ),
        (
            "absolute-form target",
            format!("GET http://{addr}/callback?{q} HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
        ),
        (
            "query-only target",
            format!("GET ?{q} HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
        ),
        (
            "network-path target",
            format!("GET //{addr}/callback?{q} HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
        ),
        (
            "dot-segment path",
            format!("GET /./callback?{q} HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
        ),
        (
            "percent-encoded path",
            format!("GET /%63allback?{q} HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
        ),
        (
            "missing Host on HTTP/1.1",
            format!("GET /callback?{q} HTTP/1.1\r\n\r\n"),
        ),
        (
            "foreign Host",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: evil.example:{port}\r\n\r\n"),
        ),
        (
            "localhost Host",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        ),
        (
            "duplicate Host",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: {addr}\r\nHost: {addr}\r\n\r\n"),
        ),
        (
            "fragment in the target",
            format!("GET /callback?{q}#frag HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
        ),
        (
            "raw tab in the target query",
            format!(
                "GET /callback?code=b\tad&state=expected-state HTTP/1.1\r\nHost: {addr}\r\n\r\n"
            ),
        ),
        (
            "raw tab in the target path",
            format!("GET /call\tback?{q} HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
        ),
        (
            "other C0 byte in the target",
            format!(
                "GET /callback?code=b\x01ad&state=expected-state HTTP/1.1\r\nHost: {addr}\r\n\r\n"
            ),
        ),
        (
            "DEL in the target",
            format!(
                "GET /callback?code=b\x7fad&state=expected-state HTTP/1.1\r\nHost: {addr}\r\n\r\n"
            ),
        ),
        (
            "raw space in the target",
            format!(
                "GET /callback?code=b ad&state=expected-state HTTP/1.1\r\nHost: {addr}\r\n\r\n"
            ),
        ),
        (
            "header name with a separator",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: {addr}\r\nBad(Name): x\r\n\r\n"),
        ),
        (
            "header name with a space",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: {addr}\r\nBad Name: x\r\n\r\n"),
        ),
        (
            "folded header line",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: {addr}\r\n folded: x\r\n\r\n"),
        ),
        (
            "Host with a trailing dot",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: 127.0.0.1.:{port}\r\n\r\n"),
        ),
        (
            "malformed header line",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: {addr}\r\nno colon here\r\n\r\n"),
        ),
        (
            "headers cut off by EOF",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: {addr}\r\n"),
        ),
        (
            "request line cut off by EOF",
            format!("GET /callback?{q} HTTP/1.1"),
        ),
        (
            "NUL in a header value",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: {addr}\r\nX-A: a\0b\r\n\r\n"),
        ),
        (
            "CR inside a header value",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: {addr}\r\nX-A: a\rb\r\n\r\n"),
        ),
        (
            "other C0 byte in a header value",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: {addr}\r\nX-A: a\x01b\r\n\r\n"),
        ),
        (
            "DEL in a header value",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: {addr}\r\nX-A: a\x7fb\r\n\r\n"),
        ),
        (
            "form feed around Host",
            format!("GET /callback?{q} HTTP/1.1\r\nHost:\x0c{addr}\r\n\r\n"),
        ),
        (
            "vertical tab around Host",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: {addr}\x0b\r\n\r\n"),
        ),
        (
            "CR before the line's CRLF",
            format!("GET /callback?{q} HTTP/1.1\r\nHost: {addr}\r\r\n\r\n"),
        ),
    ];
    for (name, raw) in &cases {
        let reply = exchange(&addr, raw.as_bytes()).await;
        assert!(reply.starts_with("HTTP/1.1 400"), "{name}: {reply:?}");
    }
    let mut non_utf8_name = format!("GET /callback?{q} HTTP/1.1\r\nHost: {addr}\r\nX").into_bytes();
    non_utf8_name.extend_from_slice(b"\xff: x\r\n\r\n");
    let reply = exchange(&addr, &non_utf8_name).await;
    assert!(
        reply.starts_with("HTTP/1.1 400"),
        "non-UTF-8 header name: {reply:?}"
    );

    let reply = exchange(
        &addr,
        &request(&addr, "/callback?code=good&state=expected-state"),
    )
    .await;
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
        .await
        .expect("the real callback must win promptly")
        .expect("task must not panic");
    assert_eq!(result.unwrap(), "good");
}

/// HTTP/1.0 does not require `Host`: a request without one is accepted, as
/// is a bare-LF line ending.
#[tokio::test]
async fn an_http_1_0_request_without_host_is_accepted() {
    let (listener, addr) = bound_listener().await;
    let redirect_uri = redirect_for(&addr);
    let waiter = tokio::spawn(async move {
        wait_for_callback(
            listener,
            &redirect_uri,
            "expected-state",
            in_(std::time::Duration::from_secs(5)),
        )
        .await
    });

    let reply = exchange(
        &addr,
        b"GET /callback?code=old&state=expected-state HTTP/1.0\nAccept: */*\n\n",
    )
    .await;
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
        .await
        .expect("must win promptly")
        .expect("task must not panic");
    assert_eq!(result.unwrap(), "old");
}

/// Header values other than `Host` are never decoded: a byte that is not
/// UTF-8 in an unrelated header (legal `obs-text`) does not spoil a valid
/// callback, and neither do spaces and tabs around `Host` or inside a value.
#[tokio::test]
async fn a_non_utf8_byte_in_an_unrelated_header_is_accepted() {
    let (listener, addr) = bound_listener().await;
    let redirect_uri = redirect_for(&addr);
    let waiter = tokio::spawn(async move {
        wait_for_callback(
            listener,
            &redirect_uri,
            "expected-state",
            in_(std::time::Duration::from_secs(5)),
        )
        .await
    });

    let mut raw = format!(
        "GET /callback?code=latin1&state=expected-state HTTP/1.1\r\nHost:\t {addr} \t\r\n\
         X-Name: caf"
    )
    .into_bytes();
    raw.extend_from_slice(b"\xe9 \xff\r\nAccept:\t*/*;\tq=1\r\n\r\n");
    let reply = exchange(&addr, &raw).await;
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
        .await
        .expect("must win promptly")
        .expect("task must not panic");
    assert_eq!(result.unwrap(), "latin1");
}

/// The listener keeps serving after a valid callback: a later valid one is
/// answered `200` too, but only the first is published — stamped with when
/// it was validated — and the rest are discarded.
#[tokio::test]
async fn only_the_first_valid_callback_is_published() {
    let (listener, addr) = bound_listener().await;
    let redirect_uri = redirect_for(&addr);
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let serve = tokio::spawn(async move {
        serve_callbacks(listener, &redirect_uri, "expected-state", tx).await
    });

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let before = tokio::time::Instant::now();
        let mut answered_at = None;
        for code in ["first", "second"] {
            let reply = exchange(
                &addr,
                &request(
                    &addr,
                    &format!("/callback?code={code}&state=expected-state"),
                ),
            )
            .await;
            assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
            answered_at.get_or_insert_with(tokio::time::Instant::now);
        }
        // Each result is offered before its answer is written, so both
        // offers have been made by now.
        let received = rx.try_recv().expect("the first callback is published");
        assert!(received.at >= before && received.at <= answered_at.unwrap());
        assert!(
            matches!(received.auth, PastedAuth::Code(ref c) if c == "first"),
            "the first callback must publish the first code"
        );
        assert!(
            matches!(
                rx.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "a later callback must be discarded"
        );
    })
    .await
    .expect("the callbacks must be answered promptly");
    serve.abort();
}

/// A published callback's answer is complete once `answered` resolves:
/// dropping the listener after that does not cut the browser off.
#[tokio::test]
async fn the_answer_is_written_before_answered_resolves() {
    let (listener, addr) = bound_listener().await;
    let redirect_uri = redirect_for(&addr);
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let serve = tokio::spawn(async move {
        serve_callbacks(listener, &redirect_uri, "expected-state", tx).await
    });

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut browser = TcpStream::connect(&addr).await.unwrap();
        browser
            .write_all(&request(&addr, "/callback?code=c&state=expected-state"))
            .await
            .unwrap();
        let received = rx.recv().await.expect("the callback is published");
        let _ = received.answered.await;
        serve.abort();
        let _ = serve.await;

        let mut reply = String::new();
        browser.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert!(
            reply.ends_with("</html>"),
            "the whole answer arrives: {reply}"
        );
    })
    .await
    .expect("the callback must be answered promptly");
}
