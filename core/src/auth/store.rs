//! `AuthStore`: the persistence seam for all auth policy (D5).
//!
//! Mirrors `core::store::RetrievalStore`'s conventions: an object-safe async
//! trait, `Send + Sync + 'static`, with narrowly-scoped CRUD methods. The
//! concrete implementation lives in `store-libsql`; `core` itself does no
//! I/O.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::principal::Role;
use crate::Error;

/// A persisted user account. No passwords (D1) — identity is proven solely
/// by bearer secrets (`AuthTokenRow`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserRow {
    pub id: String,
    pub name: String,
    pub role: Role,
    pub created_at: String,
}

/// The first of `base`, `base-2`, `base-3`, … for which `is_taken` reports
/// `false`. Used by `begin_bootstrap` to pick an admin name that doesn't
/// collide with an existing member — `users.name` is UNIQUE, so bootstrap
/// must never assume `base` itself is free.
pub fn first_unused_name(base: &str, is_taken: impl Fn(&str) -> bool) -> String {
    if !is_taken(base) {
        return base.to_string();
    }
    let mut n = 2u32;
    loop {
        let candidate = format!("{base}-{n}");
        if !is_taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Which kind of bearer secret an `AuthTokenRow` represents.
///
/// All three share one table (D1) — an API key is simply a token with
/// `kind = ApiKey`, no default expiry, and `last_used_at` tracked instead of
/// TTL enforcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenKind {
    Access,
    Refresh,
    ApiKey,
}

/// Outcome of `AuthStore::try_demote_user_unless_last_admin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DemoteOutcome {
    /// `id` is now (or already was) `Role::Member`.
    Done,
    /// `id` is the sole admin — refused to avoid a zero-admin instance.
    LastAdmin,
    /// `id` does not name a known user.
    NotFound,
}

/// Outcome of `AuthStore::collect_access_request`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectOutcome {
    /// The request was marked collected and the credential inserted.
    Collected,
    /// The request is unknown, not approved, or already collected. Nothing
    /// was written.
    NotCollectable,
    /// The request is approved and uncollected, but the user the credential
    /// is minted for no longer exists — an admin deleted it after the caller
    /// read the request, withdrawing the access. Nothing was written.
    UserDeleted,
}

/// Outcome of `AuthStore::rotate_tokens`.
///
/// `AuthService::rotate_refresh_token` already rejects a wrong-kind,
/// already-revoked (per the row it fetched), or expired token before ever
/// calling `rotate_tokens` — so in the ordinary path the store only sees a
/// genuinely eligible row and reports `Rotated`. A non-`Rotated` result
/// means the row changed between that check and this call: concurrently
/// rotated (reuse — the caller must revoke the family), or concurrently
/// expired or revoked without a successor (not reuse — no revocation). The split matters because the two
/// layers must agree on the expiry boundary: a token expiring in the exact
/// same second as "now" stays eligible, matching `core::auth::is_expired`'s
/// own boundary (`expires_at < now`); only a strictly earlier `expires_at`
/// is `Ineligible`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotateOutcome {
    /// The old refresh token was revoked and both replacements inserted.
    Rotated,
    /// `old_id` is unknown, not a refresh token, expired, or revoked
    /// without ever having been rotated (no row names it as
    /// `rotated_from`) — not evidence of reuse; the caller must not revoke
    /// anything.
    Ineligible,
    /// `old_id` names a refresh token that is not expired, is already
    /// revoked, and has a rotation successor — reuse of a superseded token;
    /// the caller must revoke the whole family.
    AlreadyRotated,
}

