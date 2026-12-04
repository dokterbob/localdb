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
//! HTTP/1.0). Header values other than `Host` are not decoded, so any byte
//! they may legally carry is accepted. The target's path must be the
//! redirect URI's path exactly, as received; its query is then validated
//! like a pasted redirect URL
//! (`localdb_core::auth::parse_authorization_response`: the expected
//! `state`, exactly one `code` or an `error`). A request that fails any of
//! this is answered `400`; a connection that times out on its own deadline
//! is dropped. Each valid result is sent to the flow with the time it was
//! received. Each read is bounded in size (not just time), and the number
//! of connections handled at once is bounded too, so a flood of local
//! connections can't grow the task set without limit.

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

/// A valid authorization response from the listener and when it arrived.
pub(super) type Received = (tokio::time::Instant, PastedAuth);

/// Accept connections on `listener` until dropped, handling each
/// concurrently with a short deadline of its own. Every request that is a
/// valid authorization response for `redirect_uri`/`expected_state` is
/// answered `200` and sent on `results` with the time it was received; any
/// other request is answered `400` and discarded. Returns only if
/// `redirect_uri` has no host and port.
pub(super) async fn serve_callbacks(
    listener: tokio::net::TcpListener,
    redirect_uri: &str,
    expected_state: &str,
    results: tokio::sync::mpsc::UnboundedSender<Received>,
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

    let mut in_flight: tokio::task::JoinSet<Option<PastedAuth>> = tokio::task::JoinSet::new();

    loop {
        tokio::select! {
            accepted = listener.accept(), if in_flight.len() < MAX_IN_FLIGHT_CONNECTIONS => {
                // A transient accept error affects only this one attempt.
                let Ok((mut stream, _)) = accepted else { continue };
                let redirect_uri = redirect_uri.to_string();
                let expected_state = expected_state.to_string();
                let expected_host = expected_host.clone();
                in_flight.spawn(async move {
                    let head = tokio::time::timeout(
                        PER_CONNECTION_READ_TIMEOUT,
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
            Some(joined) = in_flight.join_next() => {
                // Malformed, oversized, too-slow, invalid, or panicked
                // connections are not the real callback: discard them.
                if let Ok(Some(auth)) = joined {
                    // The flow has stopped listening once the receiver is
                    // gone, and it drops this future right after.
                    let _ = results.send((tokio::time::Instant::now(), auth));
                }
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
/// target> HTTP/1.1` or `HTTP/1.0`, the target without a fragment, with a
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
    let origin_form = target.starts_with('/') && !target.starts_with("//") && !target.contains('#');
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
        let colon = line
            .iter()
            .position(|&b| b == b':')
            .ok_or(HeadError::Malformed)?;
        let (name, value) = (&line[..colon], &line[colon + 1..]);
        if name.is_empty() || !name.iter().copied().all(is_token_char) {
            return Err(HeadError::Malformed);
        }
        if name.eq_ignore_ascii_case(b"host") {
            if host.is_some() {
                return Err(HeadError::Malformed);
            }
            host = Some(value.trim_ascii().to_vec());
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
