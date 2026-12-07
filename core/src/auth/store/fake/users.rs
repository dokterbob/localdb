use super::*;

pub(super) fn create_user(inner: &mut FakeAuthStoreInner, user: &UserRow) -> Result<(), Error> {
    if name_taken(&inner.users, &user.name) {
        return Err(Error::InvalidRequest {
            message: format!("user '{}' already exists", user.name),
        });
    }
    inner.users.push(user.clone());
    Ok(())
}

pub(super) fn get_user(inner: &FakeAuthStoreInner, id: &str) -> Result<Option<UserRow>, Error> {
    Ok(inner.users.iter().find(|u| u.id == id).cloned())
}

pub(super) fn get_user_by_name(
    inner: &FakeAuthStoreInner,
    name: &str,
) -> Result<Option<UserRow>, Error> {
    Ok(inner.users.iter().find(|u| u.name == name).cloned())
}

pub(super) fn list_users(inner: &FakeAuthStoreInner) -> Result<Vec<UserRow>, Error> {
    Ok(inner.users.clone())
}

pub(super) fn update_user_role(
    inner: &mut FakeAuthStoreInner,
    id: &str,
    role: Role,
) -> Result<(), Error> {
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

pub(super) fn delete_user(inner: &mut FakeAuthStoreInner, id: &str) -> Result<bool, Error> {
    let deleted = delete_user_and_cascade(inner, id);
    Ok(deleted)
}

pub(super) fn count_users(inner: &FakeAuthStoreInner) -> Result<u64, Error> {
    Ok(inner.users.len() as u64)
}

pub(super) fn admin_exists(inner: &FakeAuthStoreInner) -> Result<bool, Error> {
    Ok(inner.users.iter().any(|u| u.role == Role::Admin))
}

pub(super) fn try_delete_user_unless_last_admin(
    inner: &mut FakeAuthStoreInner,
    id: &str,
) -> Result<bool, Error> {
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
    Ok(delete_user_and_cascade(inner, id))
}

pub(super) fn try_demote_user_unless_last_admin(
    inner: &mut FakeAuthStoreInner,
    id: &str,
) -> Result<DemoteOutcome, Error> {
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
