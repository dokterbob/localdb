//! Authorization-code replay cases shared by every `AuthStore`
//! implementation: presenting a consumed, unexpired code revokes the
//! session it was redeemed into — whatever client or verifier the replay
//! carries, and even when the replay lands before that session's tokens
//! are inserted. An expired code revokes nothing.

use std::sync::Arc;

use crate::auth::{
    generate_pkce_pair, mint_secret, rfc3339_from_now, AuthCodeRow, AuthService, AuthStore,
    IssuedAuthCode, Role, UserRow, LOCALDB_CLI_CLIENT_ID,
};
use crate::ids::new_ulid;
use crate::Error;

const REDIRECT_URI: &str = "http://127.0.0.1:1/cb";

/// A fresh user plus an unredeemed code issued to them, and its verifier.
async fn issue_code<S: AuthStore>(
    svc: &AuthService<S>,
    name: &str,
) -> (UserRow, IssuedAuthCode, String) {
    let user = svc.create_user(name, Role::Admin).await.unwrap();
    let (verifier, challenge) = generate_pkce_pair();
    let code = svc
        .issue_auth_code(
            LOCALDB_CLI_CLIENT_ID,
            &user.id,
            REDIRECT_URI,
            &challenge,
            None,
        )
        .await
        .unwrap();
    (user, code, verifier)
}

async fn replay<S: AuthStore>(svc: &AuthService<S>, code: &str, client_id: &str, verifier: &str) {
    let err = svc
        .redeem_auth_code(code, client_id, REDIRECT_URI, verifier)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized { .. }));
}

/// Whether any token of `user_id` in session family `family` is still
/// unrevoked.
async fn family_has_live_token<S: AuthStore>(store: &S, user_id: &str, family: &str) -> bool {
    store
        .list_tokens_for_user(user_id)
        .await
        .unwrap()
        .iter()
        .any(|t| t.revoked_at.is_none() && t.family_id.as_deref() == Some(family))
}

/// A replay revokes the access and refresh token minted from the code and
/// every API key minted under that session.
pub async fn replay_revokes_session_and_keys_minted_under_it<S: AuthStore>(store: Arc<S>) {
    let svc = AuthService::new(store.clone());
    let (user, code, verifier) = issue_code(&svc, "replay-revokes").await;
    let redeemed = svc
        .redeem_auth_code(&code.secret, LOCALDB_CLI_CLIENT_ID, REDIRECT_URI, &verifier)
        .await
        .unwrap();
    let (access, refresh) = svc.issue_session_for_code(&redeemed).await.unwrap();
    assert_eq!(
        access.row.family_id.as_deref(),
        Some(redeemed.family_id.as_str())
    );
    let key = svc
        .issue_api_key_minted_by(&user.id, Some(redeemed.family_id.clone()))
        .await
        .unwrap();
    let unrelated_key = svc.issue_api_key(&user.id).await.unwrap();
    assert!(svc.authenticate(&access.secret).await.is_ok());

    replay(&svc, &code.secret, LOCALDB_CLI_CLIENT_ID, &verifier).await;

    assert!(svc.authenticate(&access.secret).await.is_err());
    assert!(svc.authenticate(&key.secret).await.is_err());
    assert!(svc
        .rotate_refresh_token(&refresh.secret, LOCALDB_CLI_CLIENT_ID)
        .await
        .is_err());
    assert!(
        svc.authenticate(&unrelated_key.secret).await.is_ok(),
        "the sweep reaches only credentials derived from the replayed code's session"
    );
}

/// A replay that sweeps the code's family before the first exchange mints
/// its session leaves no live session: the mint is refused outright.
pub async fn replay_ahead_of_the_session_leaves_none_live<S: AuthStore>(store: Arc<S>) {
    let svc = AuthService::new(store.clone());
    let (user, code, verifier) = issue_code(&svc, "replay-ahead").await;
    let redeemed = svc
        .redeem_auth_code(&code.secret, LOCALDB_CLI_CLIENT_ID, REDIRECT_URI, &verifier)
        .await
        .unwrap();

    replay(&svc, &code.secret, LOCALDB_CLI_CLIENT_ID, &verifier).await;

    let err = svc.issue_session_for_code(&redeemed).await.unwrap_err();
    assert!(matches!(err, Error::Unauthorized { .. }));
    assert!(!family_has_live_token(&*store, &user.id, &redeemed.family_id).await);
}

