use super::*;

mod access_requests;
mod auth_codes;
mod bootstrap;
mod clients;
mod grants;
mod invites;
mod tokens;
mod users;

#[derive(Default)]
struct FakeAuthStoreInner {
    users: Vec<UserRow>,
    pending_bootstrap: Option<String>,
    tokens: Vec<AuthTokenRow>,
    auth_codes: Vec<AuthCodeRow>,
    oauth_clients: Vec<OAuthClientRow>,
    grants: Vec<StoreGrantRow>,
    invites: Vec<InviteRow>,
    access_requests: Vec<AccessRequestRow>,
    /// Test-only hook (see `FakeAuthStore::poison_next_revoke`): token IDs
    /// whose *next* `revoke_token` call should report "lost the race"
    /// (`false`) without touching `revoked_at`.
    poisoned_revokes: std::collections::HashSet<String>,
    /// Test-only hook (see `FakeAuthStore::poison_next_decide`): access
    /// request IDs whose *next* `try_decide_access_request` call should
    /// report "lost the race" (`false`) without touching `state`.
    poisoned_decides: std::collections::HashSet<String>,
    /// Test-only hook (see `FakeAuthStore::poison_next_collect`): access
    /// request IDs whose *next* `collect_access_request` call should
    /// report "lost the race" (`false`) without touching `collected_at`.
    poisoned_collects: std::collections::HashSet<String>,
    /// Test-only hook (see `FakeAuthStore::poison_next_insert_token`): when
    /// `true`, the *next* `insert_token` call fails instead of persisting —
    /// simulates a transient store failure partway through a multi-step
    /// mint, for testing how a redemption's own partial-mint guards react.
    poison_next_insert_token: bool,
    /// Test-only hook (see `FakeAuthStore::poison_next_find_oauth_client`):
    /// when `true`, the *next* `find_oauth_client` call fails instead of
    /// looking up the row — simulates a transient store failure behind
    /// `AuthService::is_known_client`/`validate_client_redirect_uri`.
    poison_next_find_oauth_client: bool,
    /// Test-only hook (see `FakeAuthStore::poison_next_list_grants_for_user`):
    /// when `true`, the *next* `list_grants_for_user` call fails.
    poison_next_list_grants_for_user: bool,
    /// Test-only hook (see `FakeAuthStore::evict_oauth_client_after_finds`):
    /// a client id and how many more `find_oauth_client` lookups of it still
    /// see its row before it is removed.
    evict_oauth_client_after_finds: Option<(String, usize)>,
    /// Every family ever recorded as compromised by `revoke_compromised_family`
    /// (mirrors the real store's `auth_compromised_families` table): a token
    /// insert naming one of these as its `family_id` or `minted_by_family`
    /// is refused, even after the sweep that populated it has finished.
    compromised_families: std::collections::HashSet<String>,
}

pub struct FakeAuthStore {
    inner: tokio::sync::RwLock<FakeAuthStoreInner>,
}

impl FakeAuthStore {
    /// Deterministically simulate losing the atomic-revoke race in
    /// `AuthService::rotate_refresh_token`: the *next* `revoke_token(id)`
    /// call will return `false` (as if a concurrent caller's own
    /// conditional `UPDATE ... WHERE revoked_at IS NULL` had already run
    /// between this call's token fetch and its own revoke attempt) without
    /// marking the row revoked itself. True concurrent interleaving is hard
    /// to reproduce deterministically in a single-threaded unit test; this
    /// hook pins the resulting "revoke returned false" branch directly.
    pub async fn poison_next_revoke(&self, id: &str) {
        self.inner
            .write()
            .await
            .poisoned_revokes
            .insert(id.to_string());
    }

