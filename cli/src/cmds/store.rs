use crate::daemon_client::{probe_daemon, DaemonState};
use localdb_core::{
    config::loader::ConfigLoader, store_factory::set_store_visibility, Error, StoreRow,
    StoreVisibility,
};
use serde_json::json;

use crate::{
    app_db::{
        apply_daemon_store_scope, default_store_row, load_config_lenient, load_config_scaffolded,
        open_app_db_lenient_or_exit, open_app_db_or_exit, reject_store_flag,
        resolve_store_scope_inner, AppDb, StoreScopePolicy, STORE_ADD_REJECT_MESSAGE,
        STORE_REMOVE_REJECT_MESSAGE, STORE_SET_VISIBILITY_REJECT_MESSAGE,
    },
    command_table::{dispatch, DaemonAwareCommand},
    daemon_client::{daemon_request_async, encode_path_segment, walk_daemon_pages, CliContext},
    normalize::{
        confirm_destructive, exit_err, print_json, validate_store_name, visibility_to_string,
    },
};

/// The store `store add` created or `store set-visibility` changed — rendered
/// identically regardless of transport: mode is not part of the result.
pub(crate) struct StoreOutcome {
    pub(crate) name: String,
    pub(crate) id: String,
    pub(crate) visibility: String,
}

impl StoreOutcome {
    /// Read the store out of a daemon's response. The daemon is the
    /// authority on what it stored; `name` and `visibility` are what was
    /// asked for, reported when a successful response omits them.
    fn from_daemon(
        body: &serde_json::Value,
        name: &str,
        visibility: &StoreVisibility,
    ) -> Result<Self, Error> {
        let field = |key: &str| body.get(key).and_then(|v| v.as_str());
        let id = field("id").ok_or_else(|| Error::Internal {
            message: "the daemon's response for the store is missing 'id'".to_string(),
            correlation_id: "daemon_store_shape".to_string(),
        })?;
        Ok(Self {
            name: field("name").unwrap_or(name).to_string(),
            id: id.to_string(),
            visibility: field("visibility")
                .unwrap_or(visibility_to_string(visibility))
                .to_string(),
        })
    }

    fn to_json(&self) -> serde_json::Value {
        json!({
            "status": "ok",
            "name": self.name,
            "id": self.id,
            "visibility": self.visibility,
        })
    }
}

impl From<StoreRow> for StoreOutcome {
    fn from(row: StoreRow) -> Self {
        Self {
            visibility: visibility_to_string(&row.visibility).to_string(),
            name: row.name,
            id: row.id,
        }
    }
}

// ---------------------------------------------------------------------------
// store add
// ---------------------------------------------------------------------------

pub(crate) struct StoreAddCmd<'a> {
    pub(crate) name: &'a str,
    pub(crate) visibility: StoreVisibility,
}

impl DaemonAwareCommand for StoreAddCmd<'_> {
    type Outcome = StoreOutcome;

    // `store add` names its store as a positional argument; `--store` is
    // rejected outright before `dispatch` ever runs (see `run_store_add_async`
    // below), so no variant here is ever consulted. `AllStores` is as good a
    // placeholder as any.
    const SCOPE_POLICY: StoreScopePolicy = StoreScopePolicy::AllStores;

    async fn run_daemon(&self, ctx: &CliContext, base_url: &str) -> Result<Self::Outcome, Error> {
        let url = format!("{base_url}/v1/stores");
        let body = json!({
            "name": self.name,
            "visibility": visibility_to_string(&self.visibility),
            "backend": "libsql",
        });
        let v =
            daemon_request_async(ctx, base_url, reqwest::Method::POST, &url, Some(body)).await?;
        StoreOutcome::from_daemon(&v, self.name, &self.visibility)
    }

    async fn run_embedded(
        &self,
        _ctx: &CliContext,
        _config_loader: &ConfigLoader,
        db: &AppDb,
    ) -> Result<Self::Outcome, Error> {
        if db.backend().get_store_by_name(self.name).await?.is_some() {
            return Err(Error::InvalidRequest {
                message: format!("store '{}' already exists", self.name),
            });
        }

        let store = default_store_row(self.name, self.visibility.clone(), db)?;
        db.backend().upsert_store(&store).await?;
        Ok(store.into())
    }
}

fn render_store_add(outcome: StoreOutcome, json_mode: bool) {
    if json_mode {
        print_json(&outcome.to_json());
    } else {
        println!("Added store: {}", outcome.name);
    }
}

