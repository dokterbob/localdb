use crate::backend::{StoreBackend, StoreRow};
use crate::config::schema::IndexingPolicyConfig;
use crate::error::Error;
use crate::ids::new_ulid;
use crate::ingestion::now_rfc3339;
use crate::types::StoreVisibility;

pub fn default_store_row(
    name: &str,
    visibility: StoreVisibility,
    indexing_policy: &IndexingPolicyConfig,
    policy_version: &str,
) -> Result<StoreRow, Error> {
    Ok(StoreRow {
        id: new_ulid(),
        name: name.to_string(),
        visibility,
        backend: "libsql".to_string(),
        indexing_policy: serde_json::to_string(indexing_policy).map_err(|e| Error::Internal {
            message: format!("cannot serialize indexing policy: {e}"),
            correlation_id: "store_factory_serialize".into(),
        })?,
        policy_version: policy_version.to_string(),
        created_at: now_rfc3339(),
    })
}

/// Set the visibility of the store named `name`, leaving every other field
/// as it is, and return the resulting row. Setting the value the store
/// already has succeeds; an unknown name is `Error::StoreNotFound`.
///
/// Grants and invites are not touched: access is evaluated against the
/// store's visibility on every request, so those of a store made private are
/// inert until it is shared again.
pub async fn set_store_visibility(
    backend: &dyn StoreBackend,
    name: &str,
    visibility: StoreVisibility,
) -> Result<StoreRow, Error> {
    let row = backend
        .get_store_by_name(name)
        .await?
        .ok_or_else(|| Error::StoreNotFound {
            id: name.to_string(),
        })?;
    let updated = StoreRow { visibility, ..row };
    backend.upsert_store(&updated).await?;
    Ok(updated)
}

#[cfg(test)]
mod tests;
