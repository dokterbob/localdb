//! Axum route handlers for the HTTP API.
//!
//! Every handler receives `State<AppState>` and returns a JSON response or
//! `ApiError`. The URL paths follow the resource list in specs/05-surfaces.md §3.
//!
//! Routes mounted at `/v1`:
//!   GET  /stores                  — list stores
//!   POST /stores                  — create runtime-owned store
//!   GET  /stores/:name            — get store by name
//!   PATCH /stores/:name           — update runtime-owned store
//!   DELETE /stores/:name          — delete runtime-owned store
//!   GET  /stores/:name/sources    — list sources for a store
//!   POST /stores/:name/sources    — add source to a store
//!   DELETE /sources/:id           — remove a source by ID
//!   GET  /stores/:name/documents  — list documents in a store
//!   GET  /documents/:id           — get document by ID
//!   POST /search                  — hybrid search
//!   GET  /jobs                    — list every job
//!   POST /jobs                    — submit index job
//!   GET  /jobs/:id                — get job by ID
//!   DELETE /jobs/:id              — cancel a queued or running job
//!   GET  /jobs/:id/events         — stream live job progress (SSE)
//!   GET  /status                  — daemon status
//!   GET  /config                  — resolved config (startup snapshot; no hot-reload)
//!   GET  /auth/me                 — the caller's authenticated principal

use axum::Extension;
use serde::{Deserialize, Serialize};

use localdb_core::{auth::Principal, Error as CoreError};

use crate::error::ApiError;

mod auth;
mod config;
mod discovery;
mod documents;
mod grants;
mod invites;
mod jobs;
mod keys;
mod search;
mod sources;
mod status;
mod stores;
mod users;

pub use auth::get_me;
pub use config::get_config;
pub use discovery::{oauth_authorization_server, oauth_protected_resource};

pub use grants::{create_grant, delete_grant, list_grants};
pub use invites::{
    approve_request as approve_access_request, create_invite, deny_request as deny_access_request,
    list_access_requests, list_invites, poll_request as poll_access_request,
    redeem_invite as redeem_invite_public, revoke_invite,
};

pub use documents::{get_document, list_documents};
pub use jobs::{cancel_job, create_job, get_job, job_events, list_jobs};
pub use keys::{create_key, list_keys, revoke_key};
pub use search::search;
pub use sources::{create_source, delete_source, list_sources};
pub use status::get_status;
pub use stores::{create_store, delete_store, get_store, list_stores, patch_store};
pub use users::{create_user, delete_user, list_users, patch_user};

#[cfg(test)]
mod tests;

/// Pull the `Principal` the `require_auth` middleware inserted out of the
/// request extensions, failing closed (`Unauthorized`) if it is absent —
/// mirrors `handlers::auth::get_me`'s existing convention. A missing
/// extension means this route was reached without the auth layer running
/// (e.g. a handler unit test that builds a bare router with no
/// `require_auth` layer); every real request path always carries one,
/// `Principal::local_trust()` included in open mode.
pub(crate) fn require_principal(
    principal: Option<Extension<Principal>>,
) -> Result<Principal, ApiError> {
    principal.map(|Extension(p)| p).ok_or_else(|| {
        ApiError(CoreError::Unauthorized {
            message: "no authenticated principal on this request".to_string(),
        })
    })
}

/// Cursor-based pagination parameters (from specs/05-surfaces.md §3).
#[derive(Debug, Deserialize)]
pub struct PaginationParams {
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

fn default_limit() -> usize {
    20
}

pub(crate) fn parse_cursor(cursor: Option<&str>) -> Result<usize, ApiError> {
    match cursor {
        None => Ok(0),
        Some(s) => s.parse::<usize>().map_err(|_| {
            ApiError(localdb_core::Error::InvalidRequest {
                message: format!(
                    "invalid pagination cursor '{s}'; expected a non-negative integer"
                ),
            })
        }),
    }
}

/// Reject `?limit=0` on a list endpoint rather than reinterpreting it.
///
/// A zero limit truncates every page to empty while `PaginatedList::new`'s
/// `next_cursor` still advances by the unchanged offset (`offset + 0 <
/// total`), so a client following cursors would loop forever on the same
/// empty page. Rejecting outright — rather than clamping up to 1 — matches
/// the MCP `list_documents`/`get_chunks` tools' own `resolve_limit`
/// (`mcp/src/tools/mod.rs`): clamping `0` up to `1` would silently return an
/// item the caller did not ask for.
pub(crate) fn parse_limit(limit: usize) -> Result<usize, ApiError> {
    if limit == 0 {
        return Err(ApiError(localdb_core::Error::InvalidRequest {
            message: "limit must be at least 1".to_string(),
        }));
    }
    Ok(limit)
}

#[cfg(test)]
mod parse_limit_tests {
    use super::parse_limit;