/// `localdb store add <name> [--visibility <private|shared>]`
pub fn run_store_add(ctx: &CliContext, name: &str, visibility: StoreVisibility) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_store_add_async(ctx, name, visibility));
}

pub(crate) async fn run_store_add_async(ctx: &CliContext, name: &str, visibility: StoreVisibility) {
    // specs/05-surfaces.md §2.2: the store this command acts on is its
    // positional argument, so `-s` has nothing to select. It used to be
    // silently ignored — `localdb -s books store add x` created `x`, not
    // anything to do with `books` — which is the #178 failure mode (#201).
    reject_store_flag(ctx, STORE_ADD_REJECT_MESSAGE);

    // A9-safety: validate store name before anything else.
    if let Err(e) = validate_store_name(name) {
        exit_err(&e, ctx.json);
    }

    let config_loader = load_config_scaffolded(ctx).await;
    let outcome = dispatch(
        &StoreAddCmd { name, visibility },
        ctx,
        &config_loader,
        || open_app_db_or_exit(ctx, &config_loader),
    )
    .await;
    render_store_add(outcome, ctx.json);
}

// ---------------------------------------------------------------------------
// store list
// ---------------------------------------------------------------------------

/// One store, as `store list` reports it — identical fields whether sourced
/// from the embedded DB or a daemon's `GET /v1/stores`.
#[derive(Clone)]
pub(crate) struct StoreListEntry {
    pub(crate) name: String,
    pub(crate) visibility: String,
    pub(crate) backend: String,
}

pub(crate) struct StoreListCmd;

impl DaemonAwareCommand for StoreListCmd {
    type Outcome = Vec<StoreListEntry>;

    // specs/05-surfaces.md §2.2: `--store` filters; omitted -> every store.
    const SCOPE_POLICY: StoreScopePolicy = StoreScopePolicy::AllStores;

    async fn run_daemon(&self, ctx: &CliContext, base_url: &str) -> Result<Self::Outcome, Error> {
        // H2 (Codex review, PR #212): validate every requested name for
        // traversal-safety *before* `walk_daemon_pages` fires the first `GET
        // /v1/stores` request — mirrors the in-`run_daemon` loop idiom
        // `source remove` uses (`SourceRemoveCmd::run_daemon` above).
        // Previously `apply_daemon_store_scope` below was the only
        // validation, running only after the daemon had already been
        // queried.
        for name in &ctx.stores {
            validate_store_name(name)?;
        }
        let mut all: Vec<StoreListEntry> = Vec::new();
        walk_daemon_pages(ctx, base_url, "/v1/stores", |items| {
            for item in items {
                all.push(StoreListEntry {
                    name: item
                        .get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("?")
                        .to_string(),
                    visibility: item
                        .get("visibility")
                        .and_then(|n| n.as_str())
                        .unwrap_or("private")
                        .to_string(),
                    backend: item
                        .get("backend")
                        .and_then(|n| n.as_str())
                        .unwrap_or("?")
                        .to_string(),
                });
            }
            false
        })
        .await?;
        apply_daemon_store_scope(&all, |s| s.name.as_str(), ctx, Self::SCOPE_POLICY)
    }

    async fn run_embedded(
        &self,
        ctx: &CliContext,
        _config_loader: &ConfigLoader,
        db: &AppDb,
    ) -> Result<Self::Outcome, Error> {
        let runtime_stores = resolve_store_scope_inner(ctx, db, Self::SCOPE_POLICY).await?;
        Ok(runtime_stores
            .into_iter()
            .map(|s| StoreListEntry {
                name: s.name,
                visibility: visibility_to_string(&s.visibility).to_string(),
                backend: s.backend,
            })
            .collect())
    }
}

fn render_store_list(outcome: Vec<StoreListEntry>, json_mode: bool) {
    if json_mode {
        let all: Vec<serde_json::Value> = outcome
            .iter()
            .map(|s| json!({ "name": s.name, "visibility": s.visibility, "backend": s.backend }))
            .collect();
        print_json(&json!({ "stores": all }));
    } else if outcome.is_empty() {
        println!("No stores.");
    } else {
        for s in &outcome {
            println!("{}", store_list_line(s));
        }
    }
}

/// One `store list` line: the visibility decides whether a store can be
/// granted, so it is shown without `--json`.
fn store_list_line(entry: &StoreListEntry) -> String {
    format!("{} [{}] {}", entry.name, entry.backend, entry.visibility)
}

