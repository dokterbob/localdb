//! Invite management: `localdb invite create|list|revoke|requests|approve|deny`
//! (specs/05-surfaces.md §2). Admin-only, following the same
//! daemon-routed-first, direct-DB-fallback pattern as `cli/src/cmds/auth.rs`
//! (`user`/`key`) and `cli/src/cmds/store.rs` (`store grant/revoke`): when a
//! daemon is reachable, requests go over HTTP with the caller's bearer
//! (`Principal::require_admin` on the server side maps a non-admin bearer to
//! `forbidden`/exit 6); otherwise this falls back to a direct, trusted
//! database read/write.
//!
//! No `--direct-db` escape hatch here (unlike `user add`/`key create`):
//! invites aren't a lockout-recovery primitive, so there is no reason to
//! force past a running daemon.

use localdb_core::{
    auth::{escape_control_chars, AuthStore as _, InviteMode, MAX_RFC3339_DELTA_SECS},
    Error,
};
use serde_json::json;

use crate::{
    daemon_client::{
        daemon_request_async, encode_path_segment, probe_daemon, CliContext, DaemonState,
    },
    normalize::{exit_err, print_json},
};

fn invite_mode_to_str(mode: InviteMode) -> &'static str {
    match mode {
        InviteMode::Open => "open",
        InviteMode::Closed => "closed",
    }
}

fn parse_invite_mode_arg(ctx: &CliContext, s: &str) -> InviteMode {
    match s {
        "open" => InviteMode::Open,
        "closed" => InviteMode::Closed,
        other => exit_err(
            &Error::InvalidRequest {
                message: format!("unknown invite mode '{other}'; expected 'open' or 'closed'"),
            },
            ctx.json,
        ),
    }
}

/// Upper bound on a parsed expiry duration (`localdb invite create
/// --expires`), in seconds — the same bound `core::auth::rfc3339_from_now`
/// clamps to. Rejecting here with a clear error, rather than letting an
/// absurd user-supplied value (or a server-supplied `expires_in` elsewhere
/// in the CLI) silently saturate to this bound deep inside `chrono`
/// arithmetic, keeps `invite create`'s behavior legible: an invite's
/// `expires_at` either reflects what was asked for, or the command refuses.
const MAX_EXPIRY_SECS: u64 = MAX_RFC3339_DELTA_SECS as u64;

/// Parse a human-readable duration (`7d`, `24h`, `30m`, `3600s`, or a bare
/// number of seconds) into seconds. Extends
/// `localdb_core::config::validate_refresh_interval`'s d/h/m/s convention
/// with a `d` (days) suffix, which invite expiries need (`--expires 7d`) but
/// source refresh intervals never have — kept local to this command rather
/// than added to the shared helper so as not to change refresh-interval
/// parsing's accepted syntax.
pub(crate) fn parse_expiry_duration(s: &str) -> Result<u64, Error> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(Error::InvalidRequest {
            message: "expiry duration must not be empty".to_string(),
        });
    }
    let secs = if let Some(d) = trimmed.strip_suffix('d') {
        d.parse::<u64>().ok().and_then(|n| n.checked_mul(86400))
    } else if let Some(h) = trimmed.strip_suffix('h') {
        h.parse::<u64>().ok().and_then(|n| n.checked_mul(3600))
    } else if let Some(m) = trimmed.strip_suffix('m') {
        m.parse::<u64>().ok().and_then(|n| n.checked_mul(60))
    } else if let Some(sec) = trimmed.strip_suffix('s') {
        sec.parse::<u64>().ok()
    } else {
        trimmed.parse::<u64>().ok()
    };
    match secs {
        None => Err(Error::InvalidRequest {
            message: format!(
                "invalid expiry duration '{trimmed}': expected a duration like '7d', '24h', \
                 '30m', or '3600s'"
            ),
        }),
        Some(0) => Err(Error::InvalidRequest {
            message: format!(
                "invalid expiry duration '{trimmed}': duration must be greater than zero"
            ),
        }),
        Some(n) if n > MAX_EXPIRY_SECS => Err(Error::InvalidRequest {
            message: format!(
                "invalid expiry duration '{trimmed}': must not exceed 100 years \
                 ({MAX_EXPIRY_SECS} seconds)"
            ),
        }),
        Some(n) => Ok(n),
    }
}

