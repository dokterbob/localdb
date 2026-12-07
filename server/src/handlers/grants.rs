//! `GET/POST /v1/stores/{name}/grants`, `DELETE /v1/stores/{name}/grants/{user}`
//! — D7 store-grant management (specs/05-surfaces.md §3.1). Admin-only:
//! only admins may grant/revoke a member's read access to a `shared` store.
//! Grants against a `private` store are rejected by `core` itself
//! (`AuthService::grant_store`) — this layer resolves the `{name}` path
//! segment to the store's row once, passes that row on, and surfaces
//! whatever `core` decides. Grants are keyed on the store's id.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Extension, Json,
};
use serde::{Deserialize, Serialize};

use localdb_core::auth::{AuthStore as _, Principal, StoreRef};
use localdb_core::Error as CoreError;
use localdb_core::StoreRow;

use super::require_principal;
use crate::error::ApiError;
use crate::state::AppState;

/// A store grant as returned by the API: the store as `{id, name}`, and the
/// user's name resolved alongside its ID for display convenience.
#[derive(Debug, Serialize)]
pub struct GrantView {
    pub store: StoreRef,
    pub user_id: String,
    pub user_name: String,
    pub granted_by: String,
    pub created_at: String,
}

/// A revoked grant as `DELETE .../grants/{user}` reports it: the store and
/// user the route resolved its path segments to, so a caller learns which
/// store (by id) lost the grant, the same `store` shape `GrantView` has.
#[derive(Debug, Serialize)]
pub struct RevokedGrantView {
    pub store: StoreRef,
    pub user_id: String,
    pub user_name: String,
}

fn store_ref(store: &StoreRow) -> StoreRef {
    StoreRef {
        id: store.id.clone(),
        name: store.name.clone(),
    }
}

/// `GET /v1/stores/{name}/grants`: admin-only, lists every grant on the
/// named store.
pub async fn list_grants(
    State(state): State<AppState>,
    principal: Option<Extension<Principal>>,
    Path(store_name): Path<String>,
) -> Result<Json<Vec<GrantView>>, ApiError> {
    require_principal(principal)?
        .require_admin()
        .map_err(ApiError)?;
    // Resolving the name makes an unknown store a 404, not an empty list.
    let store = state.store_row(&store_name).await?;

    let grants = state.auth_store().list_grants_for_store(&store.id).await?;
    let mut out = Vec::with_capacity(grants.len());
    for g in grants {
        let user_name = state
            .auth_store()
            .get_user(&g.user_id)
            .await?
            .map(|u| u.name)
            .unwrap_or_else(|| g.user_id.clone());
        out.push(GrantView {
            store: store_ref(&store),
            user_id: g.user_id,
            user_name,
            granted_by: g.granted_by,
            created_at: g.created_at,
        });
    }
    Ok(Json(out))
}

#[derive(Debug, Deserialize)]
pub struct CreateGrantRequest {
    /// The grantee, by user name or ID (see `AuthService::resolve_user`).
    pub user: String,
}

/// `POST /v1/stores/{name}/grants`: admin-only, grants `req.user` read
/// access to `store_name`. Rejected (`forbidden`) if the store is
/// `private` — only `shared` stores are grantable (D7).
pub async fn create_grant(
    State(state): State<AppState>,
    principal: Option<Extension<Principal>>,
    Path(store_name): Path<String>,
    Json(req): Json<CreateGrantRequest>,
) -> Result<(StatusCode, Json<GrantView>), ApiError> {
    let principal = require_principal(principal)?;
    principal.require_admin().map_err(ApiError)?;

    let store = state.store_row(&store_name).await?;
    let user = state.auth().resolve_user(&req.user).await?;

    state
        .auth()
        .grant_store(&store, &user.id, &principal.user_id)
        .await?;

    // Read the row back rather than fabricating `created_at`/`granted_by`
    // locally, so the response reflects exactly what was persisted.
    let grant = state
        .auth_store()
        .list_grants_for_user(&user.id)
        .await?
        .into_iter()
        .find(|g| g.store_id == store.id)
        .ok_or_else(|| CoreError::Internal {
            message: "grant_store succeeded but the row cannot be found".to_string(),
            correlation_id: "grants_create_readback".to_string(),
        })?;

    Ok((
        StatusCode::CREATED,
        Json(GrantView {
            store: store_ref(&store),
            user_id: user.id,
            user_name: user.name,
            granted_by: grant.granted_by,
            created_at: grant.created_at,
        }),
    ))
}

/// `DELETE /v1/stores/{name}/grants/{user}`: admin-only, revokes `user`'s
/// (name or ID) grant on the store currently named `store_name` — an
/// unknown name is a 404 like the other grant routes. Answers `200` with the
/// store and user it resolved.
pub async fn delete_grant(
    State(state): State<AppState>,
    principal: Option<Extension<Principal>>,
    Path((store_name, user_ident)): Path<(String, String)>,
) -> Result<Json<RevokedGrantView>, ApiError> {
    require_principal(principal)?
        .require_admin()
        .map_err(ApiError)?;
    let store = state.store_row(&store_name).await?;
    let user = state.auth().resolve_user(&user_ident).await?;
    let revoked = state.auth().revoke_store(&store.id, &user.id).await?;
    if !revoked {
        return Err(ApiError(CoreError::InvalidRequest {
            message: format!("no grant for user '{user_ident}' on store '{store_name}'"),
        }));
    }
    Ok(Json(RevokedGrantView {
        store: store_ref(&store),
        user_id: user.id,
        user_name: user.name,
    }))
}
