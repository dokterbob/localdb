use super::*;

pub(super) fn create_auth_code(
    inner: &mut FakeAuthStoreInner,
    code: &AuthCodeRow,
) -> Result<(), Error> {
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

pub(super) fn find_auth_code_by_hash(
    inner: &FakeAuthStoreInner,
    code_hash: &str,
) -> Result<Option<AuthCodeRow>, Error> {
    Ok(inner
        .auth_codes
        .iter()
        .find(|c| c.code_hash == code_hash)
        .cloned())
}

pub(super) fn consume_auth_code(
    inner: &mut FakeAuthStoreInner,
    id: &str,
    family_id: &str,
) -> Result<bool, Error> {
    // Read only once the write lock is held, as the libsql store reads
    // it only once it holds the writer.
    let now = crate::auth::rfc3339_from_now(0);
    match inner.auth_codes.iter_mut().find(|c| c.id == id) {
        Some(c) if c.consumed_at.is_none() && c.expires_at >= now => {
            c.consumed_at = Some(now);
            c.issued_family_id = Some(family_id.to_string());
            Ok(true)
        }
        _ => Ok(false),
    }
}