/// The embedded-mode JSON for an invite: the same shape as the daemon's
/// `InviteView`, its store ids resolved against `stores` to `{id, name}`
/// refs.
fn invite_row_json(
    row: &localdb_core::auth::InviteRow,
    stores: &[localdb_core::StoreRow],
) -> serde_json::Value {
    json!({
        "id": row.id,
        "mode": invite_mode_to_str(row.mode),
        "store_grants": localdb_core::auth::resolve_store_refs(&row.store_ids, stores),
        "max_uses": row.max_uses,
        "uses": row.uses,
        "expires_at": row.expires_at,
        "revoked_at": row.revoked_at,
        "created_by": row.created_by,
        "created_at": row.created_at,
    })
}

fn access_request_state_str(s: localdb_core::auth::AccessRequestState) -> &'static str {
    use localdb_core::auth::AccessRequestState::*;
    match s {
        Pending => "pending",
        Approved => "approved",
        Denied => "denied",
    }
}

fn access_request_row_json(row: &localdb_core::auth::AccessRequestRow) -> serde_json::Value {
    json!({
        "id": row.id,
        "invite_id": row.invite_id,
        "requested_name": row.requested_name,
        "state": access_request_state_str(row.state),
        "resulting_user_id": row.resulting_user_id,
        "created_at": row.created_at,
        "decided_at": row.decided_at,
    })
}

/// `localdb invite create --mode open|closed [--store <name>]... [--expires
/// <duration>] [--max-uses N]`
pub fn run_invite_create(
    ctx: &CliContext,
    mode: &str,
    stores: &[String],
    expires: Option<&str>,
    max_uses: u32,
) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_invite_create_async(
        ctx, mode, stores, expires, max_uses,
    ));
}

pub(crate) async fn run_invite_create_async(
    ctx: &CliContext,
    mode: &str,
    stores: &[String],
    expires: Option<&str>,
    max_uses: u32,
) {
    let mode_enum = parse_invite_mode_arg(ctx, mode);
    let expires_at = match expires {
        Some(s) => match parse_expiry_duration(s) {
            Ok(secs) => Some(localdb_core::auth::rfc3339_from_now(secs as i64)),
            Err(e) => exit_err(&e, ctx.json),
        },
        None => None,
    };

    let config_loader = crate::app_db::load_config_scaffolded(ctx).await;
    let data_dir = &config_loader.paths.data_dir;

    if let DaemonState::Running { base_url } = probe_daemon(data_dir, ctx.daemon_url.as_deref()) {
        let url = format!("{base_url}/v1/invites");
        let body = json!({
            "mode": mode,
            "stores": stores,
            "max_uses": max_uses,
            "expires_at": expires_at,
        });
        match daemon_request_async(ctx, &base_url, reqwest::Method::POST, &url, Some(body)).await {
            Ok(v) => {
                if let Err(e) = crate::daemon_client::created_secret(&v, "token", "invite") {
                    exit_err(&e, ctx.json);
                }
                print_created_invite(ctx, &v, true);
                return;
            }
            Err(e) => exit_err(&e, ctx.json),
        }
    }
    let db = crate::app_db::open_app_db_or_exit(ctx, &config_loader).await;

    let mut store_rows = Vec::with_capacity(stores.len());
    for name in stores {
        match db.backend().get_store_by_name(name).await {
            Ok(Some(row)) => store_rows.push(row),
            Ok(None) => exit_err(
                &Error::StoreNotFound {
                    id: name.to_string(),
                },
                ctx.json,
            ),
            Err(e) => exit_err(&e, ctx.json),
        }
    }

    let issued = match db
        .auth_service()
        .create_invite(mode_enum, &store_rows, max_uses, expires_at, "local")
        .await
    {
        Ok(issued) => issued,
        Err(e) => exit_err(&e, ctx.json),
    };

    let mut rendered = invite_row_json(&issued.row, &store_rows);
    if let Some(obj) = rendered.as_object_mut() {
        obj.insert("token".to_string(), json!(issued.secret));
    }
    print_created_invite(ctx, &rendered, false);
}

fn print_created_invite(ctx: &CliContext, v: &serde_json::Value, via_daemon: bool) {
    let token = v.get("token").and_then(|t| t.as_str()).unwrap_or("");
    if ctx.json {
        print_json(v);
        return;
    }
    let suffix = if via_daemon { " (via daemon)" } else { "" };
    println!(
        "Created invite {}{suffix}",
        v.get("id").and_then(|i| i.as_str()).unwrap_or("?")
    );
    println!("Token: {token}");
    println!("Store this now — it is shown only once and cannot be recovered.");
    match v.get("consent_url").and_then(|c| c.as_str()) {
        Some(url) => println!("Consent URL: {url}"),
        None => {
            println!("Start a daemon and visit <daemon base url>/join?invite={token} to redeem it.")
        }
    }
}

