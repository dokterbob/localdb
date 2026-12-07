use super::*;

pub(super) fn rotate_tokens(
    inner: &mut FakeAuthStoreInner,
    old_id: &str,
    access: &AuthTokenRow,
    refresh: &AuthTokenRow,
) -> Result<RotateOutcome, Error> {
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
    // rows inherit a family or `minted_by_family` that was compromised in
    // the meantime must not mint anything, even though the old refresh row
    // above is eligible to revoke.
    check_not_compromised(inner, refresh)?;
    check_not_compromised(inner, access)?;
    check_client_exists(inner, refresh)?;
    check_client_exists(inner, access)?;
    inner.tokens[found].revoked_at = Some(crate::auth::rfc3339_from_now(0));
    inner.tokens.extend([refresh.clone(), access.clone()]);
    Ok(RotateOutcome::Rotated)
}

/// Mirrors the real schema's `auth_tokens.client_id` foreign key: a bound
/// token must name the built-in client (seeded as a row in the real store,
/// never stored here) or a registered one.
fn check_client_exists(inner: &FakeAuthStoreInner, token: &AuthTokenRow) -> Result<(), Error> {
    match token.client_id.as_deref() {
        None => Ok(()),
        Some(id)
            if id == crate::auth::client::LOCALDB_CLI_CLIENT_ID
                || inner.oauth_clients.iter().any(|c| c.id == id) =>
        {
            Ok(())
        }
        Some(_) => Err(Error::Internal {
            message: "FOREIGN KEY constraint failed".to_string(),
            correlation_id: "fake_auth_store_insert_token".to_string(),
        }),
    }
}

/// Mirrors the real store's conditional insert: a token whose own family or
/// `minted_by_family` is already recorded as compromised is refused.
fn check_not_compromised(inner: &FakeAuthStoreInner, token: &AuthTokenRow) -> Result<(), Error> {
    let compromised = [&token.family_id, &token.minted_by_family]
        .into_iter()
        .flatten()
        .any(|family| inner.compromised_families.contains(family));
    if compromised {
        return Err(Error::Unauthorized {
            message: "session revoked".to_string(),
        });
    }
    Ok(())
}

pub(super) fn insert_token(
    inner: &mut FakeAuthStoreInner,
    token: &AuthTokenRow,
) -> Result<(), Error> {
    if inner.poison_next_insert_token {
        inner.poison_next_insert_token = false;
        return Err(Error::Internal {
            message: "poisoned insert_token: simulated store failure".to_string(),
            correlation_id: "fake_auth_store_poison_insert_token".to_string(),
        });
    }
    check_token_insert(inner, token)?;
    inner.tokens.push(token.clone());
    Ok(())
}

/// Every check the real store's token insert makes, shared by each fake
/// path that persists a credential (`insert_token`, open-invite
/// redemption, access-request collection) and run before that path
/// mutates anything: the refusal of a token whose own family or
/// `minted_by_family` is compromised, then the client foreign key. That
/// order is the real store's: its conditional insert selects no row for a
/// compromised family, so the foreign key is never checked and the refusal
/// is `Unauthorized` whatever client the token names.
pub(super) fn check_token_insert(
    inner: &FakeAuthStoreInner,
    token: &AuthTokenRow,
) -> Result<(), Error> {
    check_not_compromised(inner, token)?;
    check_client_exists(inner, token)
}

pub(super) fn find_token_by_hash(
    inner: &FakeAuthStoreInner,
    secret_hash: &str,
) -> Result<Option<AuthTokenRow>, Error> {
    Ok(inner
        .tokens
        .iter()
        .find(|t| t.secret_hash == secret_hash)
        .cloned())
}

pub(super) fn find_token(
    inner: &FakeAuthStoreInner,
    id: &str,
) -> Result<Option<AuthTokenRow>, Error> {
    Ok(inner.tokens.iter().find(|t| t.id == id).cloned())
}

pub(super) fn has_rotation_successor(inner: &FakeAuthStoreInner, id: &str) -> Result<bool, Error> {
    Ok(inner
        .tokens
        .iter()
        .any(|t| t.rotated_from.as_deref() == Some(id)))
}

pub(super) fn revoke_token(inner: &mut FakeAuthStoreInner, id: &str) -> Result<bool, Error> {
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

pub(super) fn revoke_token_family(
    inner: &mut FakeAuthStoreInner,
    family_id: &str,
) -> Result<u64, Error> {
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

pub(super) fn revoke_compromised_family(
    inner: &mut FakeAuthStoreInner,
    family_id: &str,
) -> Result<u64, Error> {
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

pub(super) fn mark_token_used(
    inner: &mut FakeAuthStoreInner,
    id: &str,
    used_at: &str,
) -> Result<(), Error> {
    if let Some(t) = inner.tokens.iter_mut().find(|t| t.id == id) {
        t.last_used_at = Some(used_at.to_string());
    }
    Ok(())
}

pub(super) fn list_tokens_for_user(
    inner: &FakeAuthStoreInner,
    user_id: &str,
) -> Result<Vec<AuthTokenRow>, Error> {
    Ok(inner
        .tokens
        .iter()
        .filter(|t| t.user_id == user_id)
        .cloned()
        .collect())
}
