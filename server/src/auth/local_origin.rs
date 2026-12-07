//! `guard_local_origin`: the `Host`/`Origin` guard `daemon::build_router`
//! applies to every route when auth resolves open (specs/05-surfaces.md §3).
//!
//! In open mode every request runs as the local-trust admin, so the daemon's
//! only boundary is "a program on this machine sent it". A browser breaks
//! that boundary two ways, and this guard closes both:
//!
//! - **DNS rebinding.** A page on an attacker's domain re-resolves that
//!   domain to `127.0.0.1` and then talks to the daemon as a same-origin
//!   page. Its requests carry the attacker's name in `Host`, so a `Host` not
//!   on the allowlist (`daemon::mcp_allowed_hosts`, the list rmcp checks on
//!   `/mcp`) is refused.
//! - **Cross-origin form posts.** Any page can submit a `<form>` to the
//!   daemon, and a form post is a "simple" request that needs no CORS
//!   preflight; routes that take no JSON body (invite approve/deny, key
//!   minting) would execute it. A browser always attaches `Origin` to such a
//!   post, so a request whose `Origin` is not the daemon's own is refused.
//!   Requests with no `Origin` (the CLI, curl, other local programs) pass.
//!
//! An `Origin` is the daemon's own when it equals the origin of the
//! configured `server.public_url` — a TLS-terminating proxy that rewrites
//! `Host` still forwards the browser's `Origin` unchanged — or when it equals
//! the daemon's direct origin `http://<Host>`: scheme `http` (the daemon
//! serves plain HTTP), the `Host` header's host, and its port, or 80 when
//! `Host` names none. A page served by another local program on another port
//! or scheme is therefore refused, as is an `Origin` that is not a bare
//! serialized origin (a path, query, fragment or user info after the host),
//! and a `Host` whose port is present but invalid.
//!
//! Enforced mode is deliberately not guarded: every protected route there
//! needs an `Authorization` header a cross-site page cannot attach, so there
//! is no ambient authority for a rebinding page or a form post to borrow.
//! Rejections are `403 forbidden` in the standard error envelope — the same
//! status rmcp's own `/mcp` `Host` check answers with.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{header, uri::Authority},
    middleware::Next,
    response::{IntoResponse, Response},
};
use localdb_core::Error as CoreError;

use crate::error::ApiError;

/// The allowlist and the public origin [`guard_local_origin`] checks
/// against.
#[derive(Debug)]
pub struct LocalOriginGuard {
    allowed_hosts: Vec<HostPort>,
    public_origin: Option<String>,
}

/// A normalized `host[:port]`: lowercase, IPv6 brackets stripped.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HostPort {
    host: String,
    port: Option<u16>,
}

impl HostPort {
    fn new(host: &str, port: Option<u16>) -> Self {
        Self {
            host: host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_ascii_lowercase(),
            port,
        }
    }

    /// Parse an allowlist entry the way rmcp does: an authority if it is
    /// one, else a bare host (a bare IPv6 address such as `::1` is not a
    /// valid authority).
    fn from_allowlist_entry(entry: &str) -> Option<Self> {
        let entry = entry.trim();
        if entry.is_empty() {
            return None;
        }
        Some(match Authority::try_from(entry) {
            Ok(authority) => Self::new(authority.host(), authority.port_u16()),
            Err(_) => Self::new(entry, None),
        })
    }

    /// Whether this allowlist entry admits `host`: same host, and the same
    /// port when the entry names one.
    fn admits(&self, host: &HostPort) -> bool {
        self.host == host.host && self.port.is_none_or(|port| host.port == Some(port))
    }
}

impl LocalOriginGuard {
    /// `allowed_hosts` is the `/mcp` allowlist (`daemon::mcp_allowed_hosts`);
    /// `public_url` is the configured `server.public_url`, if any.
    pub fn new(allowed_hosts: &[String], public_url: Option<&str>) -> Self {
        Self {
            allowed_hosts: allowed_hosts
                .iter()
                .filter_map(|entry| HostPort::from_allowlist_entry(entry))
                .collect(),
            public_origin: public_url.and_then(origin_of),
        }
    }