/// A persisted bearer token/API key.
///
/// Only `secret_hash` (blake3) is ever stored — the plaintext secret is
/// shown once at mint time and never persisted (D1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthTokenRow {
    pub id: String,
    pub user_id: String,
    pub kind: TokenKind,
    pub secret_hash: String,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub revoked_at: Option<String>,
    pub created_at: String,
    /// Login-session family: the refresh chain plus every access token
    /// issued alongside it. Every refresh token minted from the same
    /// original login, and every access token minted together with one of
    /// them (`AuthService::issue_session`/`rotate_refresh_token`), shares a
    /// `family_id`; reuse of any revoked member revokes the whole family
    /// (D1).
    pub family_id: Option<String>,
    /// The token ID this one replaced via rotation, if any.
    pub rotated_from: Option<String>,
    /// For an API key: the session `family_id` active when it was minted,
    /// if any (`AuthService::issue_api_key_minted_by`). Lets reuse-detected
    /// family revocation also burn API keys minted while that session (or a
    /// key derived from it) was the caller's credential, closing the
    /// residual gap where a stolen session could mint a permanent key.
    /// `None` for keys minted with no session in scope (e.g.
    /// `issue_api_key`, invite redemption).
    pub minted_by_family: Option<String>,
    /// The OAuth client whose authorization-code exchange started this
    /// token's session, carried unchanged through every rotation. A refresh
    /// is honored only when it presents this same `client_id`
    /// (`AuthService::rotate_refresh_token`), so a refresh token lifted from
    /// one client cannot be redeemed as another. `None` for API keys, which
    /// no OAuth client obtains. References `oauth_clients(id)`: deleting the
    /// client deletes its tokens.
    pub client_id: Option<String>,
}

/// A persisted OAuth2 authorization code (RFC 6749 §4.1).
///
/// Single-use, bound at issue time to `client_id` + `redirect_uri` +
/// `code_challenge` (PKCE S256) so a code minted for one exchange can't be
/// replayed against a different client/redirect/verifier combination — see
/// `AuthService::redeem_auth_code`. Only `code_hash` (blake3) is ever
/// stored; the plaintext code is shown once, in the `Location` redirect from
/// `POST /authorize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthCodeRow {
    pub id: String,
    pub client_id: String,
    pub user_id: String,
    pub code_hash: String,
    pub code_challenge: String,
    pub code_challenge_method: String,
    pub redirect_uri: String,
    pub expires_at: String,
    pub consumed_at: Option<String>,
    pub created_at: String,
    /// The session family of the credential that authorized issuing this
    /// code (`AuthService::issue_auth_code`), i.e. its parent — `None` for
    /// the setup-code/bootstrap branch, which has no session ancestry.
    /// `AuthService::redeem_auth_code` hands this back so the session it
    /// creates (`AuthService::issue_session_for_code`) carries it forward
    /// as its own `minted_by_family`, letting reuse detection on the
    /// authorizing credential's family revoke this descendant session too.
    pub minted_by_family: Option<String>,
    /// The `family_id` of the session this code was redeemed into, recorded
    /// together with `consumed_at` (`AuthStore::consume_auth_code`) before
    /// that session's tokens are minted. Presenting the code again while it
    /// is still unexpired revokes that session's compromise closure
    /// (`AuthService::redeem_auth_code`): a replayed code means it leaked,
    /// and whoever redeemed it first may not be its rightful owner. `None`
    /// until consumed.
    pub issued_family_id: Option<String>,
}

/// A dynamically registered OAuth2 client (RFC 7591).
///
/// Public clients only (no `client_secret` is ever minted or stored, the
/// same policy that keeps every other credential here as a hash rather than
/// a plaintext secret) — `token_endpoint_auth_method`
/// is always `"none"` and is not persisted, since it never varies.
/// `redirect_uris` are matched **exactly** at `/authorize` time
/// (specs/05-surfaces.md §3.1): registered clients get no loopback-any-port
/// exception the way the built-in `localdb-cli` client does — see
/// `core::auth::client::validate_registration_redirect_uri`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthClientRow {
    pub id: String,
    pub client_name: Option<String>,
    /// The exact set of redirect URIs this client registered. Stored as a
    /// JSON array in the `oauth_clients.redirect_uris` column.
    pub redirect_uris: Vec<String>,
    pub created_at: String,
}