/// `localdb invite list`
pub fn run_invite_list(ctx: &CliContext) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_invite_list_async(ctx));
}

pub(crate) async fn run_invite_list_async(ctx: &CliContext) {
    let config_loader = crate::app_db::load_config_scaffolded(ctx).await;
    let data_dir = &config_loader.paths.data_dir;

    if let DaemonState::Running { base_url } = probe_daemon(data_dir, ctx.daemon_url.as_deref()) {
        let url = format!("{base_url}/v1/invites");
        match daemon_request_async(ctx, &base_url, reqwest::Method::GET, &url, None).await {
            Ok(v) => {
                print_invite_list(ctx, v.as_array().cloned().unwrap_or_default());
                return;
            }
            Err(e) => exit_err(&e, ctx.json),
        }
    }
    let db = crate::app_db::open_app_db_or_exit(ctx, &config_loader).await;

    let invites = match db.auth_store().list_invites().await {
        Ok(i) => i,
        Err(e) => exit_err(&e, ctx.json),
    };
    let stores = match db.backend().list_stores().await {
        Ok(s) => s,
        Err(e) => exit_err(&e, ctx.json),
    };
    print_invite_list(
        ctx,
        invites
            .iter()
            .map(|row| invite_row_json(row, &stores))
            .collect(),
    );
}

fn print_invite_list(ctx: &CliContext, invites: Vec<serde_json::Value>) {
    if ctx.json {
        print_json(&json!({ "invites": invites }));
    } else if invites.is_empty() {
        println!("No invites.");
    } else {
        for i in &invites {
            let revoked = if i.get("revoked_at").is_some_and(|v| v.is_string()) {
                " (revoked)"
            } else {
                ""
            };
            println!(
                "{} [{}] uses {}/{}{revoked}",
                i["id"].as_str().unwrap_or("?"),
                i["mode"].as_str().unwrap_or("?"),
                i["uses"].as_u64().unwrap_or(0),
                i["max_uses"].as_u64().unwrap_or(0),
            );
        }
    }
}

/// `localdb invite revoke <id>`
pub fn run_invite_revoke(ctx: &CliContext, id: &str) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_invite_revoke_async(ctx, id));
}

pub(crate) async fn run_invite_revoke_async(ctx: &CliContext, id: &str) {
    let config_loader = crate::app_db::load_config_scaffolded(ctx).await;
    let data_dir = &config_loader.paths.data_dir;

    if let DaemonState::Running { base_url } = probe_daemon(data_dir, ctx.daemon_url.as_deref()) {
        let url = format!("{base_url}/v1/invites/{id}", id = encode_path_segment(id));
        match daemon_request_async(ctx, &base_url, reqwest::Method::DELETE, &url, None).await {
            Ok(_) => {
                if ctx.json {
                    print_json(&json!({ "status": "ok", "id": id }));
                } else {
                    println!("Revoked invite: {id} (via daemon)");
                }
                return;
            }
            Err(e) => exit_err(&e, ctx.json),
        }
    }
    let db = crate::app_db::open_app_db_or_exit(ctx, &config_loader).await;

    match db.auth_store().revoke_invite(id).await {
        Ok(true) => {}
        Ok(false) => exit_err(
            &Error::InvalidRequest {
                message: format!("invite '{id}' not found or already revoked"),
            },
            ctx.json,
        ),
        Err(e) => exit_err(&e, ctx.json),
    }

    if ctx.json {
        print_json(&json!({ "status": "ok", "id": id }));
    } else {
        println!("Revoked invite: {id}");
    }
}

/// `localdb invite requests`
pub fn run_invite_requests(ctx: &CliContext) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_invite_requests_async(ctx));
}