    #[test]
    fn zero_is_rejected_as_invalid_request() {
        let err = parse_limit(0).expect_err("limit=0 must be rejected");
        match err.0 {
            localdb_core::Error::InvalidRequest { .. } => {}
            other => panic!("expected InvalidRequest, got {other:?}"),
        }
    }

    #[test]
    fn nonzero_passes_through_unchanged() {
        assert_eq!(parse_limit(1).unwrap(), 1);
        assert_eq!(parse_limit(20).unwrap(), 20);
        assert_eq!(parse_limit(usize::MAX).unwrap(), usize::MAX);
    }
}

/// A paginated list response.
#[derive(Debug, Serialize)]
pub struct PaginatedList<T: Serialize> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
    pub total: usize,
}

impl<T: Serialize> PaginatedList<T> {
    pub(crate) fn new(mut items: Vec<T>, offset: usize, limit: usize, total: usize) -> Self {
        // `offset + limit` is unchecked-add territory (issue #187 review,
        // finding G3, sibling of the same bug in `search_service`): a
        // client-supplied `?cursor=` near `usize::MAX` combined with any
        // `?limit=` could otherwise panic in debug or wrap in release. Unlike
        // `/v1/search`'s `resolve_page_end`, an overflow here is never a
        // usable page — the offset already exceeds any real list length — so
        // it is treated as end-of-list (`next_cursor: None`) rather than
        // rejected; the caller already sliced `items` with `.skip(offset)`,
        // which degrades to empty instead of panicking, so silently reporting
        // "no more pages" is consistent with the data actually returned.
        let next_cursor = match offset.checked_add(limit) {
            Some(page_end) if page_end < total => Some(format!("{page_end}")),
            _ => None,
        };
        items.truncate(limit);
        Self {
            items,
            next_cursor,
            total,
        }
    }
}

#[cfg(test)]
mod paginated_list_tests {
    use super::PaginatedList;

    #[test]
    fn new_computes_next_cursor_for_a_normal_page() {
        let list = PaginatedList::new(vec!["a", "b"], 0, 2, 5);
        assert_eq!(list.next_cursor.as_deref(), Some("2"));
    }

    #[test]
    fn new_with_offset_and_limit_near_usize_max_does_not_panic_and_has_no_next_cursor() {
        // A client-supplied `?cursor=` near `usize::MAX` paired with any
        // `?limit=` must not panic on the unchecked `offset + limit` this
        // regresses (issue #187 review, finding G3, sibling of the
        // search_service bug). No real list is ever this long, so treating
        // the overflow as end-of-list is correct, not just safe.
        let list = PaginatedList::new(Vec::<&str>::new(), usize::MAX, 1, 5);
        assert_eq!(list.next_cursor, None);
        assert!(list.items.is_empty());

        let list = PaginatedList::new(Vec::<&str>::new(), 10, usize::MAX, 5);
        assert_eq!(list.next_cursor, None);
    }
}

/// Resolve the stores a request may read, once, to their rows.
///
/// Every name in `requested` must exist (`StoreNotFound` otherwise) and be
/// readable by `principal` (`Forbidden` otherwise). The result is the
/// readable subset of `requested`, or of every store when `requested` is
/// empty. Callers pass these rows straight to the data calls, so the store
/// the authorization check passed is the store whose data is read.
pub(super) async fn readable_stores(
    state: &crate::state::AppState,
    principal: &localdb_core::auth::Principal,
    requested: &[String],
) -> Result<Vec<localdb_core::StoreRow>, ApiError> {
    let stores = state.backend().list_stores().await?;
    for name in requested {
        let store = stores
            .iter()
            .find(|s| &s.name == name)
            .ok_or_else(|| localdb_core::Error::StoreNotFound { id: name.clone() })?;
        principal.require_read_store(&store.id, &store.name, store.visibility.clone())?;
    }
    Ok(stores
        .into_iter()
        .filter(|s| {
            (requested.is_empty() || requested.contains(&s.name))
                && principal.can_read_store(&s.id, s.visibility.clone())
        })
        .collect())
}
