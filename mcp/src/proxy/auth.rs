//! A pluggable bearer source for the upstream Streamable HTTP transport, and
//! an `rmcp::StreamableHttpClient` that retries a request exactly once when
//! the upstream rejects the token it sent.
//!
//! `ProxyHandler::connect_with_auth` holds the upstream `RunningService` for
//! as long as the stdio process runs — potentially far longer than any one
//! access token's lifetime. A transport built from a single static bearer
//! (`StreamableHttpClientTransportConfig::auth_header`) has no way to pick
//! up a token refreshed by another process (e.g. a concurrent `localdb`
//! invocation redeeming the same refresh token), so every call made after
//! the token expires fails with "Auth required" for the rest of the
//! session. `RefreshingHttpClient` asks its `BearerSource` for a token on
//! every call instead of baking one in, and reacts to a 401 by asking the
//! source to refresh and retrying once.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use http::{HeaderName, HeaderValue};
use rmcp::model::ClientJsonRpcMessage;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClient, StreamableHttpError, StreamableHttpPostResponse,
};
use sse_stream::{Error as SseError, Sse};

/// Where `RefreshingHttpClient` gets the bearer token to send, and how it
/// gets a new one once the upstream rejects the current one.
#[async_trait]
pub trait BearerSource: Send + Sync + 'static {
    /// The token to send with the next request. Implementations that cache
    /// a token proactively refresh it here once it is known to be expired,
    /// rather than waiting for the upstream to reject it.
    async fn current(&self) -> Option<String>;

    /// Force a refresh because `rejected` (the token a request just sent)
    /// was turned down by the upstream. Returns the replacement, or `None`
    /// if no replacement is available — in which case the caller must not
    /// retry. `Err(RefreshRateLimited)` means the token endpoint refused the
    /// refresh before looking at it: no replacement now, but the session is
    /// not over.
    async fn refresh(&self, rejected: &str) -> Result<Option<String>, RefreshRateLimited>;
}

/// A [`BearerSource::refresh`] the token endpoint rate-limited: the refresh
/// credential is unspent, so the caller should report a retryable
/// condition, not a missing login.
///
/// [`RefreshingHttpClient`] fails the request whose refresh this was with
/// it (inside [`StreamableHttpError::Io`]), so whoever made that request
/// can tell it from a rejected login by that request's own error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshRateLimited;

impl std::fmt::Display for RefreshRateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the token endpoint rate-limited the bearer refresh")
    }
}

impl std::error::Error for RefreshRateLimited {}

/// The upstream rejected a request that carried a bearer, and no
/// replacement got it through.
///
/// [`RefreshingHttpClient::post_message`] fails such a POST with it (inside
/// [`StreamableHttpError::Io`]), so whoever made the request learns from its
/// own error that a credential was sent. A POST sent without one keeps
/// rmcp's own `401` error. Nothing shared between requests could tell the
/// two apart: the background event stream looks its bearer up on its own
/// schedule, and the stored credential can change in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BearerRejected;

impl std::fmt::Display for BearerRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the upstream rejected the bearer")
    }
}

impl std::error::Error for BearerRejected {}

/// A fixed bearer token, never refreshed — for a caller that holds its own
/// secret outside the credentials-file refresh flow (a static
/// `LOCALDB_API_KEY`, a test harness minting its own key).
pub struct StaticBearer(pub String);

#[async_trait]
impl BearerSource for StaticBearer {
    async fn current(&self) -> Option<String> {
        Some(self.0.clone())
    }

    async fn refresh(&self, _rejected: &str) -> Result<Option<String>, RefreshRateLimited> {
        Ok(None)
    }
}

/// The `reqwest::Client` every upstream transport is built on, with or
/// without a bearer.
///
/// Mirrors rmcp's own default Streamable HTTP client
/// (`StreamableHttpClientTransport::from_config`) in disabling idle
/// connection pooling, which avoids a ~40ms stall from TCP Delayed ACK on
/// Linux when a previous response body wasn't fully drained before the pool
/// tried to reuse the connection. Unlike that default it never follows a
/// redirect: one to another path on the same origin would otherwise carry
/// the bearer — or, without one, the proxied MCP traffic — to whatever
/// serves that path.
pub(crate) fn upstream_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("building the proxy's reqwest client")
}

/// An `rmcp::StreamableHttpClient` that asks a [`BearerSource`] for a token
/// on every call and retries a rejected call exactly once with a refreshed
/// token.
///
/// Every method ignores the `auth_header` the transport worker passes in —
/// the whole point is that the token comes from `source`, which can change
/// between calls, not from a value fixed at transport-construction time.
#[derive(Clone)]
pub(crate) struct RefreshingHttpClient {
    inner: reqwest::Client,
    source: Arc<dyn BearerSource>,
}

impl RefreshingHttpClient {
    pub(crate) fn new(source: Arc<dyn BearerSource>) -> Self {
        Self {
            inner: upstream_http_client(),
            source,
        }
    }
}

