//! The ephemeral loopback callback listener the first-party login flow
//! opens (`flow::perform_login`).
//!
//! [`serve_callbacks`] runs for the whole login, alongside the flow that
//! owns it, and stops only when that flow drops it. Anyone on the machine
//! can connect to this loopback port, so no single connection is trusted to
//! be the real one: connections are accepted and handled concurrently, each
//! with a short read deadline of its own, so a connection that stays open
//! and silent cannot hold up the accept loop. The listener keeps accepting
//! and answering while the flow is busy redeeming a code at `/token`, so a
//! browser that arrives during an exchange gets its answer at once and its
//! result is queued for the flow.
//!
//! Only a well-formed callback request is considered: request line
//! `GET <origin-form target> HTTP/1.1` (or `HTTP/1.0`) with no fragment, a
//! complete header block ending in a blank line, header names that are
//! HTTP tokens, and a `Host` header equal to the listener's own
//! `127.0.0.1:<port>` (required for HTTP/1.1, checked when present for
//! HTTP/1.0). No header value may carry a control byte (NUL, CR, any other
//! C0 byte but HTAB, or DEL); header values other than `Host` are not
//! decoded otherwise, so the high bytes they may legally carry (`obs-text`)
//! are accepted. The target's path must be the redirect URI's path exactly,
//! as received; its query is then validated like a pasted redirect URL
//! (`localdb_core::auth::parse_authorization_response`: the expected
//! `state`, exactly one `code` or an `error`). A request that fails any of
//! this is answered `400`; a connection that times out on its own deadline
//! is dropped. The first valid result is handed to the flow the moment it
//! is validated, stamped with that time; later ones are answered and
//! discarded, since the flow ends on the first. Each read is bounded in
//! size (not just time), and the number of connections handled at once is
//! bounded too, so a flood of local connections can't grow the task set
//! without limit.

use localdb_core::{
    auth::{parse_authorization_response, PasteError, PastedAuth},
    Error,
};

/// Upper bound on the request line (`GET /callback?... HTTP/1.1`): generous
/// for any real authorization-code callback, which carries only a handful
/// of short query parameters.
const MAX_REQUEST_LINE_BYTES: usize = 8 * 1024;

/// Upper bound on a single header line.
const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;

/// Upper bound on the total bytes spent reading headers, across however
/// many lines a connection sends.
const MAX_HEADER_TOTAL_BYTES: usize = 32 * 1024;

/// Upper bound on the number of header lines read, independent of their
/// total byte count (guards against many short lines).
const MAX_HEADER_LINES: usize = 200;

/// Per-connection deadline for reading one request, and again for writing
/// its answer, independent of how much of the overall deadline is left. A
/// real browser redirect completes in well under a second; this is generous
/// headroom for a loaded machine, not an attempt to accommodate a slow
/// client — a connection that cannot finish sending its request (or taking
/// its answer) in this window is not worth holding onto.
const PER_CONNECTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Maximum number of connections read concurrently. Bounds the task set a
/// burst of local connections can create; once the limit is reached,
/// accepting pauses until an in-flight connection finishes (matches,
/// mismatches, or times out).
const MAX_IN_FLIGHT_CONNECTIONS: usize = 16;

/// A valid authorization response from the listener.
#[derive(Debug)]
pub(super) struct Received {
    /// When the listener validated it.
    pub(super) at: tokio::time::Instant,
    pub(super) auth: PastedAuth,
    /// Resolves once the browser's answer has been written (or given up
    /// on): the flow waits for it before it drops the listener, which would
    /// cut the answer off.
    pub(super) answered: tokio::sync::oneshot::Receiver<()>,
}

/// How long the listener waits after a failed `accept()` before accepting
/// again. Short enough that a transient failure costs a browser nothing
/// noticeable; long enough that a persistent one (`EMFILE`) does not spin a
/// core until the login's deadline.
const ACCEPT_ERROR_BACKOFF: std::time::Duration = std::time::Duration::from_millis(50);

