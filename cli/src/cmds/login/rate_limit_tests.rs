//! Table-driven unit tests for `next_poll_step` and `retry_after_duration`
//! — the pure decision logic `poll_until_decided` uses to handle a `429`
//! while polling for invite approval. These run with no socket and no
//! clock, so they are deterministic regardless of machine load or how busy
//! the test binary's runtime is. The `/token` retry tests at the end are
//! the exception: they drive `flow::exchange_code_for_tokens` (and one full
//! `perform_login`) against a stand-in `/token` on a loopback socket.

use super::*;
use axum::response::IntoResponse;
use flow::{exchange_code_for_tokens, perform_login, ExchangeError};
use std::sync::{Arc, Mutex};

#[test]
fn retry_after_duration_parses_a_plain_integer_header() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::RETRY_AFTER,
        reqwest::header::HeaderValue::from_static("7"),
    );
    assert_eq!(
        retry_after_duration(&headers),
        Some(std::time::Duration::from_secs(7))
    );
}

#[test]
fn retry_after_duration_is_none_without_the_header() {
    let headers = reqwest::header::HeaderMap::new();
    assert_eq!(retry_after_duration(&headers), None);
}

#[test]
fn retry_after_duration_is_none_for_an_unparsable_value() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::RETRY_AFTER,
        reqwest::header::HeaderValue::from_static("soon"),
    );
    assert_eq!(retry_after_duration(&headers), None);
}

fn headers_with_retry_after(value: &str) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::RETRY_AFTER,
        reqwest::header::HeaderValue::from_str(value).unwrap(),
    );
    headers
}

#[test]
fn a_future_http_date_retry_after_is_parsed_then_clamped() {
    let when = std::time::SystemTime::now() + std::time::Duration::from_secs(30 * 60);
    let headers = headers_with_retry_after(&httpdate::fmt_http_date(when));
    let parsed = retry_after_duration(&headers);
    assert!(
        parsed.is_some_and(|d| d > std::time::Duration::ZERO),
        "an HTTP-date Retry-After in the future must parse to a positive wait"
    );
    assert_eq!(
        rate_limit_wait(parsed, RATE_LIMIT_RETRY_FLOOR),
        MAX_RATE_LIMIT_WAIT,
        "a far-future HTTP-date must still be clamped to the maximum wait"
    );
}

#[test]
fn a_near_future_http_date_retry_after_is_honoured_within_the_clamp() {
    let when = std::time::SystemTime::now() + std::time::Duration::from_secs(20);
    let headers = headers_with_retry_after(&httpdate::fmt_http_date(when));
    let wait = rate_limit_wait(retry_after_duration(&headers), RATE_LIMIT_RETRY_FLOOR);
    // HTTP-dates have one-second resolution and the clock moves between
    // formatting and parsing, so allow a little slack below 20 s.
    assert!(
        wait > std::time::Duration::from_secs(15) && wait <= std::time::Duration::from_secs(20),
        "a 20 s HTTP-date Retry-After must yield a wait of about 20 s, got {wait:?}"
    );
}

#[test]
fn a_past_http_date_retry_after_falls_to_the_floor() {
    let headers = headers_with_retry_after("Wed, 21 Oct 2015 07:28:00 GMT");
    let parsed = retry_after_duration(&headers);
    assert_eq!(parsed, Some(std::time::Duration::ZERO));
    assert_eq!(
        rate_limit_wait(parsed, RATE_LIMIT_RETRY_FLOOR),
        RATE_LIMIT_RETRY_FLOOR
    );
}

#[test]
fn a_huge_retry_after_is_clamped_to_the_maximum_wait() {
    let poll_interval = std::time::Duration::from_millis(100);
    let step = next_poll_step(
        reqwest::StatusCode::TOO_MANY_REQUESTS,
        Some(std::time::Duration::from_secs(315_360_000)),
        poll_interval,
        0,
    );
    assert_eq!(
        step,
        PollStep::WaitAndRetry {
            wait: MAX_RATE_LIMIT_WAIT,
            new_count: 1,
        },
        "a Retry-After far beyond MAX_RATE_LIMIT_WAIT must be clamped down to it, not honored"
    );
}

