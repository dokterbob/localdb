use super::*;
use localdb_core::auth::RedeemedCode;

// ---------------------------------------------------------------------------
// POST /token
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct TokenForm {
    pub grant_type: Option<String>,
    pub code: Option<String>,
    pub redirect_uri: Option<String>,
    pub client_id: Option<String>,
    pub code_verifier: Option<String>,
    pub refresh_token: Option<String>,
}

impl TokenForm {
    /// The form with every empty parameter treated as omitted: RFC 6749
    /// §3.2 says a parameter sent without a value must be treated as if it
    /// were absent, so `client_id=` fails the same required-parameter check
    /// a missing `client_id` does.
    fn without_empty_values(self) -> Self {
        let present = |value: Option<String>| value.filter(|v| !v.is_empty());
        Self {
            grant_type: present(self.grant_type),
            code: present(self.code),
            redirect_uri: present(self.redirect_uri),
            client_id: present(self.client_id),
            code_verifier: present(self.code_verifier),
            refresh_token: present(self.refresh_token),
        }
    }
}

#[derive(Debug, Serialize)]
struct TokenErrorBody {
    error: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_description: Option<String>,
}

fn token_error(status: StatusCode, code: &'static str, description: impl Into<String>) -> Response {
    (
        status,
        Json(TokenErrorBody {
            error: code,
            error_description: Some(description.into()),
        }),
    )
        .into_response()
}

/// Generic RFC 6749 §5.2 `server_error` body for an internal-class fault:
/// `500`, since RFC 6749's token-error status/code registry
/// only constrains 4xx responses, and a fixed, generic description — never
/// `err.to_string()` — so no internal detail leaks to the caller.
pub(super) fn internal_token_error() -> Response {
    token_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "internal error",
    )
}

/// Classify a token-issuance/rotation/auth-code-redemption failure: an
/// internal-class error (see
/// [`crate::auth::is_internal_class_error`]) becomes a generic `500`; anything else
/// is genuine client input and stays a `400 invalid_grant` with `description`
/// (the token-endpoint code for a bad, expired, or already-consumed grant,
/// RFC 6749 §5.2).
pub(super) fn token_error_for_failure(err: CoreError, description: &'static str) -> Response {
    if crate::auth::is_internal_class_error(&err) {
        internal_token_error()
    } else {
        token_error(StatusCode::BAD_REQUEST, "invalid_grant", description)
    }
}

/// The one description every refused authorization-code exchange carries,
/// so the response never says which check failed.
const INVALID_CODE: &str = "the authorization code is invalid, expired, already used, or does \
                            not match this client/redirect_uri/code_verifier";

#[derive(Debug, Serialize)]
struct TokenResponse {
    access_token: String,
    token_type: &'static str,
    expires_in: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
}

/// `POST /token` — `authorization_code` (+ `code_verifier`) and
/// `refresh_token` grants (specs/05-surfaces.md §3.1). RFC 6749 §5.2 JSON
/// error shape on failure: `400` (`invalid_grant` for an expired, consumed,
/// or otherwise invalid code presented by a known client), except that an
/// authorization-code exchange naming an unrecognized `client_id` is always
/// `401 invalid_client` (a consumed, unexpired code still sweeps its
/// session first). An empty parameter counts as a missing one.
pub async fn post_token(
    State(state): State<AppState>,
    form: Result<Form<TokenForm>, FormRejection>,
) -> Response {
    // An unreadable body (wrong content type, a repeated parameter — RFC
    // 6749 §3.2 allows each at most once) is `invalid_request` per RFC 6749
    // §5.2, with a fixed description: the extractor's own message can quote
    // the request body back.
    let Ok(Form(form)) = form else {
        return token_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "the request body must be form-encoded token parameters, each at most once",
        );
    };
    let form = form.without_empty_values();
    match form.grant_type.as_deref() {
        Some("authorization_code") => handle_auth_code_grant(&state, form).await,
        Some("refresh_token") => handle_refresh_grant(&state, form).await,
        Some(_) => token_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "grant_type must be 'authorization_code' or 'refresh_token'",
        ),
        None => token_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "grant_type is required",
        ),
    }
}