/// Outcome of `AuthStore::prune_and_create_oauth_client`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterClientOutcome {
    /// Room was found — by TTL pruning, by evicting the oldest unused
    /// dynamically registered client, or because there was already room —
    /// and `client` was inserted.
    Created,
    /// Every slot is held by a client with a completed authorization (or
    /// the built-in client, which never counts); nothing was inserted. Any
    /// pruning/eviction that did run still committed.
    CapReached,
}

/// Outcome of `AuthStore::redeem_open_invite_and_issue_code`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedeemAndIssueCodeOutcome {
    /// The invite's use was reserved, the user/grants/credential were
    /// created, `client_id` was confirmed to still exist, and `auth_code`
    /// was inserted — all in the same transaction.
    Issued,
    /// The invite was not eligible (exhausted, revoked, or expired as of
    /// this call) — mirrors `redeem_open_invite`'s `None`. Nothing
    /// committed.
    NotEligible,
    /// `client_id` is not `builtin_client_id` and has no row in
    /// `oauth_clients` — evicted, or never registered. Nothing committed:
    /// not even the invite's use.
    UnknownClient,
}

/// A store-id/user-id grant (D7). Normalized: one row per (store, user)
/// pair.
///
/// Keyed on the store's id, never its name: a store's id is minted once and
/// never reused, so deleting a store takes its grants with it and a store
/// later created under the same name is unreachable through them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreGrantRow {
    pub store_id: String,
    pub user_id: String,
    pub granted_by: String,
    pub created_at: String,
}

/// Whether redeeming an invite requires admin approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InviteMode {
    /// Redemption immediately creates a user — no approval step.
    Open,
    /// Redemption creates a pending `AccessRequestRow`; an admin must approve.
    Closed,
}

/// A persisted invite.
///
/// The full redeem/approve state machine lives in `AuthService`; this row
/// shape covers both `open` and `closed` modes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteRow {
    pub id: String,
    pub token_hash: String,
    pub mode: InviteMode,
    /// Ids of the stores granted to the resulting user on redemption,
    /// deduplicated and sorted. A store deleted after the invite was
    /// created drops out of this list; an invite whose stores are all gone
    /// still redeems, granting nothing.
    pub store_ids: Vec<String>,
    pub max_uses: u32,
    pub uses: u32,
    pub expires_at: Option<String>,
    pub revoked_at: Option<String>,
    pub created_by: String,
    pub created_at: String,
}

/// A store as reported in an output that lists stores — a grant, an
/// invite, a redemption, `/v1/auth/me`: its persisted id plus its current
/// name for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreRef {
    pub id: String,
    pub name: String,
}

/// Pair each of `ids` with its store's current name from `stores`, sorted
/// by name (then id), one ref per distinct store id — `stores` may name
/// the same row more than once (a caller resolving a request's repeated
/// store names), and a persisted grant or invite entry never does. An id
/// with no matching store — deleted between the read that produced `ids`
/// and the one that produced `stores` — is dropped rather than reported
/// under a name it no longer has. Pure, so `AuthService` stays free of
/// store I/O: callers fetch `stores` themselves.
pub fn resolve_store_refs(ids: &[String], stores: &[crate::backend::StoreRow]) -> Vec<StoreRef> {
    let mut refs: Vec<StoreRef> = stores
        .iter()
        .filter(|s| ids.contains(&s.id))
        .map(|s| StoreRef {
            id: s.id.clone(),
            name: s.name.clone(),
        })
        .collect();
    refs.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    refs.dedup_by(|a, b| a.id == b.id);
    refs
}

/// State of a pending access request against a `closed`-mode invite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessRequestState {
    Pending,
    Approved,
    Denied,
}