impl StreamableHttpClient for RefreshingHttpClient {
    type Error = reqwest::Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        let sent = self.source.current().await;
        let credential_sent = sent.is_some();
        let first = <reqwest::Client as StreamableHttpClient>::post_message(
            &self.inner,
            uri.clone(),
            message.clone(),
            session_id.clone(),
            sent.clone(),
            custom_headers.clone(),
        )
        .await;
        let outcome = match first {
            Err(err) if is_auth_rejection(&err) => match self.retry_token(sent).await {
                Ok(Some(new)) => {
                    <reqwest::Client as StreamableHttpClient>::post_message(
                        &self.inner,
                        uri,
                        message,
                        session_id,
                        Some(new),
                        custom_headers,
                    )
                    .await
                }
                Ok(None) => Err(err),
                Err(rate_limited) => {
                    Err(StreamableHttpError::Io(std::io::Error::other(rate_limited)))
                }
            },
            other => other,
        };
        match outcome {
            Err(err) if credential_sent && is_auth_rejection(&err) => Err(StreamableHttpError::Io(
                std::io::Error::other(BearerRejected),
            )),
            other => other,
        }
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session_id: Arc<str>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), StreamableHttpError<Self::Error>> {
        // No retry: a rejected delete leaves the session as it was, and a
        // second attempt with a refreshed token isn't worth the extra
        // round trip for a call whose result nothing here inspects.
        let tok = self.source.current().await;
        <reqwest::Client as StreamableHttpClient>::delete_session(
            &self.inner,
            uri,
            session_id,
            tok,
            custom_headers,
        )
        .await
    }

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, StreamableHttpError<Self::Error>> {
        let sent = self.source.current().await;
        let first = <reqwest::Client as StreamableHttpClient>::get_stream(
            &self.inner,
            uri.clone(),
            session_id.clone(),
            last_event_id.clone(),
            sent.clone(),
            custom_headers.clone(),
        )
        .await;
        match first {
            // Whatever became of the bearer, a rejected GET keeps rmcp's
            // own error and never carries a marker: rmcp's reconnect logic
            // gives up on its `AuthRequired` error (a `401` with a
            // challenge) and would retry a marker as a transient failure.
            // A GET can also resume a request's response stream. When that
            // one is rejected, the caller gets rmcp's stream-closed error
            // for the request, which says nothing about the credential.
            Err(err) if is_auth_rejection(&err) => match self.retry_token(sent).await {
                Ok(Some(new)) => {
                    <reqwest::Client as StreamableHttpClient>::get_stream(
                        &self.inner,
                        uri,
                        session_id,
                        last_event_id,
                        Some(new),
                        custom_headers,
                    )
                    .await
                }
                Ok(None) | Err(RefreshRateLimited) => Err(err),
            },
            other => other,
        }
    }
}

/// True when a request failed because the upstream rejected its bearer
/// token, in either of the two shapes rmcp's reqwest client produces for a
/// 401: `AuthRequired` (from `post_message`, which recognizes a 401 that
/// carries `WWW-Authenticate`) or a bare `Client` error (from `get_stream`,
/// whose `response.error_for_status()` call turns any 401 into one,
/// `WWW-Authenticate` or not). Either way, asking the source for a fresh
/// token and retrying once is the right response.
pub(super) fn is_auth_rejection(error: &StreamableHttpError<reqwest::Error>) -> bool {
    match error {
        StreamableHttpError::AuthRequired(_) => true,
        StreamableHttpError::Client(e) => e.status() == Some(reqwest::StatusCode::UNAUTHORIZED),
        _ => false,
    }
}

/// True when a request failed because its bearer was rejected and the
/// refresh that would have replaced it was rate-limited: the
/// [`RefreshRateLimited`] `post_message` fails that request with.
pub(super) fn is_refresh_rate_limited(error: &StreamableHttpError<reqwest::Error>) -> bool {
    matches!(
        error,
        StreamableHttpError::Io(io) if io.get_ref().is_some_and(|e| e.is::<RefreshRateLimited>())
    )
}

/// True when a request failed because the bearer it carried was rejected for
/// good: the [`BearerRejected`] `post_message` fails that request with.
pub(super) fn is_bearer_rejected(error: &StreamableHttpError<reqwest::Error>) -> bool {
    matches!(
        error,
        StreamableHttpError::Io(io) if io.get_ref().is_some_and(|e| e.is::<BearerRejected>())
    )
}

impl RefreshingHttpClient {
    /// The replacement token for a single retry, or `Ok(None)` when the
    /// caller must give up: no token was sent in the first place, the source
    /// has nothing new to offer, or it handed back the exact token that was
    /// just rejected (retrying with the same token would just fail again).
    /// `Err` when the source's refresh was rate-limited.
    pub(super) async fn retry_token(
        &self,
        sent: Option<String>,
    ) -> Result<Option<String>, RefreshRateLimited> {
        let Some(old) = sent else {
            return Ok(None);
        };
        let Some(new) = self.source.refresh(&old).await? else {
            return Ok(None);
        };
        Ok((new != old).then_some(new))
    }
}

#[cfg(test)]
mod tests;