pub(crate) async fn run_invite_requests_async(ctx: &CliContext) {
    let config_loader = crate::app_db::load_config_scaffolded(ctx).await;
    let data_dir = &config_loader.paths.data_dir;

    if let DaemonState::Running { base_url } = probe_daemon(data_dir, ctx.daemon_url.as_deref()) {
        let url = format!("{base_url}/v1/invites/requests");
        match daemon_request_async(ctx, &base_url, reqwest::Method::GET, &url, None).await {
            Ok(v) => {
                print_requests_list(ctx, v.as_array().cloned().unwrap_or_default());
                return;
            }
            Err(e) => exit_err(&e, ctx.json),
        }
    }
    let db = crate::app_db::open_app_db_or_exit(ctx, &config_loader).await;

    let requests = match db.auth_store().list_access_requests().await {
        Ok(r) => r,
        Err(e) => exit_err(&e, ctx.json),
    };
    print_requests_list(ctx, requests.iter().map(access_request_row_json).collect());
}

fn print_requests_list(ctx: &CliContext, requests: Vec<serde_json::Value>) {
    if ctx.json {
        print_json(&json!({ "requests": requests }));
    } else if requests.is_empty() {
        println!("No access requests.");
    } else {
        for r in &requests {
            println!("{}", request_line(r));
        }
    }
}

/// One `invite requests` line. Every field goes through
/// `escape_control_chars`: the requested name is chosen by whoever redeemed
/// the invite, and a control character in it must not reach the admin's
/// terminal raw, where it could rewrite or hide other lines.
fn request_line(r: &serde_json::Value) -> String {
    let field = |key: &str| escape_control_chars(r[key].as_str().unwrap_or("?"));
    format!(
        "{} '{}' [{}]",
        field("id"),
        field("requested_name"),
        field("state")
    )
}

/// `localdb invite approve <request-id>`
pub fn run_invite_approve(ctx: &CliContext, request_id: &str) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_invite_approve_async(ctx, request_id));
}

pub(crate) async fn run_invite_approve_async(ctx: &CliContext, request_id: &str) {
    let config_loader = crate::app_db::load_config_scaffolded(ctx).await;
    let data_dir = &config_loader.paths.data_dir;

    if let DaemonState::Running { base_url } = probe_daemon(data_dir, ctx.daemon_url.as_deref()) {
        let url = format!(
            "{base_url}/v1/invites/requests/{request_id}/approve",
            request_id = encode_path_segment(request_id)
        );
        match daemon_request_async(ctx, &base_url, reqwest::Method::POST, &url, None).await {
            Ok(v) => {
                if ctx.json {
                    print_json(&v);
                } else {
                    println!(
                        "Approved request {request_id}: user '{}' created (via daemon)",
                        v.get("name").and_then(|n| n.as_str()).unwrap_or("?"),
                    );
                }
                return;
            }
            Err(e) => exit_err(&e, ctx.json),
        }
    }
    let db = crate::app_db::open_app_db_or_exit(ctx, &config_loader).await;

    let user = match db.auth_service().approve_request(request_id).await {
        Ok(u) => u,
        Err(e) => exit_err(&e, ctx.json),
    };

    if ctx.json {
        print_json(&json!({ "status": "ok", "id": request_id, "name": user.name }));
    } else {
        println!(
            "Approved request {request_id}: user '{}' created",
            user.name
        );
    }
}

/// `localdb invite deny <request-id>`
pub fn run_invite_deny(ctx: &CliContext, request_id: &str) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run_invite_deny_async(ctx, request_id));
}

pub(crate) async fn run_invite_deny_async(ctx: &CliContext, request_id: &str) {
    let config_loader = crate::app_db::load_config_scaffolded(ctx).await;
    let data_dir = &config_loader.paths.data_dir;

    if let DaemonState::Running { base_url } = probe_daemon(data_dir, ctx.daemon_url.as_deref()) {
        let url = format!(
            "{base_url}/v1/invites/requests/{request_id}/deny",
            request_id = encode_path_segment(request_id)
        );
        match daemon_request_async(ctx, &base_url, reqwest::Method::POST, &url, None).await {
            Ok(_) => {
                if ctx.json {
                    print_json(&json!({ "status": "ok", "id": request_id }));
                } else {
                    println!("Denied request {request_id} (via daemon)");
                }
                return;
            }
            Err(e) => exit_err(&e, ctx.json),
        }
    }
    let db = crate::app_db::open_app_db_or_exit(ctx, &config_loader).await;

    if let Err(e) = db.auth_service().deny_request(request_id).await {
        exit_err(&e, ctx.json);
    }

    if ctx.json {
        print_json(&json!({ "status": "ok", "id": request_id }));
    } else {
        println!("Denied request {request_id}");
    }
}

#[cfg(test)]
mod tests;