#[test]
fn a_zero_retry_after_is_raised_to_the_poll_interval() {
    let poll_interval = std::time::Duration::from_millis(100);
    let step = next_poll_step(
        reqwest::StatusCode::TOO_MANY_REQUESTS,
        Some(std::time::Duration::ZERO),
        poll_interval,
        0,
    );
    assert_eq!(
        step,
        PollStep::WaitAndRetry {
            wait: poll_interval,
            new_count: 1,
        },
        "Retry-After: 0 must be clamped up to the poll interval, not hot-loop"
    );
}

#[test]
fn a_missing_retry_after_falls_back_to_the_poll_interval() {
    let poll_interval = std::time::Duration::from_millis(100);
    let step = next_poll_step(
        reqwest::StatusCode::TOO_MANY_REQUESTS,
        None,
        poll_interval,
        0,
    );
    assert_eq!(
        step,
        PollStep::WaitAndRetry {
            wait: poll_interval,
            new_count: 1,
        },
        "a missing Retry-After must fall back to the poll interval"
    );
}

#[test]
fn an_unparsable_retry_after_falls_back_to_the_poll_interval() {
    // `retry_after_duration` already turns an unparsable header into `None`
    // (covered above); from `next_poll_step`'s side that is indistinguishable
    // from a missing header, so it takes the same fallback path.
    let poll_interval = std::time::Duration::from_millis(100);
    let step = next_poll_step(
        reqwest::StatusCode::TOO_MANY_REQUESTS,
        None,
        poll_interval,
        0,
    );
    assert_eq!(
        step,
        PollStep::WaitAndRetry {
            wait: poll_interval,
            new_count: 1,
        }
    );
}

#[test]
fn the_nth_consecutive_429_waits_while_below_the_threshold() {
    let poll_interval = std::time::Duration::from_millis(100);
    let step = next_poll_step(
        reqwest::StatusCode::TOO_MANY_REQUESTS,
        None,
        poll_interval,
        MAX_CONSECUTIVE_RATE_LIMITS - 2,
    );
    assert_eq!(
        step,
        PollStep::WaitAndRetry {
            wait: poll_interval,
            new_count: MAX_CONSECUTIVE_RATE_LIMITS - 1,
        },
        "the (MAX_CONSECUTIVE_RATE_LIMITS - 1)th consecutive 429 must still wait and retry"
    );
}

#[test]
fn the_max_consecutive_429_gives_up() {
    let poll_interval = std::time::Duration::from_millis(100);
    let step = next_poll_step(
        reqwest::StatusCode::TOO_MANY_REQUESTS,
        None,
        poll_interval,
        MAX_CONSECUTIVE_RATE_LIMITS - 1,
    );
    assert_eq!(
        step,
        PollStep::GiveUp,
        "the MAX_CONSECUTIVE_RATE_LIMITSth consecutive 429 must give up, not wait again"
    );
}

#[test]
fn poll_response_needs_body_skips_only_a_throttled_poll() {
    let retry_after = Some(std::time::Duration::from_secs(1));
    let cases = [
        ("429", reqwest::StatusCode::TOO_MANY_REQUESTS, None, false),
        (
            "429 with Retry-After",
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            retry_after,
            false,
        ),
        (
            "503 with Retry-After",
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            retry_after,
            false,
        ),
        (
            "503 without Retry-After",
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            None,
            true,
        ),
        ("200", reqwest::StatusCode::OK, None, true),
        ("404", reqwest::StatusCode::NOT_FOUND, None, true),
        (
            "500",
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            None,
            true,
        ),
    ];
    for (label, status, retry_after, needs_body) in cases {
        assert_eq!(
            poll_response_needs_body(status, retry_after),
            needs_body,
            "case: {label}"
        );
    }
}

/// The in-flight cap's `503` + `Retry-After` is a throttle like a `429`; a
/// bare `503` is an ordinary failure the loop surfaces.
#[test]
fn a_503_is_throttled_only_with_retry_after() {
    let poll_interval = std::time::Duration::from_millis(100);
    assert_eq!(
        next_poll_step(
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            Some(std::time::Duration::from_secs(1)),
            poll_interval,
            0,
        ),
        PollStep::WaitAndRetry {
            wait: std::time::Duration::from_secs(1),
            new_count: 1,
        }
    );
    assert_eq!(
        next_poll_step(
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            None,
            poll_interval,
            0
        ),
        PollStep::Proceed
    );
}

