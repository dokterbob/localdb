use super::*;

pub(super) fn pending_bootstrap_user(inner: &FakeAuthStoreInner) -> Result<Option<UserRow>, Error> {
    Ok(inner
        .users
        .iter()
        .find(|u| Some(&u.id) == inner.pending_bootstrap.as_ref() && u.role == Role::Admin)
        .cloned())
}

pub(super) fn begin_bootstrap(
    inner: &mut FakeAuthStoreInner,
    user: &UserRow,
) -> Result<UserRow, Error> {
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

pub(super) fn complete_bootstrap(
    inner: &mut FakeAuthStoreInner,
    user_id: &str,
) -> Result<(), Error> {
    if inner.pending_bootstrap.as_deref() == Some(user_id) {
        inner.pending_bootstrap = None;
    }
    Ok(())
}
