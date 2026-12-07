use super::*;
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
    /// Test-only hook (see `FakeAuthStore::evict_oauth_client_after_finds`):
    /// a client id and how many more `find_oauth_client` lookups of it still
    /// see its row before it is removed.
    evict_oauth_client_after_finds: Option<(String, usize)>,
    /// Every family ever recorded as compromised by `revoke_compromised_family`
    /// (mirrors the real store's `auth_compromised_families` table): a token
    /// insert naming one of these as `minted_by_family` is refused, even
    /// after the sweep that populated it has finished.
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
        Ok(inner
            .users
            .iter()
            .find(|u| Some(&u.id) == inner.pending_bootstrap.as_ref() && u.role == Role::Admin)
            .cloned())
    }
    async fn begin_bootstrap(&self, user: &UserRow) -> Result<UserRow, Error> {
        let mut inner = self.inner.write().await;
        if let Some(pending) = inner
            .users
            .iter()
            .find(|u| Some(&u.id) == inner.pending_bootstrap.as_ref() && u.role == Role::Admin)
        {
            return Ok(pending.clone());
        }
        if inner.users.iter().any(|u| u.role == Role::Admin) {
            return Err(Error::Unauthorized {
                message: "setup is already complete".into(),
            });
        }
        let name = crate::auth::first_unused_name(&user.name, |n| name_taken(&inner.users, n));
        let user = UserRow {
            name,
            ..user.clone()
        };
        inner.users.push(user.clone());
        inner.pending_bootstrap = Some(user.id.clone());
        Ok(user)
    }
    async fn complete_bootstrap(&self, user_id: &str) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        if inner.pending_bootstrap.as_deref() == Some(user_id) {
            inner.pending_bootstrap = None;
        }
        Ok(())
    }
    async fn rotate_tokens(
        &self,
        old_id: &str,
        access: &AuthTokenRow,
        refresh: &AuthTokenRow,
    ) -> Result<RotateOutcome, Error> {
        let mut inner = self.inner.write().await;
        if inner.poisoned_revokes.remove(old_id) {
            // Simulates a concurrent caller having already rotated this
            // token away — reuse, not mere ineligibility.
            return Ok(RotateOutcome::AlreadyRotated);
        }
        let Some(found) = inner.tokens.iter().position(|t| t.id == old_id) else {
            return Ok(RotateOutcome::Ineligible);
        };
        let row = &inner.tokens[found];
        let expired = row
            .expires_at
            .as_deref()
            .is_some_and(crate::auth::is_expired);
        if row.kind != TokenKind::Refresh || expired {
            return Ok(RotateOutcome::Ineligible);
        }
        if row.revoked_at.is_some() {
            let superseded = inner
                .tokens
                .iter()
                .any(|t| t.rotated_from.as_deref() == Some(old_id));
            return Ok(if superseded {
                RotateOutcome::AlreadyRotated
            } else {
                RotateOutcome::Ineligible
            });
        }
        if inner.poison_next_insert_token {
            inner.poison_next_insert_token = false;
            return Err(Error::Internal {
                message: "simulated token insert failure".into(),
                correlation_id: "fake_rotate_tokens".into(),
            });
        }
        // Mirrors the real store's conditional insert: a rotation whose new
        // rows inherit a `minted_by_family` that was compromised in the
        // meantime must not mint anything, even though the old refresh row
        // above is eligible to revoke.
        if let Some(parent) = &refresh.minted_by_family {
            if inner.compromised_families.contains(parent) {
                return Err(Error::Unauthorized {
                    message: "session revoked".to_string(),
                });
            }
        }
        inner.tokens[found].revoked_at = Some(crate::auth::rfc3339_from_now(0));
        inner.tokens.extend([refresh.clone(), access.clone()]);
        Ok(RotateOutcome::Rotated)
    }
    async fn approve_access_request(
        &self,
        id: &str,
        user: &UserRow,
        grants: &[StoreGrantRow],
    ) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        if inner.poisoned_decides.remove(id) {
            return Ok(false);
        }
        let Some(index) = inner
            .access_requests
            .iter()
            .position(|r| r.id == id && r.state == AccessRequestState::Pending)
        else {
            return Ok(false);
        };
        if name_taken(&inner.users, &user.name) {
            return Err(Error::InvalidRequest {
                message: format!("user '{}' already exists", user.name),
            });
        }
        inner.users.push(user.clone());
        inner.grants.extend_from_slice(grants);
        let request = &mut inner.access_requests[index];
        request.state = AccessRequestState::Approved;
        request.resulting_user_id = Some(user.id.clone());
        request.decided_at = Some(user.created_at.clone());
        Ok(true)
    }

    async fn create_user(&self, user: &UserRow) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        if name_taken(&inner.users, &user.name) {
            return Err(Error::InvalidRequest {
                message: format!("user '{}' already exists", user.name),
            });
        }
        inner.users.push(user.clone());
        Ok(())
    }

    async fn get_user(&self, id: &str) -> Result<Option<UserRow>, Error> {
        Ok(self
            .inner
            .read()
            .await
            .users
            .iter()
            .find(|u| u.id == id)
            .cloned())
    }

    async fn get_user_by_name(&self, name: &str) -> Result<Option<UserRow>, Error> {
        Ok(self
            .inner
            .read()
            .await
            .users
            .iter()
            .find(|u| u.name == name)
            .cloned())
    }

    async fn list_users(&self) -> Result<Vec<UserRow>, Error> {
        Ok(self.inner.read().await.users.clone())
    }

    async fn update_user_role(&self, id: &str, role: Role) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        match inner.users.iter_mut().find(|u| u.id == id) {
            Some(u) => {
                u.role = role;
                Ok(())
            }
            None => Err(Error::InvalidRequest {
                message: format!("user '{id}' not found"),
            }),
        }
    }

    async fn delete_user(&self, id: &str) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        let deleted = delete_user_and_cascade(&mut inner, id);
        Ok(deleted)
    }

    async fn count_users(&self) -> Result<u64, Error> {
        Ok(self.inner.read().await.users.len() as u64)
    }

    async fn admin_exists(&self) -> Result<bool, Error> {
        Ok(self
            .inner
            .read()
            .await
            .users
            .iter()
            .any(|u| u.role == Role::Admin))
    }

    async fn try_delete_user_unless_last_admin(&self, id: &str) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        let target_is_admin = inner
            .users
            .iter()
            .any(|u| u.id == id && u.role == Role::Admin);
        if target_is_admin {
            let admin_count = inner.users.iter().filter(|u| u.role == Role::Admin).count();
            if admin_count <= 1 {
                // Would drop admins to zero — refuse, matching the atomic
                // libsql guard `DELETE ... WHERE role <> 'admin' OR (admin
                // count) > 1`.
                return Ok(false);
            }
        }
        Ok(delete_user_and_cascade(&mut inner, id))
    }

    async fn try_demote_user_unless_last_admin(&self, id: &str) -> Result<DemoteOutcome, Error> {
        let mut inner = self.inner.write().await;
        let admin_count = inner.users.iter().filter(|u| u.role == Role::Admin).count();
        match inner.users.iter_mut().find(|u| u.id == id) {
            None => Ok(DemoteOutcome::NotFound),
            Some(u) if u.role == Role::Member => Ok(DemoteOutcome::Done),
            Some(u) if admin_count > 1 => {
                u.role = Role::Member;
                Ok(DemoteOutcome::Done)
            }
            Some(_) => Ok(DemoteOutcome::LastAdmin),
        }
    }

    async fn insert_token(&self, token: &AuthTokenRow) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        if inner.poison_next_insert_token {
            inner.poison_next_insert_token = false;
            return Err(Error::Internal {
                message: "poisoned insert_token: simulated store failure".to_string(),
                correlation_id: "fake_auth_store_poison_insert_token".to_string(),
            });
        }
        if let Some(parent) = &token.minted_by_family {
            if inner.compromised_families.contains(parent) {
                return Err(Error::Unauthorized {
                    message: "session revoked".to_string(),
                });
            }
        }
        inner.tokens.push(token.clone());
        Ok(())
    }

    async fn find_token_by_hash(&self, secret_hash: &str) -> Result<Option<AuthTokenRow>, Error> {
        Ok(self
            .inner
            .read()
            .await
            .tokens
            .iter()
            .find(|t| t.secret_hash == secret_hash)
            .cloned())
    }

    async fn find_token(&self, id: &str) -> Result<Option<AuthTokenRow>, Error> {
        Ok(self
            .inner
            .read()
            .await
            .tokens
            .iter()
            .find(|t| t.id == id)
            .cloned())
    }

    async fn has_rotation_successor(&self, id: &str) -> Result<bool, Error> {
        Ok(self
            .inner
            .read()
            .await
            .tokens
            .iter()
            .any(|t| t.rotated_from.as_deref() == Some(id)))
    }

    async fn revoke_token(&self, id: &str) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        if inner.poisoned_revokes.remove(id) {
            // See `FakeAuthStore::poison_next_revoke`.
            return Ok(false);
        }
        let now = crate::ingestion::now_rfc3339();
        match inner.tokens.iter_mut().find(|t| t.id == id) {
            Some(t) if t.revoked_at.is_none() => {
                t.revoked_at = Some(now);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn revoke_token_family(&self, family_id: &str) -> Result<u64, Error> {
        let mut inner = self.inner.write().await;
        let now = crate::ingestion::now_rfc3339();
        let mut count = 0u64;
        for t in inner.tokens.iter_mut() {
            if t.family_id.as_deref() == Some(family_id) && t.revoked_at.is_none() {
                t.revoked_at = Some(now.clone());
                count += 1;
            }
        }
        Ok(count)
    }

    async fn revoke_compromised_family(&self, family_id: &str) -> Result<u64, Error> {
        let mut inner = self.inner.write().await;
        let now = crate::ingestion::now_rfc3339();

        // The transitive closure of `family_id`: itself, plus the family of
        // every token minted by a credential already in the closure —
        // repeated until a pass adds nothing new, mirroring the real
        // store's recursive CTE.
        let mut closure: std::collections::HashSet<String> = std::collections::HashSet::new();
        closure.insert(family_id.to_string());
        loop {
            let mut grew = false;
            for t in &inner.tokens {
                if let (Some(parent), Some(family)) = (&t.minted_by_family, &t.family_id) {
                    if closure.contains(parent) && closure.insert(family.clone()) {
                        grew = true;
                    }
                }
            }
            if !grew {
                break;
            }
        }

        inner.compromised_families.extend(closure.iter().cloned());

        let mut count = 0u64;
        for t in inner.tokens.iter_mut() {
            if t.revoked_at.is_none()
                && (t.family_id.as_deref().is_some_and(|f| closure.contains(f))
                    || t.minted_by_family
                        .as_deref()
                        .is_some_and(|f| closure.contains(f)))
            {
                t.revoked_at = Some(now.clone());
                count += 1;
            }
        }
        Ok(count)
    }

    async fn mark_token_used(&self, id: &str, used_at: &str) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        if let Some(t) = inner.tokens.iter_mut().find(|t| t.id == id) {
            t.last_used_at = Some(used_at.to_string());
        }
        Ok(())
    }

    async fn list_tokens_for_user(&self, user_id: &str) -> Result<Vec<AuthTokenRow>, Error> {
        Ok(self
            .inner
            .read()
            .await
            .tokens
            .iter()
            .filter(|t| t.user_id == user_id)
            .cloned()
            .collect())
    }

    async fn create_auth_code(&self, code: &AuthCodeRow) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        // Mirrors the real schema's `auth_codes.client_id` foreign key; the
        // built-in client is never a row here (see
        // `prune_and_create_oauth_client`'s exemption).
        if code.client_id != crate::auth::client::LOCALDB_CLI_CLIENT_ID
            && !inner.oauth_clients.iter().any(|c| c.id == code.client_id)
        {
            return Err(Error::Internal {
                message: "FOREIGN KEY constraint failed".to_string(),
                correlation_id: "fake_auth_store_create_auth_code".to_string(),
            });
        }
        inner.auth_codes.push(code.clone());
        Ok(())
    }

    async fn find_auth_code_by_hash(&self, code_hash: &str) -> Result<Option<AuthCodeRow>, Error> {
        Ok(self
            .inner
            .read()
            .await
            .auth_codes
            .iter()
            .find(|c| c.code_hash == code_hash)
            .cloned())
    }

    async fn consume_auth_code(&self, id: &str) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        // Read only once the write lock is held, as the libsql store reads
        // it only once it holds the writer.
        let now = crate::auth::rfc3339_from_now(0);
        match inner.auth_codes.iter_mut().find(|c| c.id == id) {
            Some(c) if c.consumed_at.is_none() && c.expires_at >= now => {
                c.consumed_at = Some(now);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn create_oauth_client(&self, client: &OAuthClientRow) -> Result<(), Error> {
        self.inner.write().await.oauth_clients.push(client.clone());
        Ok(())
    }

    async fn find_oauth_client(&self, id: &str) -> Result<Option<OAuthClientRow>, Error> {
        let mut inner = self.inner.write().await;
        if inner.poison_next_find_oauth_client {
            inner.poison_next_find_oauth_client = false;
            return Err(Error::Internal {
                message: "poisoned find_oauth_client: simulated store failure".to_string(),
                correlation_id: "fake_auth_store_poison_find_oauth_client".to_string(),
            });
        }
        let found = inner.oauth_clients.iter().find(|c| c.id == id).cloned();
        if let Some((evict_id, remaining)) = &mut inner.evict_oauth_client_after_finds {
            if evict_id == id {
                *remaining = remaining.saturating_sub(1);
                if *remaining == 0 {
                    inner.evict_oauth_client_after_finds = None;
                    inner.oauth_clients.retain(|c| c.id != id);
                    // `auth_codes.client_id` is `ON DELETE CASCADE` in the
                    // real schema: the client's codes go with it.
                    inner.auth_codes.retain(|c| c.client_id != id);
                }
            }
        }
        Ok(found)
    }

    async fn prune_and_create_oauth_client(
        &self,
        client: &OAuthClientRow,
        builtin_client_id: &str,
        unused_before: &str,
        max_dynamic_clients: u64,
    ) -> Result<RegisterClientOutcome, Error> {
        let mut inner = self.inner.write().await;
        // Held across the prune, the eviction, and the cap check/insert
        // below, the same atomicity a real transaction gives the libsql
        // store.
        let used_client_ids: std::collections::HashSet<String> = inner
            .auth_codes
            .iter()
            .map(|c| c.client_id.clone())
            .collect();
        inner.oauth_clients.retain(|c| {
            c.id == builtin_client_id
                || used_client_ids.contains(&c.id)
                || c.created_at.as_str() >= unused_before
        });
        let dynamic_count = inner
            .oauth_clients
            .iter()
            .filter(|c| c.id != builtin_client_id)
            .count() as u64;
        if dynamic_count >= max_dynamic_clients {
            // Exactly how many of the oldest unused dynamic clients (ties
            // broken by id, matching the libsql store's `ORDER BY
            // created_at ASC, id ASC`) must go for the table to land at
            // the cap once the insert below adds one back. If fewer
            // unused clients exist than that, every remaining slot is held
            // by a client with a completed authorization (or the built-in
            // client, excluded above) — refuse instead, evicting nothing.
            let needed = dynamic_count - (max_dynamic_clients - 1);
            let mut unused: Vec<(&str, &str)> = inner
                .oauth_clients
                .iter()
                .filter(|c| c.id != builtin_client_id && !used_client_ids.contains(&c.id))
                .map(|c| (c.created_at.as_str(), c.id.as_str()))
                .collect();
            if (unused.len() as u64) < needed {
                return Ok(RegisterClientOutcome::CapReached);
            }
            unused.sort_unstable();
            let victims: std::collections::HashSet<String> = unused
                .into_iter()
                .take(needed as usize)
                .map(|(_, id)| id.to_string())
                .collect();
            inner.oauth_clients.retain(|c| !victims.contains(&c.id));
        }
        inner.oauth_clients.push(client.clone());
        Ok(RegisterClientOutcome::Created)
    }

    async fn grant_store(&self, grant: &StoreGrantRow) -> Result<(), Error> {
        let mut inner = self.inner.write().await;
        inner
            .grants
            .retain(|g| !(g.store_name == grant.store_name && g.user_id == grant.user_id));
        inner.grants.push(grant.clone());
        Ok(())
    }

    async fn revoke_store_grant(&self, store_name: &str, user_id: &str) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        let before = inner.grants.len();
        inner
            .grants
            .retain(|g| !(g.store_name == store_name && g.user_id == user_id));
        Ok(inner.grants.len() != before)
    }

    async fn list_grants_for_user(&self, user_id: &str) -> Result<Vec<StoreGrantRow>, Error> {
        Ok(self
            .inner
            .read()
            .await
            .grants
            .iter()
            .filter(|g| g.user_id == user_id)
            .cloned()
            .collect())
    }

    async fn list_grants_for_store(&self, store_name: &str) -> Result<Vec<StoreGrantRow>, Error> {
        Ok(self
            .inner
            .read()
            .await
            .grants
            .iter()
            .filter(|g| g.store_name == store_name)
            .cloned()
            .collect())
    }

    async fn create_invite(&self, invite: &InviteRow) -> Result<(), Error> {
        self.inner.write().await.invites.push(invite.clone());
        Ok(())
    }

    async fn find_invite_by_hash(&self, token_hash: &str) -> Result<Option<InviteRow>, Error> {
        Ok(self
            .inner
            .read()
            .await
            .invites
            .iter()
            .find(|i| i.token_hash == token_hash)
            .cloned())
    }

    async fn find_invite(&self, id: &str) -> Result<Option<InviteRow>, Error> {
        Ok(self
            .inner
            .read()
            .await
            .invites
            .iter()
            .find(|i| i.id == id)
            .cloned())
    }

    async fn list_invites(&self) -> Result<Vec<InviteRow>, Error> {
        Ok(self.inner.read().await.invites.clone())
    }

    async fn revoke_invite(&self, id: &str) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        let now = crate::ingestion::now_rfc3339();
        match inner.invites.iter_mut().find(|i| i.id == id) {
            Some(i) if i.revoked_at.is_none() => {
                i.revoked_at = Some(now);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn redeem_open_invite(
        &self,
        invite_id: &str,
        user: &UserRow,
        grants: &[StoreGrantRow],
        credential: &AuthTokenRow,
    ) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        let Some(index) = invite_use_index_if_eligible(&inner.invites, invite_id) else {
            return Ok(false);
        };
        if name_taken(&inner.users, &user.name) {
            return Err(Error::InvalidRequest {
                message: format!("user '{}' already exists", user.name),
            });
        }
        if inner.poison_next_insert_token {
            inner.poison_next_insert_token = false;
            return Err(Error::Internal {
                message: "simulated token insert failure".into(),
                correlation_id: "fake_redeem_open_invite".into(),
            });
        }
        // Mirrors the real store's conditional insert: a redemption whose
        // credential inherits a `minted_by_family` that is already
        // compromised must not mint anything, even though the invite use is
        // otherwise eligible to reserve.
        if let Some(parent) = &credential.minted_by_family {
            if inner.compromised_families.contains(parent) {
                return Err(Error::Unauthorized {
                    message: "session revoked".to_string(),
                });
            }
        }
        // Every check above ran before touching any state, so a `false`/`Err`
        // return here never leaves a partial mutation behind — the same
        // all-or-nothing contract a real transaction gives for free.
        inner.invites[index].uses += 1;
        inner.users.push(user.clone());
        inner.grants.extend_from_slice(grants);
        inner.tokens.push(credential.clone());
        Ok(true)
    }

    async fn redeem_open_invite_and_issue_code(
        &self,
        invite_id: &str,
        user: &UserRow,
        grants: &[StoreGrantRow],
        credential: &AuthTokenRow,
        builtin_client_id: &str,
        auth_code: &AuthCodeRow,
    ) -> Result<RedeemAndIssueCodeOutcome, Error> {
        let mut inner = self.inner.write().await;
        let Some(index) = invite_use_index_if_eligible(&inner.invites, invite_id) else {
            return Ok(RedeemAndIssueCodeOutcome::NotEligible);
        };
        // The built-in client is never a row in `oauth_clients` to begin
        // with — mirrors `prune_and_create_oauth_client`'s own exemption.
        if auth_code.client_id != builtin_client_id
            && !inner
                .oauth_clients
                .iter()
                .any(|c| c.id == auth_code.client_id)
        {
            return Ok(RedeemAndIssueCodeOutcome::UnknownClient);
        }
        if name_taken(&inner.users, &user.name) {
            return Err(Error::InvalidRequest {
                message: format!("user '{}' already exists", user.name),
            });
        }
        if inner.poison_next_insert_token {
            inner.poison_next_insert_token = false;
            return Err(Error::Internal {
                message: "simulated token insert failure".into(),
                correlation_id: "fake_redeem_open_invite_and_issue_code".into(),
            });
        }
        if let Some(parent) = &credential.minted_by_family {
            if inner.compromised_families.contains(parent) {
                return Err(Error::Unauthorized {
                    message: "session revoked".to_string(),
                });
            }
        }
        // Every check above ran before touching any state, so a
        // `NotEligible`/`UnknownClient`/`Err` return here never leaves a
        // partial mutation behind.
        inner.invites[index].uses += 1;
        inner.users.push(user.clone());
        inner.grants.extend_from_slice(grants);
        inner.tokens.push(credential.clone());
        inner.auth_codes.push(auth_code.clone());
        Ok(RedeemAndIssueCodeOutcome::Issued)
    }

    async fn redeem_closed_invite(
        &self,
        invite_id: &str,
        request: &AccessRequestRow,
    ) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        let Some(index) = invite_use_index_if_eligible(&inner.invites, invite_id) else {
            return Ok(false);
        };
        inner.invites[index].uses += 1;
        inner.access_requests.push(request.clone());
        Ok(true)
    }

    async fn create_access_request(&self, req: &AccessRequestRow) -> Result<(), Error> {
        self.inner.write().await.access_requests.push(req.clone());
        Ok(())
    }

    async fn find_access_request(&self, id: &str) -> Result<Option<AccessRequestRow>, Error> {
        Ok(self
            .inner
            .read()
            .await
            .access_requests
            .iter()
            .find(|r| r.id == id)
            .cloned())
    }

    async fn list_access_requests_for_invite(
        &self,
        invite_id: &str,
    ) -> Result<Vec<AccessRequestRow>, Error> {
        Ok(self
            .inner
            .read()
            .await
            .access_requests
            .iter()
            .filter(|r| r.invite_id == invite_id)
            .cloned()
            .collect())
    }

    async fn list_access_requests(&self) -> Result<Vec<AccessRequestRow>, Error> {
        // The trait's own doc comment promises newest-created last, matching
        // `LibsqlAuthStore`'s `ORDER BY created_at` — insertion order alone
        // does not, since a case is free to create rows out of chronological
        // order (direct store-level construction, not through the service).
        let mut requests = self.inner.read().await.access_requests.clone();
        requests.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        Ok(requests)
    }

    async fn try_decide_access_request(
        &self,
        id: &str,
        state: AccessRequestState,
        resulting_user_id: Option<&str>,
        decided_at: &str,
    ) -> Result<bool, Error> {
        let mut inner = self.inner.write().await;
        if inner.poisoned_decides.remove(id) {
            // See `FakeAuthStore::poison_next_decide`.
            return Ok(false);
        }
        match inner.access_requests.iter_mut().find(|r| r.id == id) {
            Some(r) if r.state == AccessRequestState::Pending => {
                r.state = state;
                r.resulting_user_id = resulting_user_id.map(|s| s.to_string());
                r.decided_at = Some(decided_at.to_string());
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn collect_access_request(
        &self,
        id: &str,
        collected_at: &str,
        credential: &AuthTokenRow,
    ) -> Result<CollectOutcome, Error> {
        let mut inner = self.inner.write().await;
        if inner.poisoned_collects.remove(id) {
            // See `FakeAuthStore::poison_next_collect`. Nothing is minted
            // for a losing racer — matching the real store's "collect and
            // insert commit together" transaction, there is no freshly
            // minted credential left over to clean up.
            return Ok(CollectOutcome::NotCollectable);
        }
        let Some(index) = inner.access_requests.iter().position(|r| {
            r.id == id && r.state == AccessRequestState::Approved && r.collected_at.is_none()
        }) else {
            return Ok(CollectOutcome::NotCollectable);
        };
        // Mirrors the real store: a nulled `resulting_user_id` means the
        // approved user was deleted; a credential for anyone else is a bug.
        match inner.access_requests[index].resulting_user_id.as_deref() {
            None => return Ok(CollectOutcome::UserDeleted),
            Some(user_id) if user_id != credential.user_id => {
                return Err(Error::Internal {
                    message: "credential is not for the approved user".into(),
                    correlation_id: "collect_access_request_user_mismatch".into(),
                });
            }
            Some(_) => {}
        }
        // Mirrors the real store's foreign key from the credential to its
        // user: a user that no longer exists gets no credential, and the
        // request stays uncollected.
        if !inner.users.iter().any(|u| u.id == credential.user_id) {
            return Ok(CollectOutcome::UserDeleted);
        }
        if inner.poison_next_insert_token {
            inner.poison_next_insert_token = false;
            return Err(Error::Internal {
                message: "simulated token insert failure".into(),
                correlation_id: "fake_collect_access_request".into(),
            });
        }
        // Mirrors the real store's conditional insert: see
        // `redeem_open_invite`'s identical check.
        if let Some(parent) = &credential.minted_by_family {
            if inner.compromised_families.contains(parent) {
                return Err(Error::Unauthorized {
                    message: "session revoked".to_string(),
                });
            }
        }
        inner.access_requests[index].collected_at = Some(collected_at.to_string());
        inner.tokens.push(credential.clone());
        Ok(CollectOutcome::Collected)
    }
}
