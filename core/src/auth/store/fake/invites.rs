use super::*;

pub(super) fn create_invite(
    inner: &mut FakeAuthStoreInner,
    invite: &InviteRow,
) -> Result<(), Error> {
    // The real store keeps one `invite_store_grants` row per distinct id
    // and reads them back sorted.
    let mut invite = invite.clone();
    invite.store_ids.sort();
    invite.store_ids.dedup();
    inner.invites.push(invite);
    Ok(())
}

pub(super) fn find_invite_by_hash(
    inner: &FakeAuthStoreInner,
    token_hash: &str,
) -> Result<Option<InviteRow>, Error> {
    Ok(inner
        .invites
        .iter()
        .find(|i| i.token_hash == token_hash)
        .cloned())
}

pub(super) fn find_invite(
    inner: &FakeAuthStoreInner,
    id: &str,
) -> Result<Option<InviteRow>, Error> {
    Ok(inner.invites.iter().find(|i| i.id == id).cloned())
}

pub(super) fn list_invites(inner: &FakeAuthStoreInner) -> Result<Vec<InviteRow>, Error> {
    Ok(inner.invites.clone())
}

pub(super) fn revoke_invite(inner: &mut FakeAuthStoreInner, id: &str) -> Result<bool, Error> {
    let now = crate::ingestion::now_rfc3339();
    match inner.invites.iter_mut().find(|i| i.id == id) {
        Some(i) if i.revoked_at.is_none() => {
            i.revoked_at = Some(now);
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub(super) fn redeem_open_invite(
    inner: &mut FakeAuthStoreInner,
    invite_id: &str,
    user: &UserRow,
    credential: &AuthTokenRow,
) -> Result<bool, Error> {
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
    super::grants::insert_invite_grants(inner, invite_id, user);
    inner.tokens.push(credential.clone());
    Ok(true)
}

pub(super) fn redeem_open_invite_and_issue_code(
    inner: &mut FakeAuthStoreInner,
    invite_id: &str,
    user: &UserRow,
    credential: &AuthTokenRow,
    builtin_client_id: &str,
    auth_code: &AuthCodeRow,
) -> Result<RedeemAndIssueCodeOutcome, Error> {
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
    super::grants::insert_invite_grants(inner, invite_id, user);
    inner.tokens.push(credential.clone());
    inner.auth_codes.push(auth_code.clone());
    Ok(RedeemAndIssueCodeOutcome::Issued)
}

pub(super) fn redeem_closed_invite(
    inner: &mut FakeAuthStoreInner,
    invite_id: &str,
    request: &AccessRequestRow,
) -> Result<bool, Error> {
    let Some(index) = invite_use_index_if_eligible(&inner.invites, invite_id) else {
        return Ok(false);
    };
    inner.invites[index].uses += 1;
    inner.access_requests.push(request.clone());
    Ok(true)
}
