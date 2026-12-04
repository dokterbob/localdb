//! The ephemeral loopback callback listener the first-party login flow
//! opens (`flow::perform_login`).
//!
//! A single deadline bounds the *whole* exchange, not just the initial
//! `accept()`: anyone on the machine can connect to this loopback port
//! before the real browser redirect arrives, so the first connection cannot
//! be trusted to be the real one. [`wait_for_callback`] keeps accepting
//! connections while handling previously accepted ones concurrently — each
//! gets its own short read deadline rather than a share of whatever time
//! remains overall, so one connection that stays open and silent cannot
//! hold up the accept loop while the real browser callback is still on its
//! way.
//!
//! Only a well-formed callback request is considered: request line
//! `GET <origin-form target> HTTP/1.1` (or `HTTP/1.0`), a complete header
//! block ending in a blank line, and a `Host` header equal to the
//! listener's own `127.0.0.1:<port>` (required for HTTP/1.1, checked when
//! present for HTTP/1.0). The target's path must be the redirect URI's path
//! exactly, as received; its query is then validated like a pasted redirect
//! URL (`localdb_core::auth::parse_authorization_response`: the expected
//! `state`, exactly one `code` or an `error`). A request that fails any of
//! this is answered `400` and accepting continues; a connection that times
//! out on its own deadline is dropped. The first valid callback wins, and
//! everything else is dropped without affecting the outcome. Each read is
//! bounded in size (not just time), and the number of connections handled
//! at once is bounded too, so a flood of local connections can't grow the
//! task set without limit.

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

/// Per-connection deadline for reading one request, independent of how much
/// of the overall deadline is left. A real browser redirect completes in
/// well under a second; this is generous headroom for a loaded machine, not
/// an attempt to accommodate a slow client — a connection that cannot
/// finish sending its request in this window is not worth holding onto.
const PER_CONNECTION_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Maximum number of connections read concurrently. Bounds the task set a
/// burst of local connections can create; once the limit is reached,
/// accepting pauses until an in-flight connection finishes (matches,
/// mismatches, or times out).
const MAX_IN_FLIGHT_CONNECTIONS: usize = 16;

