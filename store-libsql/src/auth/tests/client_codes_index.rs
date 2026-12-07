//! `idx_auth_codes_client` must exist on every path a database can take to
//! head, and SQLite must actually use it for the three "never used" probes
//! `prune_and_create_oauth_client` runs — authorization codes are never
//! deleted, so without it each probe scans every code ever issued, once per
//! client, while holding the write lock.

use std::path::Path;

use libsql::{Builder, Connection};
use localdb_core::VectorEncoding;
use tempfile::tempdir;

use crate::auth::clients::{COUNT_UNUSED_SQL, EVICT_OLDEST_UNUSED_SQL, PRUNE_UNUSED_SQL};
use crate::migrations::baseline::create_baseline_schema;
use crate::migrations::chain::{head_version_current, migrations, BASELINE_VERSION};
use crate::migrations::runner::apply_pending;
use crate::migrations::MigrationContext;

const INDEX: &str = "idx_auth_codes_client";

fn ctx() -> MigrationContext {
    MigrationContext {
        embedding_dim: 4,
        encoding: VectorEncoding::Float32,
    }
}

async fn open_conn(path: &Path) -> (libsql::Database, Connection) {
    let db = Builder::new_local(path).build().await.unwrap();
    let conn = db.connect().unwrap();
    (db, conn)
}

async fn index_exists(conn: &Connection, name: &str) -> bool {
    let mut rows = conn
        .query(
            "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?",
            libsql::params![name.to_string()],
        )
        .await
        .unwrap();
    rows.next().await.unwrap().is_some()
}

/// The `detail` column of `EXPLAIN QUERY PLAN sql`, one entry per plan row.
async fn query_plan(conn: &Connection, sql: &str, params: Vec<libsql::Value>) -> Vec<String> {
    let mut rows = conn
        .query(&format!("EXPLAIN QUERY PLAN {sql}"), params)
        .await
        .unwrap();
    let mut details = Vec::new();
    while let Some(row) = rows.next().await.unwrap() {
        details.push(row.get::<String>(3).unwrap());
    }
    details
}

/// Every probe's plan must search `auth_codes` through the index — a
/// `USING INDEX` or `USING COVERING INDEX` step naming it.
async fn assert_probes_use_index(conn: &Connection) {
    let builtin = libsql::Value::Text("localdb-cli".to_string());
    let probes: [(&str, &str, Vec<libsql::Value>); 3] = [
        (
            "prune",
            PRUNE_UNUSED_SQL,
            vec![
                builtin.clone(),
                libsql::Value::Text("2026-01-01T00:00:00Z".to_string()),
            ],
        ),
        ("count", COUNT_UNUSED_SQL, vec![builtin.clone()]),
        (
            "evict",
            EVICT_OLDEST_UNUSED_SQL,
            vec![builtin.clone(), libsql::Value::Integer(1)],
        ),
    ];
    for (label, sql, params) in probes {
        let plan = query_plan(conn, sql, params).await;
        let uses_index = plan.iter().any(|detail| {
            detail.contains("auth_codes")
                && (detail.contains(&format!("USING INDEX {INDEX}"))
                    || detail.contains(&format!("USING COVERING INDEX {INDEX}")))
        });
        assert!(
            uses_index,
            "{label} probe must search auth_codes via {INDEX}; plan: {plan:?}"
        );
    }
}

#[tokio::test]
async fn create_schema_indexes_auth_codes_client_and_probes_use_it() {
    let dir = tempdir().unwrap();
    let (_db, conn) = open_conn(&dir.path().join("fresh.db")).await;
    crate::schema::create_schema(&conn, 4, VectorEncoding::Float32)
        .await
        .unwrap();

    assert!(index_exists(&conn, INDEX).await);
    assert_probes_use_index(&conn).await;
}

/// A pre-auth (v8) database migrated to head gets the index from the auth
/// tables' own migration step, and the probes use it there too.
#[tokio::test]
async fn migrating_v8_database_to_head_adds_auth_codes_client_index() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("v8.db");
    {
        let (_db, conn) = open_conn(&path).await;
        create_baseline_schema(&conn, &ctx()).await.unwrap();
        let chain = migrations();
        let v8 = (8 - BASELINE_VERSION) as usize;
        apply_pending(&conn, &chain[..v8], &ctx()).await.unwrap();
        assert!(!index_exists(&conn, INDEX).await);
    }

    let report = crate::migrate_store(&path, &ctx(), false).await.unwrap();
    assert_eq!(report.from_version, 8);
    assert_eq!(report.to_version, head_version_current());

    let (_db, conn) = open_conn(&path).await;
    assert!(index_exists(&conn, INDEX).await);
    assert_probes_use_index(&conn).await;
}