/// `localdb store list`
pub fn run_store_list(ctx: &CliContext) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_store_list_async(ctx));
}

pub(crate) async fn run_store_list_async(ctx: &CliContext) {
    // F1-cli: use lenient loader so store list works even with malformed config.
    let config_loader = load_config_lenient(ctx).await;
    let outcome = dispatch(&StoreListCmd, ctx, &config_loader, || {
        open_app_db_lenient_or_exit(ctx, &config_loader)
    })
    .await;
    render_store_list(outcome, ctx.json);
}

// ---------------------------------------------------------------------------
// store remove
// ---------------------------------------------------------------------------

/// The mode-agnostic result of `store remove` (issue #187 stage 5) — the
/// `(via daemon)` suffix the old daemon branch printed is gone.
pub(crate) struct StoreRemoveOutcome {
    pub(crate) name: String,
}

pub(crate) struct StoreRemoveCmd<'a> {
    pub(crate) name: &'a str,
}

impl DaemonAwareCommand for StoreRemoveCmd<'_> {
    type Outcome = StoreRemoveOutcome;

    // `store remove` names its store as a positional argument; `--store` is
    // rejected before `dispatch` runs (see `run_store_remove_async`), so no
    // variant here is ever consulted.
    const SCOPE_POLICY: StoreScopePolicy = StoreScopePolicy::AllStores;

    async fn run_daemon(&self, ctx: &CliContext, base_url: &str) -> Result<Self::Outcome, Error> {
        // `name` is percent-encoded before it's interpolated into the URL
        // path segment — see `daemon_client::encode_path_segment`'s doc
        // comment (finding 1): an unescaped '#'/'?'/'/' would otherwise
        // retarget the DELETE at a different daemon endpoint entirely.
        let url = format!("{base_url}/v1/stores/{}", encode_path_segment(self.name));
        daemon_request_async(ctx, base_url, reqwest::Method::DELETE, &url, None).await?;
        Ok(StoreRemoveOutcome {
            name: self.name.to_string(),
        })
    }

    async fn run_embedded(
        &self,
        _ctx: &CliContext,
        _config_loader: &ConfigLoader,
        db: &AppDb,
    ) -> Result<Self::Outcome, Error> {
        let store_id = db.resolve_store_id(self.name).await?;
        if db.backend().delete_store(&store_id).await? {
            Ok(StoreRemoveOutcome {
                name: self.name.to_string(),
            })
        } else {
            Err(Error::StoreNotFound {
                id: self.name.to_string(),
            })
        }
    }
}

fn render_store_remove(outcome: StoreRemoveOutcome, json_mode: bool) {
    if json_mode {
        print_json(&json!({ "status": "ok", "name": outcome.name }));
    } else {
        println!("Removed store: {}", outcome.name);
    }
}

/// `localdb store remove <name>`
pub fn run_store_remove(ctx: &CliContext, name: &str) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_store_remove_async(ctx, name));
}

pub(crate) async fn run_store_remove_async(ctx: &CliContext, name: &str) {
    // specs/05-surfaces.md §2.2, as for `store add` above. First statement in
    // the function on purpose: it must precede `confirm_destructive` below,
    // so a misused flag never gets as far as asking the user to confirm a
    // deletion this invocation was never going to perform correctly.
    reject_store_flag(ctx, STORE_REMOVE_REJECT_MESSAGE);

    // H2 (Codex review, PR #212): validate the store name before anything
    // else — like `store add` does in `run_store_add_async` above — so both
    // embedded and daemon mode reject a syntactically invalid name
    // (`InvalidRequest`/exit 2) instead of only embedded mode doing so via a
    // later "not found" lookup, and so the user is never prompted about a
    // name that can never exist. This intentionally changes embedded mode's
    // exit code for names like `../bad` from 3 (StoreNotFound) to 2.
    if let Err(e) = validate_store_name(name) {
        exit_err(&e, ctx.json);
    }

    let config_loader = load_config_scaffolded(ctx).await;

    let prompt = format!(
        "This permanently deletes store '{}', its sources, and its index data. Continue?",
        name
    );
    if !confirm_destructive(ctx, &prompt) {
        return;
    }

    let outcome = dispatch(&StoreRemoveCmd { name }, ctx, &config_loader, || {
        open_app_db_or_exit(ctx, &config_loader)
    })
    .await;
    render_store_remove(outcome, ctx.json);
}

// ---------------------------------------------------------------------------
// store set-visibility
// ---------------------------------------------------------------------------

