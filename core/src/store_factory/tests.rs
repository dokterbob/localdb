use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use super::*;
use crate::backend::{DocumentInfo, SourceRow, StoreBackendConfig, TableSize};
use crate::store::RetrievalStore;

/// A `StoreBackend` holding only the store registry `set_store_visibility`
/// reads and writes; every other operation is an unreachable stub.
#[derive(Default)]
struct RegistryBackend {
    stores: Mutex<Vec<StoreRow>>,
}

impl RegistryBackend {
    fn with_store(name: &str, visibility: StoreVisibility) -> (Self, StoreRow) {
        let policy = IndexingPolicyConfig::default();
        let row = default_store_row(name, visibility, &policy, "v1").unwrap();
        let backend = Self {
            stores: Mutex::new(vec![row.clone()]),
        };
        (backend, row)
    }
}

#[async_trait]
impl StoreBackend for RegistryBackend {
    async fn open(_config: StoreBackendConfig) -> Result<Self, Error> {
        unimplemented!("never constructed via the trait's own open()")
    }
    async fn upsert_store(&self, store: &StoreRow) -> Result<(), Error> {
        let mut stores = self.stores.lock().unwrap();
        stores.retain(|s| s.id != store.id);
        stores.push(store.clone());
        Ok(())
    }
    async fn delete_store(&self, _id: &str) -> Result<bool, Error> {
        unimplemented!("not a visibility change")
    }
    async fn get_store(&self, _id: &str) -> Result<Option<StoreRow>, Error> {
        unimplemented!("stores are looked up by name")
    }
    async fn get_store_by_name(&self, name: &str) -> Result<Option<StoreRow>, Error> {
        let stores = self.stores.lock().unwrap();
        Ok(stores.iter().find(|s| s.name == name).cloned())
    }
    async fn list_stores(&self) -> Result<Vec<StoreRow>, Error> {
        Ok(self.stores.lock().unwrap().clone())
    }
    async fn upsert_source(&self, _source: &SourceRow) -> Result<(), Error> {
        unimplemented!("not a store operation")
    }
    async fn delete_source(&self, _id: &str) -> Result<bool, Error> {
        unimplemented!("not a store operation")
    }
    async fn get_source(&self, _id: &str) -> Result<Option<SourceRow>, Error> {
        unimplemented!("not a store operation")
    }
    async fn list_sources(&self, _store_id: &str) -> Result<Vec<SourceRow>, Error> {
        unimplemented!("not a store operation")
    }
    async fn find_source_by_root_or_url(
        &self,
        _value: &str,
        _store_id: &str,
    ) -> Result<Option<SourceRow>, Error> {
        unimplemented!("not a store operation")
    }
    async fn update_source_feed_cache(
        &self,
        _id: &str,
        _feed_etag: Option<&str>,
        _feed_last_modified: Option<&str>,
        _feed_inputs_digest: Option<&str>,
    ) -> Result<bool, Error> {
        unimplemented!("not a store operation")
    }
    async fn find_document(
        &self,
        _doc_id: &str,
        _store_id: Option<&str>,
    ) -> Result<Option<DocumentInfo>, Error> {
        unimplemented!("not a store operation")
    }
    async fn list_documents(
        &self,
        _store_id: &str,
        _source_id: Option<&str>,
        _limit: Option<usize>,
        _offset: usize,
    ) -> Result<Vec<DocumentInfo>, Error> {
        unimplemented!("not a store operation")
    }
    async fn count_documents(
        &self,
        _store_id: &str,
        _source_id: Option<&str>,
    ) -> Result<u64, Error> {
        unimplemented!("not a store operation")
    }
    async fn retrieval_store(&self, _store_id: &str) -> Result<Arc<dyn RetrievalStore>, Error> {
        unimplemented!("not a store operation")
    }
    async fn largest_tables(&self, _limit: usize) -> Result<Vec<TableSize>, Error> {
        unimplemented!("not a store operation")
    }
}

/// Only the visibility changes, the persisted row is the returned one, and
/// setting the current value again succeeds.
#[tokio::test]
async fn set_store_visibility_replaces_only_the_visibility() {
    let (backend, original) = RegistryBackend::with_store("team", StoreVisibility::Private);
    for visibility in [
        StoreVisibility::Shared,
        StoreVisibility::Shared,
        StoreVisibility::Private,
    ] {
        let updated = set_store_visibility(&backend, "team", visibility.clone())
            .await
            .unwrap();
        let expected = StoreRow {
            visibility,
            ..original.clone()
        };
        assert_eq!(updated, expected);
        assert_eq!(backend.list_stores().await.unwrap(), vec![expected]);
    }
}

#[tokio::test]
async fn set_store_visibility_on_an_unknown_store_is_store_not_found() {
    let (backend, original) = RegistryBackend::with_store("team", StoreVisibility::Private);
    let err = set_store_visibility(&backend, "nope", StoreVisibility::Shared)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::StoreNotFound { id } if id == "nope"));
    assert_eq!(backend.list_stores().await.unwrap(), vec![original]);
}

#[test]
fn default_store_row_uses_explicit_context_for_libsql_row() -> Result<(), Error> {
    let policy = IndexingPolicyConfig::default();

    let row = default_store_row("test", StoreVisibility::Private, &policy, "v1")?;

    assert_eq!(row.id.len(), 26);
    assert!(row.id.chars().all(|c| c.is_ascii_alphanumeric()));
    assert_eq!(row.name, "test");
    assert_eq!(row.visibility, StoreVisibility::Private);
    assert_eq!(row.backend, "libsql");
    assert_eq!(row.indexing_policy, serde_json::to_string(&policy).unwrap());
    assert_eq!(row.policy_version, "v1");
    assert_eq!(row.created_at, "2026-06-10T12:00:00Z");

    Ok(())
}
