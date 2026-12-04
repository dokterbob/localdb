//! Validation of an OAuth2 authorization response handed back to a
//! first-party client (specs/05-surfaces.md §3.1, "First-party login").
//!
//! A first-party login (the `localdb login` CLI, and any native GUI driving
//! the same flow) learns the outcome of `/authorize` in one of two ways:
//! the browser's redirect lands on the client's own loopback listener, or
//! the user copies what the browser shows — the full redirect URL from the
//! address bar, or just the code — and pastes it into the client. Both
//! paths run through this module, so a pasted URL and a listener callback
//! are held to exactly the same checks.
//!
//! Pure and I/O-free: callers own the listener, the text field or terminal
//! prompt, and the token exchange.

/// A validated authorization response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PastedAuth {
    /// An authorization code to redeem at `/token`, together with the
    /// attempt's own PKCE verifier and redirect URI.
    Code(String),
    /// The authorization server answered this attempt with an OAuth error
    /// (RFC 6749 §4.1.2.1) — for example, the user denied consent. The
    /// attempt is over; there is no code to wait for.
    Denied {
        /// The `error` code, e.g. `access_denied`.
        error: String,
        /// The optional human-readable `error_description`.
        description: Option<String>,
    },
}

impl std::fmt::Display for PastedAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Code(_) => write!(f, "authorization code received"),
            Self::Denied {
                error,
                description: Some(description),
            } => write!(f, "authorization failed: {error}: {description}"),
            Self::Denied {
                error,
                description: None,
            } => write!(f, "authorization failed: {error}"),
        }
    }
}

/// Why a pasted value or a listener callback is not a usable authorization
/// response. Every variant is recoverable: the client reports it and keeps
/// waiting for a valid one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteError {
    /// Nothing but whitespace was entered.
    Empty,
    /// The input looks like a URL (it parses as one, or carries `code=` /
    /// `error=`) but is not a well-formed absolute URL. Never treated as a
    /// bare code.
    MalformedUrl,
    /// The URL's scheme, host, port or path differs from this attempt's
    /// redirect URI.
    RedirectMismatch {
        /// This attempt's redirect URI, for the message.
        expected: String,
    },
    /// The URL carries no `state`, or a `state` from a different attempt.
    StateMismatch,
    /// A response parameter (`state`, `code`, `error`) appears more than once.
    DuplicateParameter(&'static str),
    /// The URL carries both a `code` and an `error`.
    CodeAndError,
    /// The URL carries neither a non-empty `code` nor an `error`.
    MissingCode,
}

impl std::fmt::Display for PasteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "nothing was pasted"),
            Self::MalformedUrl => write!(
                f,
                "the pasted text looks like a URL but is not a complete one; copy the whole \
                 address from the browser's address bar, or paste just the code"
            ),
            Self::RedirectMismatch { expected } => write!(
                f,
                "the pasted URL does not belong to this login: it must start with {expected}"
            ),
            Self::StateMismatch => write!(
                f,
                "the pasted URL belongs to a different login attempt (its state does not match)"
            ),
            Self::DuplicateParameter(name) => {
                write!(f, "the pasted URL carries more than one '{name}' parameter")
            }
            Self::CodeAndError => {
                write!(f, "the pasted URL carries both a code and an error")
            }
            Self::MissingCode => write!(f, "the pasted URL carries no authorization code"),
        }
    }
}

impl std::error::Error for PasteError {}

/// Interpret text a user pasted into a first-party login client.
///
/// - Text that parses as a URL, or contains `code=` or `error=`, is a URL
///   and must pass [`parse_authorization_response`]. A malformed URL is
///   rejected; it is never reinterpreted as a bare code.
/// - Anything else is a bare authorization code. It is trimmed and accepted
///   without a `state` check: the code is bound by PKCE to this attempt's
///   verifier, so a code from another attempt fails at the token exchange.
pub fn parse_pasted_authorization(
    input: &str,
    expected_redirect_uri: &str,
    expected_state: &str,
) -> Result<PastedAuth, PasteError> {
    let input = input.trim();
    if input.is_empty() {
        return Err(PasteError::Empty);
    }
    if looks_like_url(input) {
        return parse_authorization_response(input, expected_redirect_uri, expected_state);
    }
    Ok(PastedAuth::Code(input.to_string()))
}

/// Validate a full redirect URL — pasted, or rebuilt from a loopback
/// listener's request line — against this attempt.
///
/// The URL must match `expected_redirect_uri`'s scheme, host, port and path
/// exactly, carry exactly one `state` equal to `expected_state`, and carry
/// exactly one non-empty `code` or an OAuth `error` (with its optional
/// `error_description`), not both.
pub fn parse_authorization_response(
    url: &str,
    expected_redirect_uri: &str,
    expected_state: &str,
) -> Result<PastedAuth, PasteError> {
    let mismatch = || PasteError::RedirectMismatch {
        expected: expected_redirect_uri.to_string(),
    };
    let parsed = url::Url::parse(url.trim()).map_err(|_| PasteError::MalformedUrl)?;
    let expected = url::Url::parse(expected_redirect_uri).map_err(|_| mismatch())?;
    if parsed.scheme() != expected.scheme()
        || parsed.host_str() != expected.host_str()
        || parsed.port_or_known_default() != expected.port_or_known_default()
        || parsed.path() != expected.path()
    {
        return Err(mismatch());
    }

    let mut state = None;
    let mut code = None;
    let mut error = None;
    let mut description = None;
    for (key, value) in parsed.query_pairs() {
        let (slot, name) = match key.as_ref() {
            "state" => (&mut state, "state"),
            "code" => (&mut code, "code"),
            "error" => (&mut error, "error"),
            "error_description" => (&mut description, "error_description"),
            _ => continue,
        };
        if slot.is_some() {
            return Err(PasteError::DuplicateParameter(name));
        }
        *slot = Some(value.into_owned());
    }

    if state.as_deref() != Some(expected_state) {
        return Err(PasteError::StateMismatch);
    }
    let code = code.filter(|c| !c.is_empty());
    let error = error.filter(|e| !e.is_empty());
    match (code, error) {
        (Some(_), Some(_)) => Err(PasteError::CodeAndError),
        (Some(code), None) => Ok(PastedAuth::Code(code)),
        (None, Some(error)) => Ok(PastedAuth::Denied {
            error,
            description: description.filter(|d| !d.is_empty()),
        }),
        (None, None) => Err(PasteError::MissingCode),
    }
}

/// Whether pasted text should be held to the URL rules rather than taken
/// as a bare code.
fn looks_like_url(input: &str) -> bool {
    input.contains("code=") || input.contains("error=") || url::Url::parse(input).is_ok()
}

#[cfg(test)]
mod tests;
