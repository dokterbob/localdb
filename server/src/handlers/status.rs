use super::require_principal;
use axum::{extract::State, Extension, Json};
use axum_extra::extract::Query;
use localdb_core::auth::{Principal, Role};
use serde::{Deserialize, Serialize};

use localdb_core::{resolve_named_stores, Error, StoreRow, TableSize};

use crate::error::ApiError;
use crate::state::{store_visibility_to_str, AppState};

/// One store's status figures, mirroring the embedded CLI's
/// `cmds::status::StoreStatusEntry` (issue #187 stage 5) — the two must stay
/// in lockstep or `localdb status` would render different numbers depending
/// on whether a daemon happens to be running.
#[derive(Debug, Serialize)]
pub struct StoreStatusRecord {
    pub name: String,
    pub visibility: String,
    pub backend: String,
    /// `None` when `RetrievalStore::stats()` failed for this store (e.g. a
    /// corrupt or mid-migration store) — `status` must keep reporting on the
    /// daemon state and the other stores rather than aborting outright.
    pub document_count: Option<u64>,
    pub chunk_count: Option<u64>,
}

/// The shared `localdb.db` file's on-disk figures — reported once, not
/// per-store (specs/03-config.md: one physical file backs every store).
#[derive(Debug, Serialize)]
pub struct DatabaseStatus {
    pub path: String,
    pub exists: bool,
    pub size_bytes: Option<u64>,
    pub wal_size_bytes: Option<u64>,
    pub total_size_bytes: u64,
    pub bytes_per_chunk: Option<u64>,
    pub largest_tables: Vec<TableSize>,
}

/// How many rows `largest_tables` reports — matches the embedded CLI's
/// `cmds::status::LARGEST_TABLES_LIMIT`.
const LARGEST_TABLES_LIMIT: usize = 5;

#[derive(Debug, Serialize)]
pub struct StatusResponse {
    pub daemon: bool,
    pub store_count: usize,
    pub source_count: usize,
    pub job_count: usize,
    /// Per-store figures (issue #187 stage 5) — added so the CLI's
    /// daemon-routed `status` can render identically to embedded `status`
    /// instead of only reporting a bare `store_count`.
    pub stores: Vec<StoreStatusRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<DatabaseStatus>,
    /// Optional capabilities this daemon supports, so a newer client can tell
    /// whether an older running daemon will honour a request before sending
    /// it. `SearchRequest` does not reject unknown fields, so a
    /// daemon predating a feature silently ignores its parameters and answers
    /// as though they were never sent — for search filters that means
    /// returning unfiltered results to a caller who asked for a narrow scope.
    ///
    /// Grow this list when adding a request parameter whose absence changes
    /// the answer rather than merely omitting detail. A client must treat an
    /// absent or unknown name as "unsupported": daemons older than this field
    /// omit it entirely.
    pub features: Vec<String>,
}

/// Capability advertised by [`StatusResponse::features`] when `POST
/// /v1/search` honours the `dedup` passage-grouping mode
/// ([`localdb_core::SearchDedup`]).
pub const FEATURE_SEARCH_DEDUP: &str = "search_dedup";

/// Capability advertised by [`StatusResponse::features`] when `POST
/// /v1/search` honours [`localdb_core::SearchFilters`].
pub const FEATURE_SEARCH_FILTERS: &str = "search_filters";

/// Capability advertised by [`StatusResponse::features`] when `POST
/// /v1/jobs` honours a request's `refetch` key (`localdb index --refetch`).
/// An older daemon has no `deny_unknown_fields` on its job-request body, so
/// it would silently drop the key and run an ordinary gated job while
/// reporting success — the CLI must confirm this before submitting.
pub const FEATURE_REFETCH: &str = "refetch";

/// `GET /status` query params: a repeatable `?store=` scopes the response to
/// specific stores, mirroring CLI `--store` (issue #187 review, finding F7).
/// `Vec<String>` + `#[serde(default)]`, not `Option<Vec<_>>` —
/// `axum_extra::extract::Query`'s own guidance for correctly handling zero,
/// one, or many repeated params of the same name.
#[derive(Debug, Deserialize)]
pub struct StatusQuery {
    #[serde(default)]
    pub store: Vec<String>,
}