pub(crate) struct StoreSetVisibilityCmd<'a> {
    pub(crate) name: &'a str,
    pub(crate) visibility: StoreVisibility,
}

impl DaemonAwareCommand for StoreSetVisibilityCmd<'_> {
    type Outcome = StoreOutcome;

    // The store is a positional argument; `--store` is rejected before
    // `dispatch` runs (see `run_store_set_visibility_async`), so no variant
    // here is ever consulted.
    const SCOPE_POLICY: StoreScopePolicy = StoreScopePolicy::AllStores;

    async fn run_daemon(&self, ctx: &CliContext, base_url: &str) -> Result<Self::Outcome, Error> {
        let url = format!("{base_url}/v1/stores/{}", encode_path_segment(self.name));
        let body = json!({ "visibility": visibility_to_string(&self.visibility) });
        let v =
            daemon_request_async(ctx, base_url, reqwest::Method::PATCH, &url, Some(body)).await?;
        StoreOutcome::from_daemon(&v, self.name, &self.visibility)
    }

    async fn run_embedded(
        &self,
        _ctx: &CliContext,
        _config_loader: &ConfigLoader,
        db: &AppDb,
    ) -> Result<Self::Outcome, Error> {
        let row = set_store_visibility(db.backend(), self.name, self.visibility.clone()).await?;
        Ok(row.into())
    }
}

fn set_visibility_line(outcome: &StoreOutcome) -> String {
    format!("Store '{}' is now {}", outcome.name, outcome.visibility)
}

/// `localdb store set-visibility <store> <private|shared>`
pub fn run_store_set_visibility(ctx: &CliContext, name: &str, visibility: StoreVisibility) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_store_set_visibility_async(ctx, name, visibility));
}

async fn run_store_set_visibility_async(ctx: &CliContext, name: &str, visibility: StoreVisibility) {
    // Both checks run before any config is scaffolded or daemon contacted, so
    // a misused flag or an impossible name never has a side effect.
    reject_store_flag(ctx, STORE_SET_VISIBILITY_REJECT_MESSAGE);
    if let Err(e) = validate_store_name(name) {
        exit_err(&e, ctx.json);
    }

    let config_loader = load_config_scaffolded(ctx).await;
    let command = StoreSetVisibilityCmd { name, visibility };
    let outcome = dispatch(&command, ctx, &config_loader, || {
        open_app_db_or_exit(ctx, &config_loader)
    })
    .await;
    if ctx.json {
        print_json(&outcome.to_json());
    } else {
        println!("{}", set_visibility_line(&outcome));
    }
}

/// `localdb store grant <store> <user>`
pub fn run_store_grant(ctx: &CliContext, store: &str, user: &str) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_store_grant_async(ctx, store, user));
}

pub(crate) async fn run_store_grant_async(ctx: &CliContext, store: &str, user: &str) {
    let config_loader = crate::app_db::load_config_scaffolded(ctx).await;
    let data_dir = &config_loader.paths.data_dir;

    if let DaemonState::Running { base_url } = probe_daemon(data_dir, ctx.daemon_url.as_deref()) {
        let url = format!(
            "{base_url}/v1/stores/{store}/grants",
            store = encode_path_segment(store)
        );
        let body = json!({ "user": user });
        match daemon_request_async(ctx, &base_url, reqwest::Method::POST, &url, Some(body)).await {
            Ok(v) => {
                if ctx.json {
                    print_json(&v);
                } else {
                    println!("Granted '{user}' access to store '{store}' (via daemon)");
                }
                return;
            }
            Err(e) => exit_err(&e, ctx.json),
        }
    }
    let db = crate::app_db::open_app_db_or_exit(ctx, &config_loader).await;

    let store_row = match db.backend().get_store_by_name(store).await {
        Ok(Some(s)) => s,
        Ok(None) => exit_err(
            &Error::StoreNotFound {
                id: store.to_string(),
            },
            ctx.json,
        ),
        Err(e) => exit_err(&e, ctx.json),
    };
    let target_user = resolve_user_direct_db(&db, ctx, user).await;
    if let Err(e) = db
        .auth_service()
        .grant_store(&store_row, &target_user.id, "local")
        .await
    {
        exit_err(&e, ctx.json);
    }

    if ctx.json {
        print_json(&json!({
            "status": "ok",
            "store": { "id": store_row.id, "name": store_row.name },
            "user": target_user.name,
        }));
    } else {
        println!("Granted '{}' access to store '{}'", target_user.name, store);
    }
}