/// Concurrent redemptions of one code: exactly one consumes it, and every
/// loser — whether it saw the code consumed up front or lost the consume
/// itself — counts as a replay, so the winner's session never goes live.
pub async fn concurrent_redemptions_leave_no_live_session<S: AuthStore>(store: Arc<S>) {
    const CONTENDERS: usize = 6;
    let svc = Arc::new(AuthService::new(store.clone()));
    let (user, code, verifier) = issue_code(&svc, "replay-concurrent").await;

    let barrier = Arc::new(tokio::sync::Barrier::new(CONTENDERS));
    let mut handles = Vec::new();
    for _ in 0..CONTENDERS {
        let (svc, barrier) = (svc.clone(), barrier.clone());
        let (secret, verifier) = (code.secret.clone(), verifier.clone());
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            svc.redeem_auth_code(&secret, LOCALDB_CLI_CLIENT_ID, REDIRECT_URI, &verifier)
                .await
        }));
    }
    let mut winners = Vec::new();
    for handle in handles {
        match handle.await.unwrap() {
            Ok(redeemed) => winners.push(redeemed),
            Err(Error::Unauthorized { .. }) => {}
            Err(e) => panic!("unexpected error racing redeem_auth_code: {e:?}"),
        }
    }
    assert_eq!(winners.len(), 1, "exactly one redemption consumes the code");
    let winner = winners.pop().unwrap();

    assert!(svc.issue_session_for_code(&winner).await.is_err());
    assert!(!family_has_live_token(&*store, &user.id, &winner.family_id).await);
}

/// A consumed code presented after it expired is a stale credential, not a
/// leak: it is refused and revokes nothing.
pub async fn expired_replay_does_not_sweep<S: AuthStore>(store: Arc<S>) {
    let svc = AuthService::new(store.clone());
    let user = svc
        .create_user("replay-expired", Role::Admin)
        .await
        .unwrap();
    let (access, _refresh) = svc
        .issue_session(&user.id, LOCALDB_CLI_CLIENT_ID, None)
        .await
        .unwrap();
    let (verifier, challenge) = generate_pkce_pair();
    let minted = mint_secret();
    store
        .create_auth_code(&AuthCodeRow {
            id: new_ulid(),
            client_id: LOCALDB_CLI_CLIENT_ID.to_string(),
            user_id: user.id.clone(),
            code_hash: minted.hash,
            code_challenge: challenge,
            code_challenge_method: "S256".to_string(),
            redirect_uri: REDIRECT_URI.to_string(),
            expires_at: rfc3339_from_now(-60),
            consumed_at: Some(rfc3339_from_now(-120)),
            created_at: rfc3339_from_now(-180),
            minted_by_family: None,
            issued_family_id: access.row.family_id.clone(),
        })
        .await
        .unwrap();

    replay(&svc, &minted.secret, LOCALDB_CLI_CLIENT_ID, &verifier).await;

    assert!(
        svc.authenticate(&access.secret).await.is_ok(),
        "an expired code's replay must not revoke the session it was redeemed into"
    );
}

/// The consumed check runs before client and verifier validation: a
/// replay naming another client with a wrong verifier still revokes.
pub async fn wrong_client_replay_still_sweeps<S: AuthStore>(store: Arc<S>) {
    let svc = AuthService::new(store.clone());
    let (_user, code, verifier) = issue_code(&svc, "replay-wrong-client").await;
    let redeemed = svc
        .redeem_auth_code(&code.secret, LOCALDB_CLI_CLIENT_ID, REDIRECT_URI, &verifier)
        .await
        .unwrap();
    let (access, _refresh) = svc.issue_session_for_code(&redeemed).await.unwrap();

    let (wrong_verifier, _) = generate_pkce_pair();
    replay(
        &svc,
        &code.secret,
        "replay-some-other-client",
        &wrong_verifier,
    )
    .await;

    assert!(svc.authenticate(&access.secret).await.is_err());
}

/// `sweep_replayed_code` — the replay check a `/token` request naming an
/// unregistered client still runs — reports a consumed code and revokes
/// the session it was redeemed into, just as a replay through
/// `redeem_auth_code` does.
pub async fn replay_check_alone_sweeps_a_consumed_code<S: AuthStore>(store: Arc<S>) {
    let svc = AuthService::new(store.clone());
    let (_user, code, verifier) = issue_code(&svc, "replay-check-sweeps").await;
    let redeemed = svc
        .redeem_auth_code(&code.secret, LOCALDB_CLI_CLIENT_ID, REDIRECT_URI, &verifier)
        .await
        .unwrap();
    let (access, _refresh) = svc.issue_session_for_code(&redeemed).await.unwrap();

    assert!(svc.sweep_replayed_code(&code.secret).await.unwrap());
    assert!(svc.authenticate(&access.secret).await.is_err());
}

/// `sweep_replayed_code` leaves an unconsumed code alone — it stays
/// redeemable by its own client — and reports an unknown one as no replay.
pub async fn replay_check_alone_spares_an_unconsumed_code<S: AuthStore>(store: Arc<S>) {
    let svc = AuthService::new(store.clone());
    let (_user, code, verifier) = issue_code(&svc, "replay-check-spares").await;

    assert!(!svc.sweep_replayed_code(&code.secret).await.unwrap());
    assert!(!svc
        .sweep_replayed_code(&mint_secret().secret)
        .await
        .unwrap());
    assert!(svc
        .redeem_auth_code(&code.secret, LOCALDB_CLI_CLIENT_ID, REDIRECT_URI, &verifier)
        .await
        .is_ok());
}
