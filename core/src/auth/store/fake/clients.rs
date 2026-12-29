use super::*;

pub(super) fn create_oauth_client(
    inner: &mut FakeAuthStoreInner,
    client: &OAuthClientRow,
) -> Result<(), Error> {
    inner.oauth_clients.push(client.clone());
    Ok(())
}

pub(super) fn find_oauth_client(
    inner: &mut FakeAuthStoreInner,
    id: &str,
) -> Result<Option<OAuthClientRow>, Error> {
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
                // `auth_codes.client_id` and `auth_tokens.client_id` are
                // `ON DELETE CASCADE` in the real schema: the client's
                // codes and the sessions bound to it go with it.
                inner.auth_codes.retain(|c| c.client_id != id);
                inner.tokens.retain(|t| t.client_id.as_deref() != Some(id));
            }
        }
    }
    Ok(found)
}

pub(super) fn prune_and_create_oauth_client(
    inner: &mut FakeAuthStoreInner,
    client: &OAuthClientRow,
    builtin_client_id: &str,
    unused_before: &str,
    max_dynamic_clients: u64,
) -> Result<RegisterClientOutcome, Error> {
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
    drop_tokens_of_removed_clients(inner, builtin_client_id);
    let dynamic_count = inner
        .oauth_clients
        .iter()
        .filter(|c| c.id != builtin_client_id)
        .count() as u64;
    if dynamic_count >= max_dynamic_clients {
        // Exactly how many of the oldest unused dynamic clients must go
        // for the table to land at the cap once the insert below adds one
        // back. Ties on the whole-second `created_at` break by id,
        // matching the libsql store's `ORDER BY created_at ASC, id ASC`;
        // ids are ULIDs strictly increasing within the process, so
        // same-second order is insertion order. If fewer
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
    drop_tokens_of_removed_clients(inner, builtin_client_id);
    inner.oauth_clients.push(client.clone());
    Ok(RegisterClientOutcome::Created)
}

/// `auth_tokens.client_id` is `ON DELETE CASCADE` in the real schema: drop
/// every token bound to a client no longer in `oauth_clients`.
fn drop_tokens_of_removed_clients(inner: &mut FakeAuthStoreInner, builtin_client_id: &str) {
    let remaining: std::collections::HashSet<String> =
        inner.oauth_clients.iter().map(|c| c.id.clone()).collect();
    inner.tokens.retain(|t| {
        t.client_id
            .as_deref()
            .is_none_or(|id| id == builtin_client_id || remaining.contains(id))
    });
}
