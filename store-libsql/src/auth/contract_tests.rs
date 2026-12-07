//! Instantiates the shared `AuthStore` contract suite
//! (`localdb_core::auth::contract`) against `LibsqlAuthStore`, backed by a
//! real tmpdir libsql database built the same public way
//! `store-libsql/src/auth/tests.rs`'s own `make_store` helper does
//! (`SqliteBackend::open` + `SqliteBackend::auth_store()`).
//!
//! `store_grants.store_id` and `invite_store_grants.store_id` reference
//! `stores(id)`, so every factory call also provisions one real `stores`
//! row — [`localdb_core::auth::contract::shared_store`], whose id is
//! [`localdb_core::auth::contract::SHARED_STORE_ID`] — before handing the
//! store to the suite. The `FakeAuthStore` instantiation in `core` needs no
//! equivalent step, since the fake never checks a store id.
//!
//! The factory returns the store paired with its own `TempDir`: the
//! generated test destructures the pair, passes only the store into the
//! case function, and keeps the `TempDir` alive (as `_guard`) until the
//! test's own scope ends. Every case function consumes its `Arc<S>` by
//! value and drops the last reference before returning, so the store (and
//! the connection it holds) is always gone before the tempdir is removed —
//! no leaked directory per case, and no risk of deleting the backing file
//! out from under a still-open connection.

use std::sync::Arc;

use localdb_core::auth::contract::shared_store;
use localdb_core::{StoreBackend, StoreBackendConfig, VectorEncoding};
use tempfile::TempDir;

use super::LibsqlAuthStore;
use crate::SqliteBackend;

async fn make_contract_store() -> (Arc<LibsqlAuthStore>, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("localdb.db");
    let backend = SqliteBackend::open(StoreBackendConfig::local_path(
        path,
        4,
        VectorEncoding::Float32,
    ))
    .await
    .unwrap();
    backend.upsert_store(&shared_store()).await.unwrap();
    let auth_store = Arc::new(backend.auth_store());
    // `LibsqlAuthStore` holds its own clone of the underlying `Arc<LibsqlDb>`
    // (`SqliteBackend::auth_store`), so dropping `backend` here is safe.
    (auth_store, dir)
}

localdb_core::auth_store_contract_tests!(|| async { make_contract_store().await });
