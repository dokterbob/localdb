//! Authentication and authorization domain module.
//!
//! ALL auth policy lives here per the layering invariant in
//! specs/01-architecture.md §1 — no domain logic in surface crates.
//! Persistence is behind the `AuthStore` trait; the concrete implementation
//! lives in `store-libsql`, mirroring how `RetrievalStore` (`core::store`) is
//! implemented there.
//!
//! See specs/02-domain-model.md (entities) and specs/05-surfaces.md §3.1
//! (route-level behavior, including the daemon, CLI and MCP surfaces that
//! enforce it).

mod client;
#[cfg(any(test, feature = "test-support"))]
pub mod contract;
mod paste;
mod principal;
mod service;
mod store;
mod token;
mod user_name;

pub use client::{
    is_known_client, is_loopback_redirect, registration_client_name_within_bounds,
    registration_redirect_uris_within_bounds, validate_redirect_uri,
    validate_registration_redirect_uri, validate_registration_request, RegistrationError,
    RegistrationPolicy, LOCALDB_CLI_CLIENT_ID, MAX_REGISTRATION_CLIENT_NAME_LEN,
    MAX_REGISTRATION_REDIRECT_URIS, MAX_REGISTRATION_REDIRECT_URI_LEN, SUPPORTED_GRANT_TYPES,
    SUPPORTED_RESPONSE_TYPES,
};
pub use paste::{
    escape_control_chars, parse_authorization_response, parse_pasted_authorization, PasteError,
    PastedAuth,
};
pub use principal::{Principal, Role, SessionOrigin, StoreAccess};
pub use service::{
    AuthService, AuthorizeInviteOutcome, IssuedAuthCode, IssuedInvite, IssuedToken, PollOutcome,
    RedeemOutcome, RedeemedCode, RegisterClientError,
};
#[cfg(any(test, feature = "test-support"))]
pub use store::FakeAuthStore;
pub use store::{
    first_unused_name, resolve_store_refs, AccessRequestRow, AccessRequestState, AuthCodeRow,
    AuthStore, AuthTokenRow, CollectOutcome, DemoteOutcome, InviteMode, InviteRow, OAuthClientRow,
    RedeemAndIssueCodeOutcome, RegisterClientOutcome, RotateOutcome, StoreGrantRow, StoreRef,
    TokenKind, UserRow,
};
pub use token::{
    expires_within, generate_pkce_pair, has_minted_secret_syntax, hash_secret, is_expired,
    mint_secret, rfc3339_from_now, valid_pkce_challenge, verify_pkce_s256, verify_secret,
    MintedSecret, ACCESS_TOKEN_TTL_SECS, AUTH_CODE_TTL_SECS, MAX_RFC3339_DELTA_SECS,
    MINTED_SECRET_BODY_LEN, REFRESH_TOKEN_TTL_SECS, TOKEN_PREFIX,
};
pub use user_name::{validate_user_name, MAX_USER_NAME_CHARS};