/// Resolve `?store=` names against the DB-backed store list, reading raw
/// `StoreRow`s (name/id/visibility/backend) rather than the parsed
/// `EffectiveConfig` — `get_status` never reads a store's parsed
/// `.indexing` policy, so it must not require every store's
/// `indexing_policy` JSON to parse just to answer a scoped (or unscoped)
/// status request (Codex review finding G2, issue #187 PR #212). Empty
/// `names` lists every store; a non-empty list resolves through the same
/// `resolve_named_stores` helper the embedded CLI's `resolve_store_scope_inner`
/// (`cli/src/app_db.rs`) uses, so an unknown name is `Error::StoreNotFound`
/// (→ 404) in both surfaces alike.
async fn resolve_status_scope(state: &AppState, names: &[String]) -> Result<Vec<StoreRow>, Error> {
    if names.is_empty() {
        return state.backend().list_stores().await;
    }
    resolve_named_stores(state.backend(), names).await
}

pub async fn get_status(
    State(state): State<AppState>,
    principal: Option<Extension<Principal>>,
    Query(query): Query<StatusQuery>,
) -> Result<Json<StatusResponse>, ApiError> {
    let principal = require_principal(principal)?;
    let mut scoped_stores = resolve_status_scope(&state, &query.store).await?;
    if !query.store.is_empty() {
        for store in &scoped_stores {
            principal.require_read_store(&store.id, &store.name, store.visibility.clone())?;
        }
    }
    scoped_stores.retain(|s| principal.can_read_store(&s.id, s.visibility.clone()));
    let store_count = scoped_stores.len();

    let mut source_count = 0;
    let mut stores = Vec::with_capacity(scoped_stores.len());
    for store in &scoped_stores {
        // Best-effort, exactly like the stats call just below: a single
        // store's source listing failing (e.g. a corrupt or mid-migration
        // store) must not blank out the whole status report — it simply
        // doesn't contribute to `source_count`.
        if let Ok(sources) = state.list_sources(store).await {
            source_count += sources.len();
        }

        // Best-effort, exactly like the embedded path's
        // `gather_store_status`: a single corrupt or mid-migration store
        // must not blank out the whole status report.
        let stats = match state.backend().retrieval_store(&store.id).await {
            Ok(retrieval) => retrieval.stats().await.ok(),
            Err(_) => None,
        };
        stores.push(StoreStatusRecord {
            name: store.name.clone(),
            visibility: store_visibility_to_str(&store.visibility).to_string(),
            backend: store.backend.clone(),
            document_count: stats.as_ref().map(|s| s.document_count),
            chunk_count: stats.as_ref().map(|s| s.chunk_count),
        });
    }

    let jobs = state.job_queue().list_jobs_with_store_ids().await;

    let database = if principal.role == Role::Admin {
        let db_path = state.data_dir().join("localdb.db");
        let db_size = localdb_core::compute_db_file_size(&db_path);
        let total_chunks: u64 = stores.iter().filter_map(|s| s.chunk_count).sum();
        let largest_tables = state
            .backend()
            .largest_tables(LARGEST_TABLES_LIMIT)
            .await
            .unwrap_or_default();
        Some(DatabaseStatus {
            path: db_path.display().to_string(),
            exists: db_size.main_bytes.is_some(),
            size_bytes: db_size.main_bytes,
            wal_size_bytes: db_size.wal_bytes,
            total_size_bytes: db_size.total_bytes(),
            bytes_per_chunk: localdb_core::bytes_per_chunk(db_size.total_bytes(), total_chunks),
            largest_tables,
        })
    } else {
        None
    };

    Ok(Json(StatusResponse {
        daemon: true,
        store_count,
        source_count,
        job_count: if principal.role == Role::Admin {
            jobs.len()
        } else {
            // Matched on the store row each job was submitted for, never on
            // `IndexJob.store_id` (the store's name): a job on a deleted
            // store must not count toward a different store that later took
            // its name.
            jobs.iter()
                .filter(|(_, row_id)| {
                    row_id
                        .as_deref()
                        .is_some_and(|row_id| scoped_stores.iter().any(|s| s.id == row_id))
                })
                .count()
        },
        stores,
        features: vec![
            FEATURE_SEARCH_DEDUP.to_string(),
            FEATURE_SEARCH_FILTERS.to_string(),
            FEATURE_REFETCH.to_string(),
        ],
        database,
    }))
}
