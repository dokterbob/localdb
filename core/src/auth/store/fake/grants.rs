use super::*;

/// Insert `grant`, replacing any existing row for the same (store, user)
/// pair — the real store's primary key on that pair, whose upsert lets the
/// newer row's `granted_by` and `created_at` win. Every path that writes a
/// grant goes through here, so no path can leave two rows for one pair.
pub(super) fn insert_grant(inner: &mut FakeAuthStoreInner, grant: &StoreGrantRow) {
    inner
        .grants
        .retain(|g| !(g.store_name == grant.store_name && g.user_id == grant.user_id));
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
    store_name: &str,
    user_id: &str,
) -> Result<bool, Error> {
    let before = inner.grants.len();
    inner
        .grants
        .retain(|g| !(g.store_name == store_name && g.user_id == user_id));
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
    store_name: &str,
) -> Result<Vec<StoreGrantRow>, Error> {
    Ok(inner
        .grants
        .iter()
        .filter(|g| g.store_name == store_name)
        .cloned()
        .collect())
}
