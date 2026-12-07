use localdb_core::auth::{StoreGrantRow, UserRow};
use localdb_core::Error;

use super::sql::row_to_store_grant;
use crate::connection::{map_libsql_err, LibsqlDb};

pub(crate) async fn grant_store(db: &LibsqlDb, grant: &StoreGrantRow) -> Result<(), Error> {
    let conn = db.writer().await;
    grant_store_on(&conn, grant).await
}

async fn grant_store_on(conn: &libsql::Connection, grant: &StoreGrantRow) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO store_grants (store_id, user_id, granted_by, created_at)
         VALUES (?, ?, ?, ?)
         ON CONFLICT(store_id, user_id) DO UPDATE SET
             granted_by = excluded.granted_by,
             created_at = excluded.created_at",
        libsql::params![
            grant.store_id.clone(),
            grant.user_id.clone(),
            grant.granted_by.clone(),
            grant.created_at.clone(),
        ],
    )
    .await
    .map_err(map_libsql_err)?;
    Ok(())
}

pub(crate) async fn revoke_store_grant(
    db: &LibsqlDb,
    store_id: &str,
    user_id: &str,
) -> Result<bool, Error> {
    let conn = db.writer().await;
    let n = conn
        .execute(
            "DELETE FROM store_grants WHERE store_id = ? AND user_id = ?",
            libsql::params![store_id.to_string(), user_id.to_string()],
        )
        .await
        .map_err(map_libsql_err)?;
    Ok(n > 0)
}

pub(crate) async fn list_grants_for_user(
    db: &LibsqlDb,
    user_id: &str,
) -> Result<Vec<StoreGrantRow>, Error> {
    let conn = db.reader();
    let mut rows = conn
        .query(
            "SELECT store_id, user_id, granted_by, created_at \
             FROM store_grants WHERE user_id = ? ORDER BY created_at",
            libsql::params![user_id.to_string()],
        )
        .await
        .map_err(map_libsql_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_libsql_err)? {
        out.push(row_to_store_grant(&row)?);
    }
    Ok(out)
}

pub(crate) async fn list_grants_for_store(
    db: &LibsqlDb,
    store_id: &str,
) -> Result<Vec<StoreGrantRow>, Error> {
    let conn = db.reader();
    let mut rows = conn
        .query(
            "SELECT store_id, user_id, granted_by, created_at \
             FROM store_grants WHERE store_id = ? ORDER BY created_at",
            libsql::params![store_id.to_string()],
        )
        .await
        .map_err(map_libsql_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_libsql_err)? {
        out.push(row_to_store_grant(&row)?);
    }
    Ok(out)
}

/// Grant `user` every store `invite_id` still names, on behalf of the
/// invite's creator and dated at the user's own creation. Copies the rows
/// straight out of `invite_store_grants` on `conn`, so run inside a
/// redemption or approval transaction it grants exactly the stores that
/// still exist at commit time — a store deleted since the caller read the
/// invite has already cascaded out of that table. Same upsert as
/// `grant_store_on`, so a pair that already exists keeps one row.
pub(super) async fn grant_invite_stores_on(
    conn: &libsql::Connection,
    invite_id: &str,
    user: &UserRow,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO store_grants (store_id, user_id, granted_by, created_at)
         SELECT g.store_id, ?, i.created_by, ?
         FROM invite_store_grants g JOIN invites i ON i.id = g.invite_id
         WHERE g.invite_id = ?
         ON CONFLICT(store_id, user_id) DO UPDATE SET
             granted_by = excluded.granted_by,
             created_at = excluded.created_at",
        libsql::params![
            user.id.clone(),
            user.created_at.clone(),
            invite_id.to_string()
        ],
    )
    .await
    .map_err(map_libsql_err)?;
    Ok(())
}

/// The ids of every store `user_id` holds a grant on, sorted, read on
/// `conn` — inside a redemption transaction, exactly the stores it just
/// granted the user it created.
pub(super) async fn granted_store_ids_on(
    conn: &libsql::Connection,
    user_id: &str,
) -> Result<Vec<String>, Error> {
    let mut rows = conn
        .query(
            "SELECT store_id FROM store_grants WHERE user_id = ? ORDER BY store_id",
            [user_id],
        )
        .await
        .map_err(map_libsql_err)?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_libsql_err)? {
        ids.push(row.get::<String>(0).map_err(map_libsql_err)?);
    }
    Ok(ids)
}
