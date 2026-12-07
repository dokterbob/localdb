//! The outcome types of `AuthService`'s invite redemption and access-request
//! polling. Several carry a show-once plaintext secret (a request secret or a
//! credential), so their `Debug` impls are hand-written to redact it: a
//! derived one would print the secret into logs, panic messages and test
//! failure output verbatim.

use std::fmt;

use super::{IssuedAuthCode, IssuedToken};
use crate::auth::store::UserRow;

/// An authorization code `AuthService::redeem_auth_code` just consumed:
/// everything `AuthService::issue_session_for_code` needs to mint the
/// session it was redeemed into.
#[derive(Debug, Clone)]
pub struct RedeemedCode {
    /// The user the session authenticates as.
    pub user: UserRow,
    /// The client that redeemed the code; the session is bound to it.
    pub client_id: String,
    /// The session family the code was consumed into
    /// (`AuthCodeRow::issued_family_id`), allocated before the consume so a
    /// replay can revoke the session even before its tokens exist.
    pub family_id: String,
    /// The code's own ancestry (`AuthCodeRow::minted_by_family`), carried
    /// onto the session.
    pub minted_by_family: Option<String>,
}

/// What every redacted secret field prints as under `Debug`.
const REDACTED: &str = "<redacted>";

/// Outcome of `AuthService::redeem_invite`.
#[derive(Clone)]
pub enum RedeemOutcome {
    /// `open`-mode invite: the user, the ids of the stores it was granted
    /// (sorted; the caller resolves them to names for display), and a
    /// show-once API-key credential, all created immediately.
    Open {
        user: UserRow,
        grants: Vec<String>,
        credential: Box<IssuedToken>,
    },
    /// `closed`-mode invite: a pending access request was filed. The
    /// requester polls `AuthService::poll_request` with `request_secret`
    /// until an admin decides.
    Closed {
        request_id: String,
        request_secret: String,
    },
}

/// Outcome of `AuthService::redeem_invite_for_authorize` — the OAuth
/// consent page's invite branch only (`server::auth::oauth::
/// handle_invite_authorize`); `AuthService::redeem_invite`'s own
/// `RedeemOutcome` is unaffected and keeps its existing behavior for
/// `POST /v1/invites/redeem` and `/join`.
#[derive(Clone)]
pub enum AuthorizeInviteOutcome {
    /// `open`-mode invite: the new user, the ids of the stores it was
    /// granted (sorted), and the first authorization code issued to it,
    /// minted together with the redemption as one transaction.
    Issued {
        user: UserRow,
        grants: Vec<String>,
        issued: Box<IssuedAuthCode>,
    },
    /// `closed`-mode invite: identical to `RedeemOutcome::Closed` — a
    /// pending access request was filed; no code is issued until an admin
    /// later approves it.
    Closed {
        request_id: String,
        request_secret: String,
    },
    /// `client_id` is not the built-in client and has no row in
    /// `oauth_clients` — evicted (by a concurrent registration at the
    /// dynamic-client cap) or never registered. Nothing committed: not the
    /// mint, not the invite's use. The caller should treat this exactly
    /// like an unknown `client_id` at `/authorize` validation time.
    UnknownClient,
}

/// Outcome of `AuthService::poll_request`: invites redeem without a bearer
/// token, and a `closed`-mode invite resolves through this request/poll
/// flow rather than completing immediately.
#[derive(Clone, PartialEq, Eq)]
pub enum PollOutcome {
    Pending,
    /// The credential is handed back exactly once, on the poll that
    /// observes the `Approved` transition (see `poll_request`'s doc
    /// comment).
    Approved {
        credential: String,
    },
    Denied,
    /// The request was approved, but its credential was already collected
    /// by an earlier successful poll — terminal state.
    AlreadyCollected,
}

impl fmt::Debug for RedeemOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open {
                user,
                grants,
                credential,
            } => f
                .debug_struct("Open")
                .field("user", user)
                .field("grants", grants)
                .field("credential", credential)
                .finish(),
            Self::Closed { request_id, .. } => f
                .debug_struct("Closed")
                .field("request_id", request_id)
                .field("request_secret", &REDACTED)
                .finish(),
        }
    }
}

impl fmt::Debug for AuthorizeInviteOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Issued {
                user,
                grants,
                issued,
            } => f
                .debug_struct("Issued")
                .field("user", user)
                .field("grants", grants)
                .field("issued", issued)
                .finish(),
            Self::Closed { request_id, .. } => f
                .debug_struct("Closed")
                .field("request_id", request_id)
                .field("request_secret", &REDACTED)
                .finish(),
            Self::UnknownClient => f.write_str("UnknownClient"),
        }
    }
}

impl fmt::Debug for PollOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => f.write_str("Pending"),
            Self::Approved { .. } => f
                .debug_struct("Approved")
                .field("credential", &REDACTED)
                .finish(),
            Self::Denied => f.write_str("Denied"),
            Self::AlreadyCollected => f.write_str("AlreadyCollected"),
        }
    }
}

#[cfg(test)]
mod tests;