#[test]
fn a_non_429_response_proceeds_regardless_of_the_prior_streak() {
    let poll_interval = std::time::Duration::from_millis(100);
    for status in [
        reqwest::StatusCode::OK,
        reqwest::StatusCode::NOT_FOUND,
        reqwest::StatusCode::INTERNAL_SERVER_ERROR,
    ] {
        let step = next_poll_step(status, None, poll_interval, MAX_CONSECUTIVE_RATE_LIMITS - 1);
        assert_eq!(
            step,
            PollStep::Proceed,
            "a non-429 status ({status}) must proceed to interpret the body, even after a long \
             429 streak — the caller resets its counter on Proceed"
        );
    }
}

// -----------------------------------------------------------------------
// `poll_loop` — the loop itself, driven by a scripted response sequence and
// a recording sleeper instead of a socket and real time. These exercise
// exactly what the pure `next_poll_step` tests above cannot: that the
// consecutive-429 counter actually carries across iterations of the real
// loop, resets after a non-429 response, and that the loop asks for and
// sleeps the number of times the decision logic implies.
// -----------------------------------------------------------------------

fn ok_body(body: serde_json::Value) -> PollResponse {
    PollResponse {
        status: reqwest::StatusCode::OK,
        retry_after: None,
        body,
    }
}

fn pending_response() -> PollResponse {
    ok_body(serde_json::json!({ "state": "pending" }))
}

fn approved_response() -> PollResponse {
    ok_body(serde_json::json!({ "state": "approved", "api_key": "ldb_minted" }))
}

fn rate_limited_response(retry_after: Option<std::time::Duration>) -> PollResponse {
    PollResponse {
        status: reqwest::StatusCode::TOO_MANY_REQUESTS,
        retry_after,
        body: serde_json::Value::Null,
    }
}

/// Run `poll_loop` against a fixed, ordered script of responses (panicking
/// if it asks for more than the script provides) and a sleeper that
/// records every wait instead of actually sleeping. Returns the loop's
/// result, how many poll requests it made, and the recorded sleep
/// durations in order.
async fn run_scripted(
    poll_interval: std::time::Duration,
    script: Vec<PollResponse>,
) -> (Result<String, Error>, usize, Vec<std::time::Duration>) {
    let script = std::cell::RefCell::new(script.into_iter());
    let calls = std::cell::Cell::new(0usize);
    let waits = std::cell::RefCell::new(Vec::new());

    let result = poll_loop(
        poll_interval,
        || {
            calls.set(calls.get() + 1);
            let resp = script
                .borrow_mut()
                .next()
                .expect("poll_loop asked for more responses than the script provides");
            async move { Ok(resp) }
        },
        |wait| {
            waits.borrow_mut().push(wait);
            async move {}
        },
    )
    .await;

    (result, calls.get(), waits.into_inner())
}

#[tokio::test]
async fn nineteen_consecutive_429s_then_pending_then_one_more_429_still_succeeds() {
    // 19 consecutive 429s never reaches the give-up threshold, so the loop
    // must still be polling; the non-429 "pending" response must reset the
    // counter, so the single 429 right after it is only the "1st"
    // consecutive one, not the "20th" — proven here by the loop succeeding
    // rather than giving up.
    let poll_interval = std::time::Duration::from_millis(50);
    let mut script = Vec::new();
    for _ in 0..19 {
        script.push(rate_limited_response(None));
    }
    script.push(pending_response());
    script.push(rate_limited_response(None));
    script.push(approved_response());

    let (result, calls, waits) = run_scripted(poll_interval, script).await;

    assert_eq!(
        result.unwrap(),
        "ldb_minted",
        "the counter reset by the pending response must keep the loop from giving up"
    );
    assert_eq!(calls, 22, "19 + 1 (pending) + 1 (429) + 1 (approved)");
    // 19 waits for the first 19 429s, 1 for the pending state, 1 for the
    // 429 right after it — all sleeps are the poll interval here since no
    // response carries a `Retry-After` header.
    assert_eq!(waits.len(), 21);
    assert!(waits.iter().all(|&w| w == poll_interval));
}