/// Accept connections on `listener` until dropped, handling each
/// concurrently with a short deadline of its own. Every request that is a
/// valid authorization response for `redirect_uri`/`expected_state` is
/// answered `200`, any other request `400`. A valid response is offered to
/// `results` with [`try_send`](tokio::sync::mpsc::Sender::try_send) as soon
/// as it is validated, before its answer is written: when `results` is
/// full (a capacity of one holds the first) or closed, the result is
/// discarded. Returns only if `redirect_uri` has no host and port.
pub(super) async fn serve_callbacks(
    listener: tokio::net::TcpListener,
    redirect_uri: &str,
    expected_state: &str,
    results: tokio::sync::mpsc::Sender<Received>,
) -> Error {
    let Some(expected_host) = url::Url::parse(redirect_uri)
        .ok()
        .and_then(|u| Some(format!("{}:{}", u.host_str()?, u.port_or_known_default()?)))
    else {
        return Error::Internal {
            message: format!("the login redirect URI '{redirect_uri}' has no host and port"),
            correlation_id: "login_callback_redirect".to_string(),
        };
    };

    let mut in_flight: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();

    loop {
        tokio::select! {
            accepted = listener.accept(), if in_flight.len() < MAX_IN_FLIGHT_CONNECTIONS => {
                // An accept error affects only this one attempt, but a
                // persistent one (out of file descriptors) fails every
                // attempt at once: pause before the next instead of spinning.
                let Ok((mut stream, _)) = accepted else {
                    tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                    continue;
                };
                let redirect_uri = redirect_uri.to_string();
                let expected_state = expected_state.to_string();
                let expected_host = expected_host.clone();
                let results = results.clone();
                in_flight.spawn(async move {
                    let Ok(head) = tokio::time::timeout(
                        PER_CONNECTION_TIMEOUT,
                        read_request_target(&mut stream, &expected_host),
                    )
                    .await
                    else {
                        return;
                    };
                    let outcome = match head {
                        Ok(target) => {
                            validate_target(&target, &redirect_uri, &expected_state).ok()
                        }
                        Err(HeadError::Malformed) => None,
                        Err(HeadError::Io) => return,
                    };
                    let response = response_for(outcome.as_ref());
                    // Published at validation time, so the flow's deadline
                    // judges when the browser arrived, not when its answer
                    // finished. Malformed, invalid, or surplus results are
                    // discarded; the flow ends on the first one it takes.
                    let answered = outcome.and_then(|auth| {
                        let (answered_tx, answered) = tokio::sync::oneshot::channel();
                        let at = tokio::time::Instant::now();
                        results
                            .try_send(Received { at, auth, answered })
                            .ok()
                            .map(|()| answered_tx)
                    });
                    let _ = tokio::time::timeout(
                        PER_CONNECTION_TIMEOUT,
                        write_response(&mut stream, &response),
                    )
                    .await;
                    if let Some(answered) = answered {
                        let _ = answered.send(());
                    }
                });
            }
            // Reap finished (or panicked) connection tasks.
            Some(_) = in_flight.join_next() => {}
        }
    }
}

/// Validate an origin-form request target (`/callback?code=...&state=...`)
/// as an authorization response for `redirect_uri`. The path is compared
/// exactly as received — before any URL normalisation — so `/./callback`,
/// `/%63allback` or a bare `?code=...` never pass for the redirect path.
fn validate_target(
    target: &str,
    redirect_uri: &str,
    expected_state: &str,
) -> Result<PastedAuth, PasteError> {
    let mismatch = || PasteError::RedirectMismatch {
        expected: redirect_uri.to_string(),
    };
    let expected = url::Url::parse(redirect_uri).map_err(|_| mismatch())?;
    let path = target.split_once('?').map_or(target, |(path, _)| path);
    if path != expected.path() {
        return Err(mismatch());
    }
    let full = format!("{}{target}", expected.origin().ascii_serialization());
    parse_authorization_response(&full, redirect_uri, expected_state)
}

/// Why a connection's request head was not accepted.
#[derive(Debug, PartialEq, Eq)]
enum HeadError {
    /// Not a well-formed callback request: wrong method or version, a
    /// target that is not origin-form or carries a raw space or control
    /// byte, a missing or foreign `Host`, a
    /// malformed or incomplete header block, or a size limit exceeded.
    /// Answered with `400`.
    Malformed,
    /// The connection failed while reading. Nothing is answered.
    Io,
}

