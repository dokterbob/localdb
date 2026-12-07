use super::*;

fn user(id: &str, name: &str) -> UserRow {
    UserRow {
        id: id.to_string(),
        name: name.to_string(),
        role: Role::Member,
        created_at: "2026-06-10T12:00:00Z".to_string(),
    }
}

fn admin(id: &str, name: &str) -> UserRow {
    UserRow {
        role: Role::Admin,
        ..user(id, name)
    }
}

fn access_request(id: &str, invite_id: &str) -> AccessRequestRow {
    AccessRequestRow {
        id: id.to_string(),
        invite_id: invite_id.to_string(),
        requested_name: "someone".to_string(),
        secret_hash: "req-hash".to_string(),
        state: AccessRequestState::Pending,
        resulting_user_id: None,
        created_at: "2026-06-10T12:00:00Z".to_string(),
        decided_at: None,
        collected_at: None,
    }
}

fn credential(id: &str, user_id: &str, secret_hash: &str) -> AuthTokenRow {
    AuthTokenRow {
        id: id.to_string(),
        user_id: user_id.to_string(),
        kind: super::TokenKind::ApiKey,
        secret_hash: secret_hash.to_string(),
        expires_at: None,
        last_used_at: None,
        revoked_at: None,
        created_at: "2026-06-11T00:00:00Z".to_string(),
        family_id: None,
        rotated_from: None,
        minted_by_family: None,
        client_id: None,
    }
}

fn invite(id: &str, token_hash: &str, mode: InviteMode) -> InviteRow {
    InviteRow {
        id: id.to_string(),
        token_hash: token_hash.to_string(),
        mode,
        store_ids: vec![],
        max_uses: 1,
        uses: 0,
        expires_at: None,
        revoked_at: None,
        created_by: "admin".to_string(),
        created_at: "2026-06-10T12:00:00Z".to_string(),
    }
}

fn oauth_client(id: &str, created_at: &str) -> OAuthClientRow {
    OAuthClientRow {
        id: id.to_string(),
        client_name: Some("Test Client".to_string()),
        redirect_uris: vec!["https://app.example.com/cb".to_string()],
        created_at: created_at.to_string(),
    }
}

fn auth_code_for_client_and_user(client_id: &str, user_id: &str, code_hash: &str) -> AuthCodeRow {
    AuthCodeRow {
        id: format!("code-{code_hash}"),
        client_id: client_id.to_string(),
        user_id: user_id.to_string(),
        code_hash: code_hash.to_string(),
        code_challenge: "challenge".to_string(),
        code_challenge_method: "S256".to_string(),
        redirect_uri: "https://app.example.com/cb".to_string(),
        expires_at: "2099-01-01T00:00:00Z".to_string(),
        consumed_at: None,
        created_at: "2026-06-10T12:00:00Z".to_string(),
        minted_by_family: None,
        issued_family_id: None,
    }
}

mod access_requests;
mod clients;
mod grants;
mod invites;
mod tokens;
mod users;
