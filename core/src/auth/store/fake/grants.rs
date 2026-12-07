use super::*;

pub(super) fn grant_store(
    inner: &mut FakeAuthStoreInner,
    grant: &StoreGrantRow,
) -> Result<(), Error> {
    inner
        .grants
        .retain(|g| !(g.store_name == grant.store_name && g.user_id == grant.user_id));
    inner.grants.push(grant.clone());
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