    fn check(&self, request: &Request) -> Result<(), &'static str> {
        let host = request_host(request).ok_or("missing or malformed Host header")?;
        if !self
            .allowed_hosts
            .iter()
            .any(|allowed| allowed.admits(&host))
        {
            return Err("Host header is not allowed");
        }
        let Some(origin) = request.headers().get(header::ORIGIN) else {
            return Ok(());
        };
        let origin = origin
            .to_str()
            .map_err(|_| "Origin header is not allowed")?;
        if self.is_own_origin(origin, &host) {
            Ok(())
        } else {
            Err("Origin header is not allowed")
        }
    }

    fn is_own_origin(&self, origin: &str, host: &HostPort) -> bool {
        let Some(url) = parse_bare_origin(origin) else {
            return false;
        };
        if self.public_origin.as_deref() == Some(url.origin().ascii_serialization().as_str()) {
            return true;
        }
        // The daemon itself serves plain HTTP — HTTPS exists only behind a
        // proxy, which the public origin above covers — so its direct
        // origin is `http://<Host>`, with the HTTP default port when `Host`
        // names none.
        if url.scheme() != "http" {
            return false;
        }
        let Some(origin_host) = url.host_str() else {
            return false;
        };
        let origin_host = HostPort::new(origin_host, url.port_or_known_default());
        origin_host.host == host.host && origin_host.port == Some(host.port.unwrap_or(80))
    }
}

/// Parse `origin` as a bare serialized origin (RFC 6454): scheme `http` or
/// `https`, a host and an optional port, with nothing after them — no path
/// (not even `/`), query, fragment or user info. Anything else, including
/// the opaque `null` origin, is `None`: a browser never sends one, so it is
/// not a value to be lenient with. A backslash is refused before parsing,
/// because the URL parser reads it as `/` in a special-scheme URL and would
/// turn `http://host\x` into a path rather than a malformed origin.
fn parse_bare_origin(origin: &str) -> Option<url::Url> {
    if origin.contains('\\') {
        return None;
    }
    let (_, authority) = origin.split_once("://")?;
    if authority.is_empty() || authority.contains(['/', '?', '#', '@']) {
        return None;
    }
    let url = url::Url::parse(origin).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

/// The request's target `host[:port]`: the `Host` header, or the URI
/// authority an HTTP/2 request carries instead. `None` when it is missing
/// or malformed — including a port that is present but not a valid port
/// number (`localhost:65536`), which must not read as "no port".
fn request_host(request: &Request) -> Option<HostPort> {
    let authority = match request.headers().get(header::HOST) {
        Some(value) => Authority::try_from(value.to_str().ok()?).ok()?,
        None => request.uri().authority()?.clone(),
    };
    Some(HostPort::new(authority.host(), authority_port(&authority)?))
}

/// The port `authority` names: `Some(None)` when it names none,
/// `Some(Some(port))` for a valid one, and `None` when the text after the
/// host is anything but `:` and a `u16` (an out-of-range, empty or
/// non-numeric port). `Authority::port_u16` alone cannot tell the last case
/// from the first.
fn authority_port(authority: &Authority) -> Option<Option<u16>> {
    let text = authority.as_str();
    let host_port = text
        .rsplit_once('@')
        .map_or(text, |(_, host_port)| host_port);
    let after_host = host_port.get(authority.host().len()..)?;
    if after_host.is_empty() {
        return Some(None);
    }
    let port = after_host.strip_prefix(':')?;
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok().map(Some)
}

/// The ASCII serialization of `url`'s origin (scheme, host, port).
fn origin_of(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    Some(url.origin().ascii_serialization())
}

/// Refuse a request whose `Host` is not on the allowlist, or whose `Origin`
/// is not the daemon's own — see the module docs.
pub async fn guard_local_origin(
    State(guard): State<Arc<LocalOriginGuard>>,
    request: Request,
    next: Next,
) -> Response {
    match guard.check(&request) {
        Ok(()) => next.run(request).await,
        Err(message) => ApiError(CoreError::Forbidden {
            message: message.to_string(),
        })
        .into_response(),
    }
}

#[cfg(test)]
mod tests;
