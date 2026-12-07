//! Persistence for OAuth2 authorization codes (`auth_codes` table).
//!
//! Mirrors `tokens.rs`'s conventions: parameter binding, error mapping, and
//! row decoding via `sql::row_to_auth_code`.

use localdb_core::auth::AuthCodeRow;
use localdb_core::Error;

use super::sql::row_to_auth_code;
use crate::connection::{map_libsql_err, LibsqlDb};

const AUTH_CODE_COLUMNS: &str = "id, client_id, user_id, code_hash, code_challenge, \
    code_challenge_method, redirect_uri, expires_at, consumed_at, created_at, minted_by_family, \
    issued_family_id";

pub(crate) async fn create_auth_code(db: &LibsqlDb, code: &AuthCodeRow) -> Result<(), Error> {
    let conn = db.writer().await;
    create_auth_code_on(&conn, code).await
}

pub(super) async fn create_auth_code_on(
    conn: &libsql::Connection,
    code: &AuthCodeRow,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO auth_codes
            (id, client_id, user_id, code_hash, code_challenge, code_challenge_method,
             redirect_uri, expires_at, consumed_at, created_at, minted_by_family,
             issued_family_id)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        libsql::params![
            code.id.clone(),
            code.client_id.clone(),
            code.user_id.clone(),
            code.code_hash.clone(),
            code.code_challenge.clone(),
            code.code_challenge_method.clone(),
            code.redirect_uri.clone(),
            code.expires_at.clone(),
            code.consumed_at.clone(),
            code.created_at.clone(),
            code.minted_by_family.clone(),
            code.issued_family_id.clone(),
        ],
    )
    .await
    .map_err(map_libsql_err)?;
    Ok(())
}

pub(crate) async fn find_auth_code_by_hash(
    db: &LibsqlDb,
    code_hash: &str,
) -> Result<Option<AuthCodeRow>, Error> {
    let conn = db.reader();
    let mut rows = conn
        .query(
            &format!("SELECT {AUTH_CODE_COLUMNS} FROM auth_codes WHERE code_hash = ?"),
            libsql::params![code_hash.to_string()],
        )
        .await
        .map_err(map_libsql_err)?;
    match rows.next().await.map_err(map_libsql_err)? {
        Some(row) => row_to_auth_code(&row).map(Some),
        None => Ok(None),
    }
}

/// Consume the code iff unconsumed and unexpired, recording `family_id` as
/// the session family it is redeemed into in the same `UPDATE`, so a code
/// is never consumed without naming the session a replay must revoke.
/// `now` is read only once SQLite's write lock is held (`BEGIN IMMEDIATE`),
/// not merely the process-local writer mutex: another connection's write
/// transaction can hold the database lock for up to `busy_timeout`, and a
/// timestamp taken before that wait would let a code that expired during
/// it still be redeemed.
pub(crate) async fn consume_auth_code(
    db: &LibsqlDb,
    id: &str,
    family_id: &str,
) -> Result<bool, Error> {
    let tx = db.write_tx().await?;
    let now = localdb_core::auth::rfc3339_from_now(0);
    let updated = tx
        .execute(
            "UPDATE auth_codes SET consumed_at = ?, issued_family_id = ?
             WHERE id = ? AND consumed_at IS NULL AND expires_at >= ?",
            libsql::params![now.clone(), family_id.to_string(), id.to_string(), now],
        )
        .await
        .map_err(map_libsql_err);
    let n = match updated {
        Ok(n) => n,
        Err(e) => {
            tx.rollback().await?;
            return Err(e);
        }
    };
    tx.commit().await?;
    Ok(n > 0)
}
