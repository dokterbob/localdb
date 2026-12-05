//! Instantiates the shared `AuthStore` contract suite
//! (`crate::auth::contract`) against `FakeAuthStore`. `FakeAuthStore` never
//! checks a grant's store name against a `stores` table, so the factory
//! needs no provisioning beyond a fresh, empty store, and nothing to guard
//! — the second element of the factory's pair is `()`.

use std::sync::Arc;

use super::FakeAuthStore;

crate::auth_store_contract_tests!(|| async { (Arc::new(FakeAuthStore::new()), ()) });
