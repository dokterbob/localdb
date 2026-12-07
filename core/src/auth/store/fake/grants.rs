use super::*;

/// Insert `grant`, replacing any existing row for the same (store, user)
/// pair — the real store's primary key on that pair, whose upsert lets the
/// newer row's `granted_by` and `created_at` win. Every path that writes a
/// grant goes through here, so no path can leave two rows for one pair.
pub(super) fn insert_grant(inner: &mut FakeAuthStoreInner, grant: &StoreGrantRow) {
    inner
        .grants
        .retain(|g| !(g.store_id == grant.store_id && g.user_id == grant.user_id));
    inner.grants.push(grant.clone());
}

pub(super) fn grant_store(
    inner: &mut FakeAuthStoreInner,
    grant: &StoreGrantRow,
) -> Result<(), Error> {
    insert_grant(inner, grant);
    Ok(())
}

pub(super) fn revoke_store_grant(
    inner: &mut FakeAuthStoreInner,
    store_id: &str,
    user_id: &str,
) -> Result<bool, Error> {
    let before = inner.grants.len();
    inner
        .grants
        .retain(|g| !(g.store_id == store_id && g.user_id == user_id));
    Ok(inner.grants.len() != before)
}

pub(super) fn list_grants_for_user(
    inner: &FakeAuthStoreInner,
    user_id: &str,
) -> Result<Vec<StoreGrantRow>, Error> {
    Ok(inner
        .grants
        .iter()
        .filter(|g| g.user_id == user_id)
        .cloned()
        .collect())
}

pub(super) fn list_grants_for_store(
    inner: &FakeAuthStoreInner,
    store_id: &str,
) -> Result<Vec<StoreGrantRow>, Error> {
    Ok(inner
        .grants
        .iter()
        .filter(|g| g.store_id == store_id)
        .cloned()
        .collect())
}

/// Grant `user` every store `invite_id` still names, on behalf of the
/// invite's creator and dated at the user's own creation — the rows the
/// real store copies out of `invite_store_grants` inside a redemption or
/// approval transaction. Returns the ids of every store `user` now holds a
/// grant on, sorted — what the real store reads back inside the same
/// transaction.
pub(super) fn insert_invite_grants(
    inner: &mut FakeAuthStoreInner,
    invite_id: &str,
    user: &UserRow,
) -> Vec<String> {
    let Some(invite) = inner.invites.iter().find(|i| i.id == invite_id) else {
        return Vec::new();
    };
    let grants: Vec<StoreGrantRow> = invite
        .store_ids
        .iter()
        .map(|store_id| StoreGrantRow {
            store_id: store_id.clone(),
            user_id: user.id.clone(),
            granted_by: invite.created_by.clone(),
            created_at: user.created_at.clone(),
        })
        .collect();
    for grant in &grants {
        insert_grant(inner, grant);
    }
    let mut granted: Vec<String> = inner
        .grants
        .iter()
        .filter(|g| g.user_id == user.id)
        .map(|g| g.store_id.clone())
        .collect();
    granted.sort();
    granted
}