/// A request to redeem a `closed`-mode invite, awaiting admin approval.
///
/// `secret_hash`: the blake3 hash of the request secret minted at
/// redemption time (`AuthService::redeem_invite`) and shown once to the
/// requester then. That secret never becomes a credential itself — it only
/// proves the requester's identity on later `poll_request` calls.
/// `AuthService::poll_request` mints a *fresh* API key for the resulting
/// user the first time a poll observes the `Approved` state, so approval
/// alone never hands out a usable credential. `collected_at` guards the
/// "handed out exactly once" contract: `AuthStore::collect_access_request`
/// is the atomic consume-once gate `poll_request` uses, mirroring
/// `consume_auth_code`'s convention for the OAuth2 authorization code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessRequestRow {
    pub id: String,
    pub invite_id: String,
    pub requested_name: String,
    pub secret_hash: String,
    pub state: AccessRequestState,
    pub resulting_user_id: Option<String>,
    pub created_at: String,
    pub decided_at: Option<String>,
    pub collected_at: Option<String>,
}

/// Persistence seam for all auth policy state.
///
/// Implemented over libsql in `store-libsql`; `core` itself does no I/O
/// (D5). Object-safe so it can be boxed/`Arc`-shared across async tasks,
/// matching `RetrievalStore`'s conventions.
#[async_trait]
pub trait AuthStore: Send + Sync + 'static {
    // ------------------------------------------------------------------
    // Users
    // ------------------------------------------------------------------
    async fn create_user(&self, user: &UserRow) -> Result<(), Error>;
    async fn get_user(&self, id: &str) -> Result<Option<UserRow>, Error>;
    async fn get_user_by_name(&self, name: &str) -> Result<Option<UserRow>, Error>;
    async fn list_users(&self) -> Result<Vec<UserRow>, Error>;
    async fn update_user_role(&self, id: &str, role: Role) -> Result<(), Error>;
    async fn delete_user(&self, id: &str) -> Result<bool, Error>;
    /// Total user count — used by `AuthService`/callers that need a plain
    /// user census (specs/05-surfaces.md §3.1).
    async fn count_users(&self) -> Result<u64, Error>;
    /// Whether at least one `Role::Admin` user exists.
    ///
    /// The one-time setup-code bootstrap
    /// (`server::auth::generate_setup_code_if_needed`) must key off this, not
    /// `count_users() > 0` — a first user created without `--admin` (e.g.
    /// direct `localdb user add bob`) is a `Role::Member`, and suppressing
    /// the setup code on "any user exists" would leave the instance
    /// auth-enforced with zero admins and no way to create one via the API
    /// (every admin-management route requires an admin principal already).
    async fn admin_exists(&self) -> Result<bool, Error>;
    /// Pending first-admin setup; absence never implies an established admin needs recovery.
    async fn pending_bootstrap_user(&self) -> Result<Option<UserRow>, Error>;
    /// Atomically reuse the pending admin or create the first admin and its recovery marker.
    /// Reject with `Error::Unauthorized` when an established admin already exists. `user.name`
    /// is the *desired* name (`"admin"`); if a member already holds it, the stored user gets
    /// the first unused `"admin-2"`, `"admin-3"`, … variant instead (`first_unused_name`) —
    /// `users.name` is UNIQUE, so insisting on the literal name would make setup unable to
    /// complete.
    async fn begin_bootstrap(&self, user: &UserRow) -> Result<UserRow, Error>;
    async fn complete_bootstrap(&self, user_id: &str) -> Result<(), Error>;
    /// Atomically delete `id` unless it is currently the *sole* admin (D7's
    /// last-admin lockout guard): a single conditional `DELETE ... WHERE id
    /// = ? AND (role <> 'admin' OR (admin count) > 1)`, so two concurrent
    /// guarded deletes/demotes racing the same two-admin instance can never
    /// both succeed and leave zero admins. Returns `true` iff this call
    /// deleted the row; `false` covers both "unknown id" and "would have
    /// left zero admins" — `AuthService::delete_user` disambiguates the two
    /// for its error message via `is_last_admin`.
    async fn try_delete_user_unless_last_admin(&self, id: &str) -> Result<bool, Error>;
    /// Atomically demote `id` to `Role::Member` unless it is currently the
    /// sole admin — the demotion counterpart to
    /// `try_delete_user_unless_last_admin`, same conditional-UPDATE
    /// convention, but folding the idempotent "already a member" case into
    /// the same guarded statement too (`role = 'member' OR (admin count) >
    /// 1`) so every outcome comes from one write — no second, unguarded
    /// `update_user_role` call that a concurrent promote/demote could race
    /// into leaving zero admins. See [`DemoteOutcome`].
    async fn try_demote_user_unless_last_admin(&self, id: &str) -> Result<DemoteOutcome, Error>;

    // ------------------------------------------------------------------
    // Tokens
    // ------------------------------------------------------------------
    /// Insert `token`. Refuses with `Error::Unauthorized` — persisting
    /// nothing — if `token.family_id` or `token.minted_by_family` names a
    /// family already recorded as compromised (by a concurrent or prior
    /// `revoke_compromised_family` call). On `minted_by_family`, it is the
    /// atomic guard against minting a key or session from a credential
    /// whose session is revoked between an OAuth authorization and the
    /// token exchange that redeems it, or concurrently with a
    /// reuse-detected revocation racing the same insert. On `family_id`, it
    /// keeps a session from being minted at all once its own family was
    /// swept — the replay of an authorization code can sweep the family the
    /// code was consumed into before the exchange that consumed it inserts
    /// its tokens. `None` never matches. A `Some(client_id)`
    /// must name the built-in client or a row in `oauth_clients` (a foreign
    /// key in the real schema).
    async fn insert_token(&self, token: &AuthTokenRow) -> Result<(), Error>;
    /// Consume the old refresh token and insert both replacements atomically;
    /// errors leave all three rows unchanged. See [`RotateOutcome`] for what
    /// each non-`Rotated` outcome means and which one calls for revoking the
    /// family.
    async fn rotate_tokens(
        &self,
        old_id: &str,
        access: &AuthTokenRow,
        refresh: &AuthTokenRow,
    ) -> Result<RotateOutcome, Error>;
    async fn find_token_by_hash(&self, secret_hash: &str) -> Result<Option<AuthTokenRow>, Error>;
    /// Look up a token by its own ID (not its secret hash) — used by
    /// `DELETE /v1/keys/{id}` to resolve the owning user before checking
    /// "self or admin" (specs/05-surfaces.md §3.1), where the caller only
    /// has the token's ID, never its secret.
    async fn find_token(&self, id: &str) -> Result<Option<AuthTokenRow>, Error>;
    /// Whether any token names `id` as its `rotated_from` — i.e. the refresh
    /// token `id` was consumed by a rotation. Distinguishes reuse of a
    /// superseded refresh token (a successor exists) from presentation of
    /// one that was merely revoked (`/revoke`, logout, a family revoke),
    /// which never creates a successor.
    async fn has_rotation_successor(&self, id: &str) -> Result<bool, Error>;
    async fn revoke_token(&self, id: &str) -> Result<bool, Error>;
    /// Revoke every token sharing `family_id`. Called on explicit
    /// revocation (`AuthService::revoke_by_secret`'s refresh-token branch,
    /// RFC 7009 logout) — deliberately narrower than
    /// `revoke_compromised_family`: logout ends the session's own access
    /// and refresh tokens, never a key the user minted on purpose.
    async fn revoke_token_family(&self, family_id: &str) -> Result<u64, Error>;
    /// Revoke `family_id`'s entire *compromise closure*: `family_id`
    /// itself, plus the family of every token minted by a credential
    /// already in the closure, transitively — a chain of sessions created
    /// by authorizing one with another's credential, and the API keys
    /// minted under any of them, are all burned together. Every closure
    /// member is also durably recorded (so a token insert racing this call,
    /// or arriving later via an in-flight OAuth exchange, is refused by
    /// `insert_token` rather than slipping in after the sweep). Called on
    /// rotated-refresh-token reuse detection (D1); deliberately includes
    /// keys minted for other users by an admin whose own session was
    /// stolen, since the session itself is compromised either way.
    async fn revoke_compromised_family(&self, family_id: &str) -> Result<u64, Error>;
    async fn mark_token_used(&self, id: &str, used_at: &str) -> Result<(), Error>;
    async fn list_tokens_for_user(&self, user_id: &str) -> Result<Vec<AuthTokenRow>, Error>;

    // ------------------------------------------------------------------
    // OAuth2 authorization codes
    // ------------------------------------------------------------------
    async fn create_auth_code(&self, code: &AuthCodeRow) -> Result<(), Error>;
    async fn find_auth_code_by_hash(&self, code_hash: &str) -> Result<Option<AuthCodeRow>, Error>;
    /// Mark the code consumed iff it is not already consumed and has not
    /// expired (`expires_at >= now`, the same boundary as
    /// `token::is_expired`), recording `now` as its `consumed_at` and
    /// `family_id` as its `issued_family_id` in the same write. Returns
    /// `true` if this call consumed it, `false` if it was already consumed,
    /// expired, or unknown — this is the atomic "consume-once" guard against
    /// a concurrent-redemption race (see `AuthService::redeem_auth_code`).
    /// Implementations read `now` only once they hold the write (the
    /// writer, a write lock), so a code that expires while the caller waits
    /// for it is never redeemed.
    async fn consume_auth_code(&self, id: &str, family_id: &str) -> Result<bool, Error>;

    // ------------------------------------------------------------------
    // OAuth2 dynamic client registration (RFC 7591)
    // ------------------------------------------------------------------
    async fn create_oauth_client(&self, client: &OAuthClientRow) -> Result<(), Error>;
    async fn find_oauth_client(&self, id: &str) -> Result<Option<OAuthClientRow>, Error>;
    /// Make room for `client` and insert it, in one transaction so
    /// concurrent registrations can never together exceed
    /// `max_dynamic_clients` (specs/05-surfaces.md §3.1):
    ///
    /// 1. Prune dynamically registered clients that have never completed an
    ///    authorization — no row in `auth_codes` names them as `client_id`,
    ///    the earliest point in the OAuth2 flow this schema records client
    ///    activity at, earlier than a token ever being minted — and were
    ///    registered before `unused_before` (RFC 3339).
    /// 2. If the number of dynamically registered clients (every
    ///    `oauth_clients` row except `builtin_client_id`) is still at or
    ///    past `max_dynamic_clients`, evict exactly as many of the oldest
    ///    dynamically registered clients that have never completed an
    ///    authorization as it takes for the table to land at
    ///    `max_dynamic_clients` once the insert below adds one back —
    ///    regardless of their age. Ties on the whole-second `created_at`
    ///    are broken by `id`, a ULID strictly increasing within the
    ///    process, so same-second registrations are evicted in
    ///    registration order. An unauthenticated caller that fills
    ///    every slot with fresh registrations must not be able to lock out
    ///    every other registration attempt until those rows age past
    ///    `unused_before` on their own. A client that registered but has
    ///    not yet started authorization can be evicted this way and must
    ///    register again.
    /// 3. If fewer unused dynamically registered clients exist than the
    ///    number needed, every remaining slot is held by a client with a
    ///    completed authorization (or the built-in client, which never
    ///    counts and is never pruned or evicted) — refusing after
    ///    destroying some of those registrations would be worse than
    ///    refusing outright, so this evicts nothing at all and returns
    ///    [`RegisterClientOutcome::CapReached`] without inserting anything.
    ///
    /// Steps 1-3 commit as one transaction. Pruning and eviction commit even
    /// when the outcome is still `CapReached`.
    async fn prune_and_create_oauth_client(
        &self,
        client: &OAuthClientRow,
        builtin_client_id: &str,
        unused_before: &str,
        max_dynamic_clients: u64,
    ) -> Result<RegisterClientOutcome, Error>;

    // ------------------------------------------------------------------
    // Grants
    // ------------------------------------------------------------------
    async fn grant_store(&self, grant: &StoreGrantRow) -> Result<(), Error>;
    async fn revoke_store_grant(&self, store_id: &str, user_id: &str) -> Result<bool, Error>;
    async fn list_grants_for_user(&self, user_id: &str) -> Result<Vec<StoreGrantRow>, Error>;
    async fn list_grants_for_store(&self, store_id: &str) -> Result<Vec<StoreGrantRow>, Error>;

    // ------------------------------------------------------------------
    // Invites + access requests
    // ------------------------------------------------------------------
    /// Persist `invite` together with one store entry per distinct id in
    /// `invite.store_ids`, as one write. Reads return those ids
    /// deduplicated and sorted.
    async fn create_invite(&self, invite: &InviteRow) -> Result<(), Error>;
    async fn find_invite_by_hash(&self, token_hash: &str) -> Result<Option<InviteRow>, Error>;
    async fn find_invite(&self, id: &str) -> Result<Option<InviteRow>, Error>;
    async fn list_invites(&self) -> Result<Vec<InviteRow>, Error>;
    async fn revoke_invite(&self, id: &str) -> Result<bool, Error>;
    /// Atomically reserve one use against `max_uses` (D9) and commit an
    /// `open`-mode redemption's entire mint — creating `user`, granting it
    /// every store the invite still names (`granted_by` the invite's
    /// creator, `created_at` the user's own), and inserting the freshly
    /// minted API-key `credential` — as one transaction. The grants are
    /// copied from the invite's own store entries inside that transaction,
    /// so a store deleted since the caller read the invite simply drops out
    /// instead of failing the write. Modelled on `approve_access_request`.
    /// Returns the ids of the stores granted, sorted, as read inside that
    /// transaction — so a caller holding the show-once credential needs no
    /// further read after the commit, where a failure would lose the key
    /// while the invite's use stays spent. `None` if the invite is no
    /// longer eligible (exhausted, revoked, or expired as of this call); any
    /// other failure (most commonly `user`'s name colliding with
    /// `create_user`'s UNIQUE constraint) rolls the whole transaction back,
    /// so a redemption that doesn't commit never burns a use either way —
    /// there is nothing to release.
    async fn redeem_open_invite(
        &self,
        invite_id: &str,
        user: &UserRow,
        credential: &AuthTokenRow,
    ) -> Result<Option<Vec<String>>, Error>;
    /// Like `redeem_open_invite`, but for the OAuth consent page's invite
    /// branch (`server::auth::oauth::handle_invite_authorize`) only:
    /// additionally confirms `client_id` still names a row in
    /// `oauth_clients` (exempting `builtin_client_id`, which never has one)
    /// and inserts `auth_code` — all as one transaction with the mint.
    ///
    /// This closes a race a separate `redeem_open_invite` call followed by
    /// a separate authorization-code insert cannot: a concurrent
    /// registration at the dynamic-client cap
    /// (`prune_and_create_oauth_client`'s eviction) can remove `client_id`
    /// between those two calls, after the mint already committed — burning
    /// the invite's use and creating the user for an authorization that can
    /// never complete, since the code insert then fails its own foreign
    /// key. Checking the client's existence inside the same transaction as
    /// the mint closes that window: either both commit together or neither
    /// does.
    async fn redeem_open_invite_and_issue_code(
        &self,
        invite_id: &str,
        user: &UserRow,
        credential: &AuthTokenRow,
        builtin_client_id: &str,
        auth_code: &AuthCodeRow,
    ) -> Result<RedeemAndIssueCodeOutcome, Error>;
    /// The `closed`-mode counterpart to `redeem_open_invite`: atomically
    /// reserves a use and files `request` together. Returns `false` under
    /// the same eligibility conditions `redeem_open_invite` returns `None`
    /// under.
    async fn redeem_closed_invite(
        &self,
        invite_id: &str,
        request: &AccessRequestRow,
    ) -> Result<bool, Error>;

    /// Create the user, grant it every store the request's invite still
    /// names (the same rows `redeem_open_invite` writes), and approve a
    /// still-pending request, in one transaction.
    async fn approve_access_request(&self, id: &str, user: &UserRow) -> Result<bool, Error>;
    async fn create_access_request(&self, req: &AccessRequestRow) -> Result<(), Error>;
    async fn find_access_request(&self, id: &str) -> Result<Option<AccessRequestRow>, Error>;
    async fn list_access_requests_for_invite(
        &self,
        invite_id: &str,
    ) -> Result<Vec<AccessRequestRow>, Error>;
    /// Every access request across every invite, newest-created last — backs
    /// `GET /v1/invites/requests`. Small admin-facing surface (no
    /// pagination): the number of pending/decided join requests is expected
    /// to be tiny relative to, say, chunk counts.
    async fn list_access_requests(&self) -> Result<Vec<AccessRequestRow>, Error>;
    /// Atomically transition a pending access request to a terminal
    /// decision (`Approved` or `Denied`), iff it is currently `Pending`: a
    /// single conditional `UPDATE ... WHERE id = ? AND state = 'pending'`
    /// (same single-condition-in-the-WHERE-clause convention as
    /// `collect_access_request`). Returns `true` iff this call performed the
    /// transition; `false` means the request was unknown or already decided
    /// (by a concurrent approve/deny), in which case the caller must not
    /// treat its own decision as having taken effect — see
    /// `AuthService::approve_request` and `AuthService::deny_request`.
    async fn try_decide_access_request(
        &self,
        id: &str,
        state: AccessRequestState,
        resulting_user_id: Option<&str>,
        decided_at: &str,
    ) -> Result<bool, Error>;
    /// Atomically mark an `Approved` access request's credential as
    /// collected, iff it hasn't been already (the "handed out exactly once"
    /// contract — mirrors `consume_auth_code`'s single-use guard), and
    /// insert the freshly minted `credential` together as one transaction —
    /// modelled on `approve_access_request`. Returns `Collected` only if
    /// this call performed the transition and the insert;
    /// `NotCollectable` if the request is unknown, not yet approved, or
    /// already collected; `UserDeleted` if it is collectable but its
    /// `resulting_user_id` is NULL (the approved user was deleted), read
    /// inside the same transaction so a user deleted after the caller read
    /// the request never fails the insert half-way. A `credential.user_id`
    /// other than the request's `resulting_user_id` is an `Internal` error.
    /// On any refusal `credential` was never persisted and the request is
    /// untouched.
    async fn collect_access_request(
        &self,
        id: &str,
        collected_at: &str,
        credential: &AuthTokenRow,
    ) -> Result<CollectOutcome, Error>;
}

// ---------------------------------------------------------------------------
// FakeAuthStore — in-memory AuthStore for core unit tests.
// ---------------------------------------------------------------------------

/// An in-memory `AuthStore` for use in tests (mirrors `core::store::FakeStore`).
#[cfg(any(test, feature = "test-support"))]
mod fake;
#[cfg(any(test, feature = "test-support"))]
pub use fake::FakeAuthStore;

#[cfg(test)]
mod tests;

/// Runs the shared `AuthStore` contract suite (`crate::auth::contract`)
/// against `FakeAuthStore` — see that module's doc comment.
#[cfg(test)]
mod contract_tests;
