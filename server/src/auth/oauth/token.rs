use super::*;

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
/// error shape on failure, `400` (`401` for an unrecognized `client_id`).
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
        return token_error(
            StatusCode::UNAUTHORIZED,
            "invalid_client",
            "unknown client_id",
        );
    }

    let (user, origin) = match state
        .auth()
        .redeem_auth_code(&code, &client_id, &redirect_uri, &code_verifier)
        .await
    {
        Ok(redeemed) => redeemed,
        Err(e) => {
            return token_error_for_failure(
                e,
                "the authorization code is invalid, expired, already used, or does not match \
                 this client/redirect_uri/code_verifier",
            )
        }
    };

    issue_token_pair(state, &user.id, &client_id, origin).await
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

async fn issue_token_pair(
    state: &AppState,
    user_id: &str,
    client_id: &str,
    minted_by_family: Option<String>,
) -> Response {
    // `issue_session` shares one family between the access and refresh
    // token, so reuse detection on the refresh token revokes this very
    // access token too — not just later-rotated replacements.
    // `minted_by_family` is the authorizing credential's own ancestry (see
    // `resolve_credential`), so reuse detection on *that* credential's
    // family reaches this session too, however many hops away. Both tokens
    // are bound to `client_id`, the client that redeemed the code.
    let (access, refresh) = match state
        .auth()
        .issue_session(user_id, client_id, minted_by_family)
        .await
    {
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