/// Read one HTTP request's head off `stream` (request line + headers, body
/// ignored — the callback carries everything in the query string) and
/// return its request target. The request must be `GET <origin-form
/// target> HTTP/1.1` or `HTTP/1.0`, the target without a fragment, a raw
/// space or any raw control byte (C0, HTAB included, or DEL), with a
/// complete header block whose names are HTTP tokens; its `Host` header,
/// required for HTTP/1.1, must equal `expected_host`. Header lines are
/// handled as bytes: only `Host`'s value is compared, so other values are
/// never decoded.
async fn read_request_target(
    stream: &mut tokio::net::TcpStream,
    expected_host: &str,
) -> Result<String, HeadError> {
    use tokio::io::BufReader;

    let mut reader = BufReader::new(stream);

    let request_line = read_bounded_line(&mut reader, MAX_REQUEST_LINE_BYTES).await?;
    let request_line = String::from_utf8(request_line).map_err(|_| HeadError::Malformed)?;
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(HeadError::Malformed);
    };
    // The URL parser silently strips tabs and newlines, so a target carrying
    // a raw control byte or space must be refused here, before it is parsed.
    let raw_bytes_ok = !target.bytes().any(|b| b.is_ascii_control() || b == b' ');
    let origin_form = target.starts_with('/') && !target.starts_with("//") && !target.contains('#');
    let http_1_1 = version == "HTTP/1.1";
    if method != "GET" || !raw_bytes_ok || !origin_form || !(http_1_1 || version == "HTTP/1.0") {
        return Err(HeadError::Malformed);
    }

    let mut host = None;
    let mut header_bytes = 0usize;
    let mut header_lines = 0usize;
    loop {
        let line = read_bounded_line(&mut reader, MAX_HEADER_LINE_BYTES).await?;
        header_bytes += line.len();
        header_lines += 1;
        if header_bytes > MAX_HEADER_TOTAL_BYTES || header_lines > MAX_HEADER_LINES {
            return Err(HeadError::Malformed);
        }
        if line.is_empty() {
            break;
        }
        let colon = line
            .iter()
            .position(|&b| b == b':')
            .ok_or(HeadError::Malformed)?;
        let (name, value) = (&line[..colon], &line[colon + 1..]);
        if name.is_empty() || !name.iter().copied().all(is_token_char) {
            return Err(HeadError::Malformed);
        }
        if value.iter().copied().any(is_forbidden_in_value) {
            return Err(HeadError::Malformed);
        }
        if name.eq_ignore_ascii_case(b"host") {
            if host.is_some() {
                return Err(HeadError::Malformed);
            }
            host = Some(trim_whitespace(value).to_vec());
        }
    }

    match host {
        Some(host) if host == expected_host.as_bytes() => Ok(target.to_string()),
        None if !http_1_1 => Ok(target.to_string()),
        _ => Err(HeadError::Malformed),
    }
}

/// Whether `b` may appear in an HTTP token, such as a header name
/// (RFC 9110 §5.6.2).
fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// Whether `b` may not appear in a header field value: a control byte —
/// NUL, CR, any other C0 byte but HTAB, or DEL (RFC 9110 §5.5). High bytes
/// (`obs-text`, 0x80-0xFF) are legal.
fn is_forbidden_in_value(b: u8) -> bool {
    // `is_ascii_control` covers 0x00-0x1F and DEL.
    b.is_ascii_control() && b != b'\t'
}

/// `value` without the optional whitespace (SP and HTAB only) around a
/// field value (RFC 9110 §5.5).
fn trim_whitespace(value: &[u8]) -> &[u8] {
    let ows = |b: &u8| *b == b' ' || *b == b'\t';
    let start = value.iter().position(|b| !ows(b)).unwrap_or(value.len());
    let end = value.iter().rposition(|b| !ows(b)).map_or(start, |i| i + 1);
    &value[start..end]
}

/// The minimal page answering the browser, matching the validation outcome
/// (`None`: not the callback, a `400`).
fn response_for(outcome: Option<&PastedAuth>) -> String {
    let (status, message) = match outcome {
        Some(PastedAuth::Code(_)) => (
            "200 OK",
            "Sign-in received &mdash; you can close this window and return to localdb.",
        ),
        Some(PastedAuth::Denied { .. }) => (
            "200 OK",
            "Sign-in was not completed. Return to localdb for details.",
        ),
        None => (
            "400 Bad Request",
            "This is not the sign-in response localdb is waiting for.",
        ),
    };
    let body = format!("<html><body>{message}</body></html>");
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    )
}

/// Write `response` and close the connection. Best-effort: the outcome is
/// decided by validation, not by whether this write succeeds.
async fn write_response(stream: &mut tokio::net::TcpStream, response: &str) {
    use tokio::io::AsyncWriteExt;

    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Read a single line, bounded to `max_bytes`, and return its bytes
/// without the terminator (`\r\n`, or a bare `\n`). Reads one byte at a
/// time rather than through `AsyncBufReadExt::read_line`, which keeps
/// extending its buffer until a delimiter or EOF — exactly the unbounded
/// behavior this exists to avoid. A line cut off by EOF or longer than
/// `max_bytes` is malformed: a request head is only complete once its
/// blank line has arrived.
async fn read_bounded_line<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Vec<u8>, HeadError> {
    use tokio::io::AsyncReadExt;

    let mut line = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        let n = reader.read(&mut byte).await.map_err(|_| HeadError::Io)?;
        if n == 0 {
            return Err(HeadError::Malformed);
        }
        if byte[0] == b'\n' {
            break;
        }
        line.push(byte[0]);
        if line.len() > max_bytes {
            return Err(HeadError::Malformed);
        }
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Ok(line)
}

#[cfg(test)]
mod tests;