/// A `503` + `Retry-After` from the in-flight cap is waited out and the
/// same poll sent again, so the request's approval is still collected.
#[tokio::test]
async fn an_in_flight_503_then_approved_succeeds() {
    let poll_interval = std::time::Duration::from_millis(50);
    let script = vec![
        PollResponse {
            status: reqwest::StatusCode::SERVICE_UNAVAILABLE,
            retry_after: Some(std::time::Duration::from_secs(1)),
            body: serde_json::Value::Null,
        },
        approved_response(),
    ];

    let (result, calls, waits) = run_scripted(poll_interval, script).await;

    assert!(
        result.is_ok_and(|key| key == "ldb_minted"),
        "the approval after the 503 must be collected"
    );
    assert_eq!(calls, 2);
    assert_eq!(waits, vec![std::time::Duration::from_secs(1)]);
}

/// The same over a real socket: the daemon's in-flight cap answers `503`
/// with `Retry-After` before the poll handler runs, and the loop keeps
/// polling the same request with the same secret until it is approved.
#[tokio::test]
async fn poll_until_decided_survives_an_in_flight_503() {
    let secrets = Arc::new(Mutex::new(Vec::new()));
    let recorded = secrets.clone();
    let app = axum::Router::new().route(
        "/v1/invites/requests/{id}/poll",
        axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
            let recorded = recorded.clone();
            async move {
                let mut seen = recorded.lock().unwrap();
                seen.push(body["secret"].as_str().unwrap_or_default().to_string());
                if seen.len() == 1 {
                    return (
                        axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        [("retry-after", "0")],
                        "too many requests in progress; retry shortly",
                    )
                        .into_response();
                }
                axum::Json(serde_json::json!({ "state": "approved", "api_key": "ldb_minted" }))
                    .into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client =
        crate::daemon_client::build_http_client(std::time::Duration::from_secs(5)).unwrap();

    let result = poll_until_decided(
        &client,
        &base_url,
        "req-1",
        "poll-secret",
        std::time::Duration::from_millis(10),
    )
    .await;

    assert!(
        result.is_ok_and(|key| key == "ldb_minted"),
        "the approval after the 503 must be collected"
    );
    let seen = secrets.lock().unwrap();
    assert_eq!(seen.len(), 2, "the throttled poll is sent again once");
    assert!(
        seen.iter().all(|secret| secret == "poll-secret"),
        "every poll carries the same request secret"
    );
    server.abort();
}

#[tokio::test]
async fn twenty_consecutive_429s_gives_up_with_exactly_twenty_requests() {
    let poll_interval = std::time::Duration::from_millis(50);
    let script: Vec<_> = (0..20).map(|_| rate_limited_response(None)).collect();

    let (result, calls, waits) = run_scripted(poll_interval, script).await;

    let Err(error) = result else {
        panic!("twenty consecutive 429s must fail the login");
    };
    assert!(
        matches!(error, Error::RateLimited { .. }),
        "the 20th consecutive 429 must give up with Error::RateLimited: {error:?}"
    );
    assert_eq!(
        error.to_string(),
        format!(
            "rate limited: the daemon rate-limited this poll {MAX_CONSECUTIVE_RATE_LIMITS} times \
             in a row; retry login later"
        )
    );
    assert_eq!(calls, 20, "the loop must stop asking after the 20th 429");
    // The 1st through 19th 429 each sleep before retrying; the 20th gives
    // up immediately instead of sleeping a 20th time — `next_poll_step`
    // decides GiveUp before `poll_loop` ever calls the sleep effect for it.
    assert_eq!(
        waits.len(),
        19,
        "19 sleeps precede the 20th request; the 20th itself never sleeps"
    );
}

#[tokio::test]
async fn retry_after_is_clamped_through_the_loop_not_just_in_next_poll_step() {
    let poll_interval = std::time::Duration::from_millis(50);

    let (_, _, huge) = run_scripted(
        poll_interval,
        vec![
            rate_limited_response(Some(std::time::Duration::from_secs(315_360_000))),
            approved_response(),
        ],
    )
    .await;
    assert_eq!(
        huge,
        vec![MAX_RATE_LIMIT_WAIT],
        "a huge Retry-After must be clamped down to MAX_RATE_LIMIT_WAIT before poll_loop sleeps it"
    );

    let (_, _, zero) = run_scripted(
        poll_interval,
        vec![
            rate_limited_response(Some(std::time::Duration::ZERO)),
            approved_response(),
        ],
    )
    .await;
    assert_eq!(
        zero,
        vec![poll_interval],
        "Retry-After: 0 must be clamped up to the poll interval before poll_loop sleeps it"
    );

    let (_, _, missing) = run_scripted(
        poll_interval,
        vec![rate_limited_response(None), approved_response()],
    )
    .await;
    assert_eq!(
        missing,
        vec![poll_interval],
        "a missing Retry-After must fall back to the poll interval before poll_loop sleeps it"
    );
}

// -----------------------------------------------------------------------
// A rate-limited `/token` exchange in the browser login
// (`flow::exchange_code_for_tokens`): the daemon's limiter answers before
// the `/token` handler runs, so the same code is sent again once the wait
// is over, within the login's deadline.
// -----------------------------------------------------------------------

const ACCESS_AFTER_RETRY: &str = "ldb_access-after-retry";

#[test]
fn rate_limit_wait_clamps_retry_after_between_the_floor_and_the_cap() {
    let floor = std::time::Duration::from_secs(1);
    let secs = std::time::Duration::from_secs;
    assert_eq!(rate_limit_wait(None, floor), floor);
    assert_eq!(rate_limit_wait(Some(secs(0)), floor), floor);
    assert_eq!(rate_limit_wait(Some(secs(7)), floor), secs(7));
    assert_eq!(
        rate_limit_wait(Some(secs(315_360_000)), floor),
        MAX_RATE_LIMIT_WAIT
    );
}

/// A stand-in daemon whose `/token` answers `429` with `Retry-After:
/// retry_after` for the first `rate_limited` requests, then issues a token
/// pair. Returns its base URL and the `code` of every request, in order.
async fn rate_limited_token_endpoint(
    rate_limited: usize,
    retry_after: &'static str,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let codes = Arc::new(Mutex::new(Vec::new()));
    let recorded = codes.clone();
    let app = axum::Router::new().route(
        "/token",
        axum::routing::post(
            move |axum::Form(form): axum::Form<std::collections::HashMap<String, String>>| {
                let recorded = recorded.clone();
                async move {
                    let mut codes = recorded.lock().unwrap();
                    codes.push(form.get("code").cloned().unwrap_or_default());
                    if codes.len() <= rate_limited {
                        return (
                            axum::http::StatusCode::TOO_MANY_REQUESTS,
                            [("retry-after", retry_after)],
                        )
                            .into_response();
                    }
                    axum::Json(serde_json::json!({
                        "access_token": ACCESS_AFTER_RETRY,
                        "refresh_token": "ldb_refresh-after-retry",
                        "token_type": "Bearer",
                        "expires_in": 3600,
                    }))
                    .into_response()
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (base_url, codes)
}

#[tokio::test]
async fn a_rate_limited_token_exchange_is_retried_with_the_same_code() {
    let (base_url, codes) = rate_limited_token_endpoint(1, "0").await;
    let code = localdb_core::auth::mint_secret().secret;
    let deadline_at = tokio::time::Instant::now() + std::time::Duration::from_secs(30);

    let result = exchange_code_for_tokens(
        &base_url,
        &code,
        "http://127.0.0.1:1/callback",
        "verifier",
        deadline_at,
    )
    .await;

    let (access_token, _, _) = result.expect("the exchange after the 429 must succeed");
    assert!(
        access_token == ACCESS_AFTER_RETRY,
        "the retried exchange's token is returned"
    );
    let codes = codes.lock().unwrap();
    assert_eq!(codes.len(), 2, "one 429, then one successful exchange");
    assert!(
        codes.iter().all(|sent| *sent == code),
        "the retry must send the same, still-unredeemed code"
    );
}

#[tokio::test]
async fn a_token_retry_that_would_end_past_the_deadline_gives_up_at_once() {
    // The deadline is well short of the 30 s `Retry-After` yet leaves the
    // first request ample room: the first HTTP client a process builds pays
    // a one-time TLS setup that takes seconds on some machines.
    let (base_url, codes) = rate_limited_token_endpoint(usize::MAX, "30").await;
    let deadline_at = tokio::time::Instant::now() + std::time::Duration::from_secs(20);

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(25),
        exchange_code_for_tokens(
            &base_url,
            "unused-code",
            "http://127.0.0.1:1/callback",
            "verifier",
            deadline_at,
        ),
    )
    .await
    .expect("a wait past the deadline must not be slept");

    assert!(
        matches!(
            result,
            Err(ExchangeError::Failed(Error::RateLimited { .. }))
        ),
        "a 429 whose wait outlasts the login must end it as rate_limited"
    );
    assert!(tokio::time::Instant::now() < deadline_at);
    assert_eq!(codes.lock().unwrap().len(), 1, "no retry is sent");
}

/// A backoff sleep that wakes at or past the deadline gives up without
/// resending, even though the wait looked like it would end in time. The
/// sends are scripted `429`s with no socket, so the clock can be paused
/// from the start: once the retry loop has passed its pre-sleep check and
/// created its backoff sleep, the clock jumps past the deadline, standing
/// in for a suspended machine or a stalled runtime; only the post-sleep
/// check can then end the loop without a resend.
#[tokio::test(start_paused = true)]
async fn a_retry_that_wakes_past_the_deadline_is_not_sent() {
    let secs = std::time::Duration::from_secs;
    let deadline_at = tokio::time::Instant::now() + secs(60);
    let sleeping = Arc::new(tokio::sync::Notify::new());
    let entered_sleep = sleeping.clone();
    tokio::spawn(async move {
        entered_sleep.notified().await;
        let past_deadline = deadline_at.saturating_duration_since(tokio::time::Instant::now());
        tokio::time::advance(past_deadline + secs(1)).await;
    });
    let sends = std::cell::Cell::new(0usize);

    let result = RATE_LIMIT_RETRY_SLEEPING
        .scope(
            sleeping,
            send_until_not_rate_limited(
                || {
                    sends.set(sends.get() + 1);
                    let response = axum::http::Response::builder()
                        .status(axum::http::StatusCode::TOO_MANY_REQUESTS)
                        .header("retry-after", "10")
                        .body(String::new())
                        .unwrap();
                    async move { Ok(reqwest::Response::from(response)) }
                },
                deadline_at,
            ),
        )
        .await;

    assert!(
        matches!(result, Ok(None)),
        "a retry whose sleep overran the deadline must give up as still rate-limited"
    );
    assert!(tokio::time::Instant::now() >= deadline_at);
    assert_eq!(sends.get(), 1, "no retry is sent");
}

/// End to end: the browser's callback delivers a code, `/token` refuses the
/// first exchange with a 429, and the retried exchange completes the login,
/// persisting the credential it returned.
#[tokio::test]
async fn perform_login_survives_a_rate_limited_token_exchange() {
    let (base_url, codes) = rate_limited_token_endpoint(1, "1").await;
    let dir = tempfile::TempDir::new().unwrap();
    let ctx = super::tests::ctx_for(&dir);
    let code = localdb_core::auth::mint_secret().secret;
    let callback_code = code.clone();
    // The "browser" skips the consent page and lands on the loopback
    // callback with a code, as the daemon's redirect would.
    let opener = move |authorize_url: &str| {
        let parsed = reqwest::Url::parse(authorize_url).unwrap();
        let param = |key: &str| {
            parsed
                .query_pairs()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.into_owned())
                .unwrap()
        };
        let mut callback = reqwest::Url::parse(&param("redirect_uri")).unwrap();
        callback
            .query_pairs_mut()
            .append_pair("code", &callback_code)
            .append_pair("state", &param("state"));
        tokio::spawn(async move {
            let _ = reqwest::get(callback).await;
        });
        true
    };

    let result = perform_login(
        &ctx,
        &base_url,
        false,
        opener,
        None,
        std::time::Duration::from_secs(20),
    )
    .await;

    let bearer = result.expect("the login must survive one rate-limited exchange");
    assert!(
        bearer == ACCESS_AFTER_RETRY,
        "the retried exchange's token is returned"
    );
    {
        let codes = codes.lock().unwrap();
        assert_eq!(codes.len(), 2, "one 429, then one successful exchange");
        assert!(
            codes.iter().all(|sent| *sent == code),
            "both exchanges carry the callback's code"
        );
    }
    let credentials_file = crate::credentials::credentials_path(&dir.path().join("config.yaml"));
    let entry = crate::credentials::lookup_entry(&credentials_file, &base_url)
        .expect("credentials.json must have an entry for the daemon's base URL");
    assert!(
        entry.access_token.as_deref() == Some(ACCESS_AFTER_RETRY),
        "the persisted credential is the one the retried exchange returned"
    );
}
