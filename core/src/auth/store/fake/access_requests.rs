use super::*;

pub(super) fn approve_access_request(
    inner: &mut FakeAuthStoreInner,
    id: &str,
    user: &UserRow,
) -> Result<bool, Error> {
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
    let invite_id = inner.access_requests[index].invite_id.clone();
    super::grants::insert_invite_grants(inner, &invite_id, user);
    let request = &mut inner.access_requests[index];
    request.state = AccessRequestState::Approved;
    request.resulting_user_id = Some(user.id.clone());
    request.decided_at = Some(user.created_at.clone());
    Ok(true)
}

pub(super) fn create_access_request(
    inner: &mut FakeAuthStoreInner,
    req: &AccessRequestRow,
) -> Result<(), Error> {
    inner.access_requests.push(req.clone());
    Ok(())
}

pub(super) fn find_access_request(
    inner: &FakeAuthStoreInner,
    id: &str,
) -> Result<Option<AccessRequestRow>, Error> {
    Ok(inner.access_requests.iter().find(|r| r.id == id).cloned())
}

pub(super) fn list_access_requests_for_invite(
    inner: &FakeAuthStoreInner,
    invite_id: &str,
) -> Result<Vec<AccessRequestRow>, Error> {
    Ok(inner
        .access_requests
        .iter()
        .filter(|r| r.invite_id == invite_id)
        .cloned()
        .collect())
}

pub(super) fn list_access_requests(
    inner: &FakeAuthStoreInner,
) -> Result<Vec<AccessRequestRow>, Error> {
    // The trait's own doc comment promises newest-created last, matching
    // `LibsqlAuthStore`'s `ORDER BY created_at` — insertion order alone
    // does not, since a case is free to create rows out of chronological
    // order (direct store-level construction, not through the service).
    let mut requests = inner.access_requests.clone();
    requests.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(requests)
}

pub(super) fn try_decide_access_request(
    inner: &mut FakeAuthStoreInner,
    id: &str,
    state: AccessRequestState,
    resulting_user_id: Option<&str>,
    decided_at: &str,
) -> Result<bool, Error> {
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

pub(super) fn collect_access_request(
    inner: &mut FakeAuthStoreInner,
    id: &str,
    collected_at: &str,
    credential: &AuthTokenRow,
) -> Result<CollectOutcome, Error> {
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