    /// Deterministically simulate losing the atomic decision race in
    /// `AuthService::approve_request`/`deny_request`: the *next*
    /// `try_decide_access_request(id, ..)` call will return `false` (as if a
    /// concurrent approve/deny had already transitioned the request out of
    /// `Pending`) without touching the row itself.
    pub async fn poison_next_decide(&self, id: &str) {
        self.inner
            .write()
            .await
            .poisoned_decides
            .insert(id.to_string());
    }

    /// Deterministically simulate losing the atomic collect race in
    /// `AuthService::poll_request`: the *next* `collect_access_request(id,
    /// ..)` call will return `false` (as if a concurrent poll had already
    /// collected first) without touching `collected_at` or minting
    /// anything.
    pub async fn poison_next_collect(&self, id: &str) {
        self.inner
            .write()
            .await
            .poisoned_collects
            .insert(id.to_string());
    }

    /// Deterministically simulate a transient store failure partway through
    /// a multi-step mint: the *next* `insert_token` call fails instead of
    /// persisting a row, so `AuthService::issue_api_key` (and anything built
    /// on it, e.g. `mint_open_invite_redemption`/`poll_request`) returns an
    /// error without having minted anything.
    pub async fn poison_next_insert_token(&self) {
        self.inner.write().await.poison_next_insert_token = true;
    }

    /// Deterministically simulate a transient store failure behind a
    /// client-id/redirect-uri lookup: the *next* `find_oauth_client` call
    /// returns `Error::Internal` instead of a row, so
    /// `AuthService::is_known_client`/`validate_client_redirect_uri` (and the
    /// `/authorize`/`/token` handlers built on them) see a genuine store
    /// error rather than "not found".
    pub async fn poison_next_find_oauth_client(&self) {
        self.inner.write().await.poison_next_find_oauth_client = true;
    }

    /// Deterministically simulate a transient store failure on a grant
    /// read: the *next* `list_grants_for_user` call returns
    /// `Error::Internal` instead of the user's grants.
    pub async fn poison_next_list_grants_for_user(&self) {
        self.inner.write().await.poison_next_list_grants_for_user = true;
    }

    /// Deterministically simulate a concurrent registration evicting client
    /// `id` partway through a request: the next `finds` lookups of `id`
    /// (`find_oauth_client`) still see its row, which is removed right
    /// after the last of them, together with its authorization codes. `finds = 1` evicts it between
    /// `AuthService::is_known_client` and `validate_client_redirect_uri`;
    /// `finds = 2` evicts it after both, before an authorization-code
    /// insert, which then fails as the real foreign key does.
    pub async fn evict_oauth_client_after_finds(&self, id: &str, finds: usize) {
        self.inner.write().await.evict_oauth_client_after_finds = Some((id.to_string(), finds));
    }

    /// Simulate deleting the store with id `store_id`: remove what the real
    /// schema's `ON DELETE CASCADE` foreign keys to `stores(id)` remove —
    /// every grant on it, and its entry in every invite. The fake keeps no
    /// `stores` table of its own, so this is the only way a case can show
    /// what a store deletion does to auth state.
    pub async fn drop_store(&self, store_id: &str) {
        let mut inner = self.inner.write().await;
        inner.grants.retain(|g| g.store_id != store_id);
        for invite in inner.invites.iter_mut() {
            invite.store_ids.retain(|id| id != store_id);
        }
    }

    pub fn new() -> Self {
        Self {
            inner: tokio::sync::RwLock::new(FakeAuthStoreInner::default()),
        }
    }
}

impl Default for FakeAuthStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether any user already holds `name` — the UNIQUE-name check shared by
/// every mutation that creates or renames a user (`begin_bootstrap`,
/// `create_user`, `approve_access_request`, `redeem_open_invite`).
fn name_taken(users: &[UserRow], name: &str) -> bool {
    users.iter().any(|u| u.name == name)
}

