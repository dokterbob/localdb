//! Row builders shared by the open- and closed-mode invite store suites.

use crate::auth::{mint_secret, rfc3339_from_now, AuthTokenRow, InviteMode, InviteRow, TokenKind};
use crate::ids::new_ulid;

/// An invite row created by `admin-1` ten seconds ago, with no stores,
/// expiry or revocation; `mutate` adjusts whatever a case needs.
pub(super) fn seed_invite(
    mode: InviteMode,
    max_uses: u32,
    uses: u32,
    mutate: impl FnOnce(&mut InviteRow),
) -> InviteRow {
    let mut row = InviteRow {
        id: new_ulid(),
        token_hash: mint_secret().hash,
        mode,
        store_ids: Vec::new(),
        max_uses,
        uses,
        expires_at: None,
        revoked_at: None,
        created_by: "admin-1".to_string(),
        created_at: rfc3339_from_now(-10),
    };
    mutate(&mut row);
    row
}

/// A freshly minted API-key row for `user_id`, the shape
/// `AuthService::poll_request` would build for an access request's
/// resulting user.
pub(super) fn credential_for(user_id: &str) -> AuthTokenRow {
    AuthTokenRow {
        id: new_ulid(),
        user_id: user_id.to_string(),
        kind: TokenKind::ApiKey,
        secret_hash: mint_secret().hash,
        expires_at: None,
        last_used_at: None,
        revoked_at: None,
        created_at: rfc3339_from_now(0),
        family_id: None,
        rotated_from: None,
        minted_by_family: None,
        client_id: None,
    }
}