/// Accept connections on `listener`, handling each concurrently with a
/// short deadline of its own, until one carries a valid authorization
/// response for `redirect_uri`/`expected_state`, or `deadline_at` passes —
/// whichever comes first. Returns the callback's `code`. A connection whose
/// request is malformed, oversized, times out, or fails validation is
/// discarded and accepting continues with whatever time remains.
///
/// A valid callback that carries an OAuth `error` (the user denied consent,
/// or the daemon rejected the request) is terminal: it is the real
/// callback, so there is nothing to keep waiting for.
pub(super) async fn wait_for_callback(
    listener: tokio::net::TcpListener,
    redirect_uri: &str,
    expected_state: &str,
    deadline_at: tokio::time::Instant,
) -> Result<String, Error> {
    let timed_out = || Error::Unauthorized {
        message: "timed out waiting for the browser to complete login".to_string(),
    };
    let expected_host = url::Url::parse(redirect_uri)
        .ok()
        .and_then(|u| Some(format!("{}:{}", u.host_str()?, u.port_or_known_default()?)))
        .ok_or_else(|| Error::Internal {
            message: format!("the login redirect URI '{redirect_uri}' has no host and port"),
            correlation_id: "login_callback_redirect".to_string(),
        })?;

    let mut in_flight: tokio::task::JoinSet<Option<PastedAuth>> = tokio::task::JoinSet::new();

    loop {
        if tokio::time::Instant::now() >= deadline_at {
            return Err(timed_out());
        }

        tokio::select! {
            accepted = listener.accept(), if in_flight.len() < MAX_IN_FLIGHT_CONNECTIONS => {
                let mut stream = match accepted {
                    Ok((stream, _)) => stream,
                    // A transient accept error on this one connection attempt
                    // doesn't exhaust the deadline for the whole exchange.
                    Err(_) => continue,
                };
                let remaining = deadline_at.saturating_duration_since(tokio::time::Instant::now());
                let per_connection_deadline = PER_CONNECTION_READ_TIMEOUT.min(remaining);
                let redirect_uri = redirect_uri.to_string();
                let expected_state = expected_state.to_string();
                let expected_host = expected_host.clone();
                in_flight.spawn(async move {
                    let head = tokio::time::timeout(
                        per_connection_deadline,
                        read_request_target(&mut stream, &expected_host),
                    )
                    .await
                    .ok()?;
                    let outcome = match head {
                        Ok(target) => {
                            validate_target(&target, &redirect_uri, &expected_state).ok()
                        }
                        Err(HeadError::Malformed) => None,
                        Err(HeadError::Io) => return None,
                    };
                    write_response(&mut stream, outcome.as_ref()).await;
                    outcome
                });
            }
            joined = in_flight.join_next(), if !in_flight.is_empty() => {
                match joined {
                    Some(Ok(Some(PastedAuth::Code(code)))) => return Ok(code),
                    Some(Ok(Some(denied @ PastedAuth::Denied { .. }))) => {
                        return Err(Error::Unauthorized { message: denied.to_string() });
                    }
                    // Malformed, oversized, too-slow, invalid, or panicked:
                    // not the real callback — discard and keep listening.
                    _ => continue,
                }
            }
            () = tokio::time::sleep_until(deadline_at) => {
                return Err(timed_out());
            }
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
    /// target that is not origin-form, a missing or foreign `Host`, a
    /// malformed or incomplete header block, or a size limit exceeded.
    /// Answered with `400`.
    Malformed,
    /// The connection failed while reading. Nothing is answered.
    Io,
}

/// Read one HTTP request's head off `stream` (request line + headers, body
/// ignored — the callback carries everything in the query string) and
/// return its request target. The request must be `GET <origin-form
/// target> HTTP/1.1` or `HTTP/1.0` with a complete header block; its `Host`
/// header, required for HTTP/1.1, must equal `expected_host`.
async fn read_request_target(
    stream: &mut tokio::net::TcpStream,
    expected_host: &str,
) -> Result<String, HeadError> {
    use tokio::io::BufReader;

    let mut reader = BufReader::new(stream);

    let request_line = read_bounded_line(&mut reader, MAX_REQUEST_LINE_BYTES).await?;
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(HeadError::Malformed);
    };
    let origin_form = target.starts_with('/') && !target.starts_with("//");
    let http_1_1 = version == "HTTP/1.1";
    if method != "GET" || !origin_form || !(http_1_1 || version == "HTTP/1.0") {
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
        let (name, value) = line.split_once(':').ok_or(HeadError::Malformed)?;
        if name.is_empty() || name.contains(|c: char| c.is_ascii_whitespace()) {
            return Err(HeadError::Malformed);
        }
        if name.eq_ignore_ascii_case("host") {
            if host.is_some() {
                return Err(HeadError::Malformed);
            }
            host = Some(value.trim().to_string());
        }
    }

    match host {
        Some(host) if host == expected_host => Ok(target.to_string()),
        None if !http_1_1 => Ok(target.to_string()),
        _ => Err(HeadError::Malformed),
    }
}

/// Answer the browser with a minimal page matching the validation outcome
/// (`None`: not the callback, a `400`). Best-effort: the outcome is decided
/// by validation, not by whether this write succeeds.
async fn write_response(stream: &mut tokio::net::TcpStream, outcome: Option<&PastedAuth>) {
    use tokio::io::AsyncWriteExt;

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
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Read a single line, bounded to `max_bytes`, and return it without its
/// terminator (`\r\n`, or a bare `\n`). Reads one byte at a time rather
/// than through `AsyncBufReadExt::read_line`, which keeps extending its
/// buffer until a delimiter or EOF — exactly the unbounded behavior this
/// exists to avoid. A line cut off by EOF, longer than `max_bytes`, or not
/// UTF-8 is malformed: a request head is only complete once its blank line
/// has arrived.
async fn read_bounded_line<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<String, HeadError> {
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
    String::from_utf8(line).map_err(|_| HeadError::Malformed)
}

#[cfg(test)]
mod tests;