/// The index of `invite_id` in `invites`, iff it still has a use to spend
/// (not exhausted, revoked, or expired) — the eligibility check
/// `redeem_open_invite`/`redeem_closed_invite` run before reserving a use.
fn invite_use_index_if_eligible(invites: &[InviteRow], invite_id: &str) -> Option<usize> {
    invites.iter().position(|i| {
        i.id == invite_id
            && i.uses < i.max_uses
            && i.revoked_at.is_none()
            && !i.expires_at.as_deref().is_some_and(crate::auth::is_expired)
    })
}

/// Delete `id` from `inner.users` and cascade the cleanup the real schema
/// performs via FK constraints (`store-libsql/src/schema.rs`): tokens,
/// store grants, and OAuth authorization codes are all `ON DELETE CASCADE`
/// (removed outright), and `access_requests.resulting_user_id` is
/// `ON DELETE SET NULL`. Shared by the plain `delete_user` and the guarded
/// `try_delete_user_unless_last_admin` so both report the same cascaded
/// state to callers relying on it (e.g. the compensating deletes in
/// `AuthService::approve_request`/`mint_open_invite_redemption`).
fn delete_user_and_cascade(inner: &mut FakeAuthStoreInner, id: &str) -> bool {
    let before = inner.users.len();
    inner.users.retain(|u| u.id != id);
    let deleted = inner.users.len() != before;
    if deleted {
        if inner.pending_bootstrap.as_deref() == Some(id) {
            inner.pending_bootstrap = None;
        }
        inner.tokens.retain(|t| t.user_id != id);
        inner.grants.retain(|g| g.user_id != id);
        // Mirrors the real schema's `auth_codes.user_id ... ON DELETE
        // CASCADE`: a code issued to the deleted user is removed outright,
        // not left behind as a dangling "used" marker for whatever client
        // it named — `prune_and_create_oauth_client`'s eviction depends on
        // `auth_codes` to decide which clients are unused, so leaving these
        // rows behind would make a client prunable in libsql but not here.
        inner.auth_codes.retain(|c| c.user_id != id);
        for r in inner.access_requests.iter_mut() {
            if r.resulting_user_id.as_deref() == Some(id) {
                r.resulting_user_id = None;
            }
        }
    }
    deleted
}

#[async_trait]
impl AuthStore for FakeAuthStore {
    async fn pending_bootstrap_user(&self) -> Result<Option<UserRow>, Error> {
        let inner = self.inner.read().await;
        bootstrap::pending_bootstrap_user(&inner)
    }

    async fn begin_bootstrap(&self, user: &UserRow) -> Result<UserRow, Error> {
        let mut inner = self.inner.write().await;
        bootstrap::begin_bootstrap(&mut inner, user)
    }