/// `localdb store revoke <store> <user>`
pub fn run_store_revoke(ctx: &CliContext, store: &str, user: &str) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_store_revoke_async(ctx, store, user));
}

pub(crate) async fn run_store_revoke_async(ctx: &CliContext, store: &str, user: &str) {
    let config_loader = crate::app_db::load_config_scaffolded(ctx).await;
    let data_dir = &config_loader.paths.data_dir;

    let prompt = format!("This revokes '{user}' access to store '{store}'. Continue?");
    if !confirm_destructive(ctx, &prompt) {
        return;
    }

    if let DaemonState::Running { base_url } = probe_daemon(data_dir, ctx.daemon_url.as_deref()) {
        let url = format!(
            "{base_url}/v1/stores/{store}/grants/{user}",
            store = encode_path_segment(store),
            user = encode_path_segment(user)
        );
        match daemon_request_async(ctx, &base_url, reqwest::Method::DELETE, &url, None).await {
            Ok(v) => {
                if ctx.json {
                    print_json(
                        &daemon_revoked_json(&v, store).unwrap_or_else(|e| exit_err(&e, true)),
                    );
                } else {
                    println!("Revoked '{user}' access to store '{store}' (via daemon)");
                }
                return;
            }
            Err(e) => exit_err(&e, ctx.json),
        }
    }
    let db = crate::app_db::open_app_db_or_exit(ctx, &config_loader).await;

    let store_row = match db.backend().get_store_by_name(store).await {
        Ok(Some(s)) => s,
        Ok(None) => exit_err(
            &Error::StoreNotFound {
                id: store.to_string(),
            },
            ctx.json,
        ),
        Err(e) => exit_err(&e, ctx.json),
    };
    let target_user = resolve_user_direct_db(&db, ctx, user).await;
    match db
        .auth_service()
        .revoke_store(&store_row.id, &target_user.id)
        .await
    {
        Ok(true) => {}
        Ok(false) => exit_err(
            &Error::InvalidRequest {
                message: format!("no grant for user '{user}' on store '{store}'"),
            },
            ctx.json,
        ),
        Err(e) => exit_err(&e, ctx.json),
    }

    if ctx.json {
        let store_ref = json!({ "id": store_row.id, "name": store_row.name });
        print_json(&revoked_json(store_ref, &target_user.name));
    } else {
        println!("Revoked '{}' access to store '{}'", target_user.name, store);
    }
}

/// `store revoke --json`'s output in either mode: the store as the `{id,
/// name}` object `store grant --json` reports, and the user's name.
fn revoked_json(store: serde_json::Value, user_name: &str) -> serde_json::Value {
    json!({ "status": "ok", "store": store, "user": user_name })
}

/// [`revoked_json`] for the daemon's `DELETE .../grants/{user}` response
/// to revoking on `store`. The revoke has probably happened by the time the
/// response arrives, but `--json` cannot report it without the store
/// identity and user name the response carries: a body without them, or
/// with any of them empty (a daemon that answers `204`, a truncated read),
/// is an internal error, never a `"store": null` success — one that says
/// the grant may be gone and where to check.
fn daemon_revoked_json(body: &serde_json::Value, store: &str) -> Result<serde_json::Value, Error> {
    fn non_empty(v: &serde_json::Value) -> Option<&str> {
        v.as_str().filter(|s| !s.is_empty())
    }
    let identity = (
        non_empty(&body["store"]["id"]),
        non_empty(&body["store"]["name"]),
        non_empty(&body["user_name"]),
    );
    let (Some(id), Some(name), Some(user_name)) = identity else {
        return Err(Error::Internal {
            message: format!(
                "the daemon did not confirm the store identity; the grant may have been \
                 revoked — check with GET /v1/stores/{}/grants",
                encode_path_segment(store)
            ),
            correlation_id: "store_revoke_missing_identity".to_string(),
        });
    };
    Ok(revoked_json(json!({ "id": id, "name": name }), user_name))
}

/// The user `ident` names, by name or id, resolved exactly as the daemon's
/// grant routes resolve it — an identifier that is one user's name and
/// another's id is refused, not guessed.
async fn resolve_user_direct_db(
    db: &crate::app_db::AppDb,
    ctx: &CliContext,
    ident: &str,
) -> localdb_core::auth::UserRow {
    match db.auth_service().resolve_user(ident).await {
        Ok(user) => user,
        Err(e) => exit_err(&e, ctx.json),
    }
}

#[cfg(test)]
mod tests;