async fn handle_auth_code_grant(state: &AppState, form: TokenForm) -> Response {
    let (Some(code), Some(redirect_uri), Some(client_id), Some(code_verifier)) = (
        form.code,
        form.redirect_uri,
        form.client_id,
        form.code_verifier,
    ) else {
        return token_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "code, redirect_uri, client_id, and code_verifier are all required",
        );
    };
    let known = match state.auth().is_known_client(&client_id).await {
        Ok(known) => known,
        Err(e) if crate::auth::is_internal_class_error(&e) => return internal_token_error(),
        Err(_) => false,
    };
    if !known {
        return unknown_client_response(state, &code).await;
    }

    let redeemed = match state
        .auth()
        .redeem_auth_code(&code, &client_id, &redirect_uri, &code_verifier)
        .await
    {
        Ok(redeemed) => redeemed,
        Err(e) => return token_error_for_failure(e, INVALID_CODE),
    };

    issue_token_pair(state, &redeemed).await
}

/// An authorization-code exchange naming an unregistered `client_id`. A
/// consumed code is still a replay — `client_id` is public, so naming an
/// unknown one must not be a way around the sweep — and is swept here; any
/// other code is left untouched. The answer is `401 invalid_client`
/// whatever the code's state and whatever the sweep's outcome: only a
/// consumed code reaches the sweep's write, so a distinct answer for a
/// failed sweep would tell an unknown client that its code was redeemed.
/// A failed sweep is logged by error code alone, never with the code.
async fn unknown_client_response(state: &AppState, code: &str) -> Response {
    if let Err(e) = state.auth().sweep_replayed_code(code).await {
        tracing::error!(
            error_code = e.code(),
            "replay sweep for an unknown client's authorization code failed"
        );
    }
    token_error(
        StatusCode::UNAUTHORIZED,
        "invalid_client",
        "unknown client_id",
    )
}

/// The refresh grant requires `client_id` even though every client here is
/// public (RFC 6749 §6 lets a public client omit authentication, not
/// identification): the session is bound to the client that obtained it,
/// and a refresh naming any other client — or a session bound to none — is
/// `invalid_grant` (RFC 6749 §5.2), not `invalid_client`, since nothing
/// about the client itself is wrong.
async fn handle_refresh_grant(state: &AppState, form: TokenForm) -> Response {
    let (Some(refresh_token), Some(client_id)) = (form.refresh_token, form.client_id) else {
        return token_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "refresh_token and client_id are both required",
        );
    };

    match state
        .auth()
        .rotate_refresh_token(&refresh_token, &client_id)
        .await
    {
        Ok((access, refresh)) => Json(TokenResponse {
            access_token: access.secret,
            token_type: "Bearer",
            expires_in: localdb_core::auth::ACCESS_TOKEN_TTL_SECS,
            refresh_token: Some(refresh.secret),
        })
        .into_response(),
        Err(e) => token_error_for_failure(
            e,
            "the refresh token is invalid, expired, already used, or was not issued to this client",
        ),
    }
}

async fn issue_token_pair(state: &AppState, redeemed: &RedeemedCode) -> Response {
    // The session shares one family between the access and refresh token —
    // the family the code was consumed into — so reuse detection on the
    // refresh token, or a replay of the code, revokes this very access
    // token too. Its `minted_by_family` is the authorizing credential's own
    // ancestry (see `resolve_credential`), so reuse detection on *that*
    // credential's family reaches this session too, however many hops
    // away. Both tokens are bound to the client that redeemed the code.
    let (access, refresh) = match state.auth().issue_session_for_code(redeemed).await {
        Ok(pair) => pair,
        Err(e) => return token_error_for_failure(e, "the token request could not be completed"),
    };
    Json(TokenResponse {
        access_token: access.secret,
        token_type: "Bearer",
        expires_in: localdb_core::auth::ACCESS_TOKEN_TTL_SECS,
        refresh_token: Some(refresh.secret),
    })
    .into_response()
}