    async fn complete_bootstrap(&self, user_id: &str) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        bootstrap::complete_bootstrap(&mut inner, user_id)
    }

    async fn rotate_tokens(
        &self,
        old_id: &str,
        access: &AuthTokenRow,
        refresh: &AuthTokenRow,
    ) -> Result<RotateOutcome, Error> {
        let mut inner = self.inner.write().await;
        tokens::rotate_tokens(&mut inner, old_id, access, refresh)
    }

    async fn approve_access_request(&self, id: &str, user: &UserRow) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        access_requests::approve_access_request(&mut inner, id, user)
    }

    async fn create_user(&self, user: &UserRow) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        users::create_user(&mut inner, user)
    }

    async fn get_user(&self, id: &str) -> Result<Option<UserRow>, Error> {
        let inner = self.inner.read().await;
        users::get_user(&inner, id)
    }

    async fn get_user_by_name(&self, name: &str) -> Result<Option<UserRow>, Error> {
        let inner = self.inner.read().await;
        users::get_user_by_name(&inner, name)
    }

    async fn list_users(&self) -> Result<Vec<UserRow>, Error> {
        let inner = self.inner.read().await;
        users::list_users(&inner)
    }

    async fn update_user_role(&self, id: &str, role: Role) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        users::update_user_role(&mut inner, id, role)
    }

    async fn delete_user(&self, id: &str) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        users::delete_user(&mut inner, id)
    }

    async fn count_users(&self) -> Result<u64, Error> {
        let inner = self.inner.read().await;
        users::count_users(&inner)
    }

    async fn admin_exists(&self) -> Result<bool, Error> {
        let inner = self.inner.read().await;
        users::admin_exists(&inner)
    }

    async fn try_delete_user_unless_last_admin(&self, id: &str) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        users::try_delete_user_unless_last_admin(&mut inner, id)
    }

    async fn try_demote_user_unless_last_admin(&self, id: &str) -> Result<DemoteOutcome, Error> {
        let mut inner = self.inner.write().await;
        users::try_demote_user_unless_last_admin(&mut inner, id)
    }

    async fn insert_token(&self, token: &AuthTokenRow) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        tokens::insert_token(&mut inner, token)
    }

    async fn find_token_by_hash(&self, secret_hash: &str) -> Result<Option<AuthTokenRow>, Error> {
        let inner = self.inner.read().await;
        tokens::find_token_by_hash(&inner, secret_hash)
    }

    async fn find_token(&self, id: &str) -> Result<Option<AuthTokenRow>, Error> {
        let inner = self.inner.read().await;
        tokens::find_token(&inner, id)
    }

    async fn has_rotation_successor(&self, id: &str) -> Result<bool, Error> {
        let inner = self.inner.read().await;
        tokens::has_rotation_successor(&inner, id)
    }

    async fn revoke_token(&self, id: &str) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        tokens::revoke_token(&mut inner, id)
    }

    async fn revoke_token_family(&self, family_id: &str) -> Result<u64, Error> {
        let mut inner = self.inner.write().await;
        tokens::revoke_token_family(&mut inner, family_id)
    }

    async fn revoke_compromised_family(&self, family_id: &str) -> Result<u64, Error> {
        let mut inner = self.inner.write().await;
        tokens::revoke_compromised_family(&mut inner, family_id)
    }

    async fn mark_token_used(&self, id: &str, used_at: &str) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        tokens::mark_token_used(&mut inner, id, used_at)
    }

    async fn list_tokens_for_user(&self, user_id: &str) -> Result<Vec<AuthTokenRow>, Error> {
        let inner = self.inner.read().await;
        tokens::list_tokens_for_user(&inner, user_id)
    }

    async fn create_auth_code(&self, code: &AuthCodeRow) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        auth_codes::create_auth_code(&mut inner, code)
    }

    async fn find_auth_code_by_hash(&self, code_hash: &str) -> Result<Option<AuthCodeRow>, Error> {
        let inner = self.inner.read().await;
        auth_codes::find_auth_code_by_hash(&inner, code_hash)
    }

    async fn consume_auth_code(&self, id: &str, family_id: &str) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        auth_codes::consume_auth_code(&mut inner, id, family_id)
    }

    async fn create_oauth_client(&self, client: &OAuthClientRow) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        clients::create_oauth_client(&mut inner, client)
    }

    async fn find_oauth_client(&self, id: &str) -> Result<Option<OAuthClientRow>, Error> {
        let mut inner = self.inner.write().await;
        clients::find_oauth_client(&mut inner, id)
    }

    async fn prune_and_create_oauth_client(
        &self,
        client: &OAuthClientRow,
        builtin_client_id: &str,
        unused_before: &str,
        max_dynamic_clients: u64,
    ) -> Result<RegisterClientOutcome, Error> {
        let mut inner = self.inner.write().await;
        clients::prune_and_create_oauth_client(
            &mut inner,
            client,
            builtin_client_id,
            unused_before,
            max_dynamic_clients,
        )
    }

    async fn grant_store(&self, grant: &StoreGrantRow) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        grants::grant_store(&mut inner, grant)
    }

    async fn revoke_store_grant(&self, store_id: &str, user_id: &str) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        grants::revoke_store_grant(&mut inner, store_id, user_id)
    }

    async fn list_grants_for_user(&self, user_id: &str) -> Result<Vec<StoreGrantRow>, Error> {
        let mut inner = self.inner.write().await;
        if std::mem::take(&mut inner.poison_next_list_grants_for_user) {
            return Err(Error::Internal {
                message: "poisoned list_grants_for_user: simulated store failure".to_string(),
                correlation_id: "fake_auth_store_poison_list_grants_for_user".to_string(),
            });
        }
        grants::list_grants_for_user(&inner, user_id)
    }

    async fn list_grants_for_store(&self, store_id: &str) -> Result<Vec<StoreGrantRow>, Error> {
        let inner = self.inner.read().await;
        grants::list_grants_for_store(&inner, store_id)
    }

    async fn create_invite(&self, invite: &InviteRow) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        invites::create_invite(&mut inner, invite)
    }

    async fn find_invite_by_hash(&self, token_hash: &str) -> Result<Option<InviteRow>, Error> {
        let inner = self.inner.read().await;
        invites::find_invite_by_hash(&inner, token_hash)
    }

    async fn find_invite(&self, id: &str) -> Result<Option<InviteRow>, Error> {
        let inner = self.inner.read().await;
        invites::find_invite(&inner, id)
    }

    async fn list_invites(&self) -> Result<Vec<InviteRow>, Error> {
        let inner = self.inner.read().await;
        invites::list_invites(&inner)
    }

    async fn revoke_invite(&self, id: &str) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        invites::revoke_invite(&mut inner, id)
    }

    async fn redeem_open_invite(
        &self,
        invite_id: &str,
        user: &UserRow,
        credential: &AuthTokenRow,
    ) -> Result<Option<Vec<String>>, Error> {
        let mut inner = self.inner.write().await;
        invites::redeem_open_invite(&mut inner, invite_id, user, credential)
    }

    async fn redeem_open_invite_and_issue_code(
        &self,
        invite_id: &str,
        user: &UserRow,
        credential: &AuthTokenRow,
        builtin_client_id: &str,
        auth_code: &AuthCodeRow,
    ) -> Result<RedeemAndIssueCodeOutcome, Error> {
        let mut inner = self.inner.write().await;
        invites::redeem_open_invite_and_issue_code(
            &mut inner,
            invite_id,
            user,
            credential,
            builtin_client_id,
            auth_code,
        )
    }

    async fn redeem_closed_invite(
        &self,
        invite_id: &str,
        request: &AccessRequestRow,
    ) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        invites::redeem_closed_invite(&mut inner, invite_id, request)
    }

    async fn create_access_request(&self, req: &AccessRequestRow) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        access_requests::create_access_request(&mut inner, req)
    }

    async fn find_access_request(&self, id: &str) -> Result<Option<AccessRequestRow>, Error> {
        let inner = self.inner.read().await;
        access_requests::find_access_request(&inner, id)
    }

    async fn list_access_requests_for_invite(
        &self,
        invite_id: &str,
    ) -> Result<Vec<AccessRequestRow>, Error> {
        let inner = self.inner.read().await;
        access_requests::list_access_requests_for_invite(&inner, invite_id)
    }

    async fn list_access_requests(&self) -> Result<Vec<AccessRequestRow>, Error> {
        let inner = self.inner.read().await;
        access_requests::list_access_requests(&inner)
    }

    async fn try_decide_access_request(
        &self,
        id: &str,
        state: AccessRequestState,
        resulting_user_id: Option<&str>,
        decided_at: &str,
    ) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        access_requests::try_decide_access_request(
            &mut inner,
            id,
            state,
            resulting_user_id,
            decided_at,
        )
    }

    async fn collect_access_request(
        &self,
        id: &str,
        collected_at: &str,
        credential: &AuthTokenRow,
    ) -> Result<CollectOutcome, Error> {
        let mut inner = self.inner.write().await;
        access_requests::collect_access_request(&mut inner, id, collected_at, credential)
    }
}
