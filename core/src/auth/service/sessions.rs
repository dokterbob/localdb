use super::*;

impl<S: AuthStore> AuthService<S> {
    /// Mint a fresh login session (D1): a 1-hour access token and a 30-day
    /// refresh token sharing one new rotation family, so reuse detection on
    /// the refresh token (`rotate_refresh_token`) revokes the access token
    /// minted alongside it too — not just later-rotated replacements. The
    /// OAuth2 token endpoint's authorization-code grant mints through
    /// [`Self::issue_session_for_code`], which differs only in reusing the
    /// family the code was consumed into; every access token a caller can
    /// present either comes from one of these or from a later
    /// `rotate_refresh_token` call, all of which carry a `family_id`.
    ///
    /// `minted_by_family` is this session's own ancestry: the family of the
    /// credential that authorized the OAuth exchange creating it (the auth
    /// code's own `minted_by_family`, handed back by `redeem_auth_code`),
    /// or `None` for a login with no session ancestry
    /// (the setup code, an invite redemption, or a plain API key). Both new
    /// tokens carry it, so reuse detection on the ancestor family revokes
    /// this entire descendant session too (`AuthStore::revoke_compromised_family`'s
    /// closure) — and `AuthStore::insert_token` refuses to mint this session
    /// at all if that ancestor was already compromised before the exchange
    /// completed.
    ///
    /// `client_id` is the OAuth client that redeemed the authorization
    /// code. Both tokens are bound to it (`AuthTokenRow::client_id`), and
    /// every rotation carries the binding forward, so only that client can
    /// ever refresh this session.
    pub async fn issue_session(
        &self,
        user_id: &str,
        client_id: &str,
        minted_by_family: Option<String>,
    ) -> Result<(IssuedToken, IssuedToken), Error> {
        self.issue_session_in(user_id, client_id, new_ulid(), minted_by_family)
            .await
    }

    /// [`Self::issue_session`] for a code [`Self::redeem_auth_code`] just
    /// consumed: the session joins the family the code was consumed into,
    /// so a replay of that code revokes exactly this session — and, if the
    /// replay's sweep lands first, `AuthStore::insert_token` refuses these
    /// tokens outright.
    pub async fn issue_session_for_code(
        &self,
        code: &RedeemedCode,
    ) -> Result<(IssuedToken, IssuedToken), Error> {
        self.issue_session_in(
            &code.user.id,
            &code.client_id,
            code.family_id.clone(),
            code.minted_by_family.clone(),
        )
        .await
    }

    async fn issue_session_in(
        &self,
        user_id: &str,
        client_id: &str,
        family: String,
        minted_by_family: Option<String>,
    ) -> Result<(IssuedToken, IssuedToken), Error> {
        let access = Self::prepare_token(
            user_id,
            TokenKind::Access,
            Some(rfc3339_from_now(ACCESS_TOKEN_TTL_SECS)),
            Some(family.clone()),
            None,
            minted_by_family.clone(),
            Some(client_id.to_string()),
        );
        let access = self.insert_prepared(access).await?;
        let refresh = Self::prepare_token(
            user_id,
            TokenKind::Refresh,
            Some(rfc3339_from_now(REFRESH_TOKEN_TTL_SECS)),
            Some(family),
            None,
            minted_by_family,
            Some(client_id.to_string()),
        );
        let refresh = self.insert_prepared(refresh).await?;
        Ok((access, refresh))
    }

    /// Redeem a refresh token for a new access + refresh pair, rotating the
    /// refresh token (D1). Reuse of an already-rotated (superseded) refresh
    /// token revokes its entire family and returns `Unauthorized` — the
    /// standard mitigation for refresh-token theft. A refresh token revoked
    /// without being rotated (`/revoke`, logout) is a plain `Unauthorized`
    /// with no family sweep.
    ///
    /// `client_id` must be the client the session is bound to
    /// (`AuthTokenRow::client_id`). A different `client_id` — or a refresh
    /// token bound to no client — is a plain `Unauthorized` with no
    /// rotation and no sweep: `client_id` is public, so a mismatch proves
    /// nothing about theft. Reuse of a superseded token is still theft
    /// whichever `client_id` presents it, so that check runs first.
    pub async fn rotate_refresh_token(
        &self,
        presented_secret: &str,
        client_id: &str,
    ) -> Result<(IssuedToken, IssuedToken), Error> {
        let hash = hash_secret(presented_secret);
        let token =
            self.store
                .find_token_by_hash(&hash)
                .await?
                .ok_or_else(|| Error::Unauthorized {
                    message: "invalid refresh token".to_string(),
                })?;

        if token.kind != TokenKind::Refresh {
            return Err(Error::Unauthorized {
                message: "not a refresh token".to_string(),
            });
        }

        // Expiry is checked before revocation: only a refresh token that is
        // both already rotated away *and* still unexpired is evidence of
        // reuse. An expired token presented after it has also been rotated
        // away is just a plain stale credential — no family revocation,
        // since nothing could still be replaying it.
        if let Some(expires_at) = &token.expires_at {
            if is_expired(expires_at) {
                return Err(Error::Unauthorized {
                    message: "refresh token has expired".to_string(),
                });
            }
        }

        if token.revoked_at.is_some() {
            // Only a refresh token a rotation superseded is evidence of
            // theft: one revoked by `/revoke`, logout or a family revoke has
            // no successor, and presenting it is a plain stale credential.
            if !self.store.has_rotation_successor(&token.id).await? {
                return Err(Error::Unauthorized {
                    message: "refresh token has been revoked".to_string(),
                });
            }
            // Someone presented a refresh token that was already rotated
            // away — treat as theft and burn the whole family, plus any API
            // key minted under it, so a stolen session can't be replayed
            // indefinitely or escalated into a permanent key.
            if let Some(family) = &token.family_id {
                self.store.revoke_compromised_family(family).await?;
            }
            return Err(Error::Unauthorized {
                message: "refresh token reuse detected; session revoked".to_string(),
            });
        }

        if token.client_id.as_deref() != Some(client_id) {
            return Err(Error::Unauthorized {
                message: "refresh token was not issued to this client".to_string(),
            });
        }

        let family = token.family_id.clone().unwrap_or_else(new_ulid);
        // Both replacements inherit the rotated-away token's own ancestry
        // (`minted_by_family`), so every row of a session created by
        // authorizing with another session's credential keeps carrying that
        // ancestor forward through every rotation — reuse detection on the
        // ancestor's family still reaches this session's current tokens,
        // however many times it has rotated since. They inherit its
        // `client_id` too, so the client binding never lapses.
        let new_refresh = Self::prepare_token(
            &token.user_id,
            TokenKind::Refresh,
            Some(rfc3339_from_now(REFRESH_TOKEN_TTL_SECS)),
            Some(family.clone()),
            Some(token.id.clone()),
            token.minted_by_family.clone(),
            token.client_id.clone(),
        );
        // The rotated access token joins the same family as the refresh
        // token it was minted alongside, so reuse detection below (and any
        // later rotation in this chain) revokes it too — not just the
        // refresh token and later replacements.
        let new_access = Self::prepare_token(
            &token.user_id,
            TokenKind::Access,
            Some(rfc3339_from_now(ACCESS_TOKEN_TTL_SECS)),
            Some(family.clone()),
            None,
            token.minted_by_family.clone(),
            token.client_id.clone(),
        );
        match self
            .store
            .rotate_tokens(&token.id, &new_access.row, &new_refresh.row)
            .await?
        {
            RotateOutcome::Rotated => Ok((new_access, new_refresh)),
            RotateOutcome::AlreadyRotated => {
                self.store.revoke_compromised_family(&family).await?;
                Err(Error::Unauthorized {
                    message: "refresh token reuse detected; session revoked".into(),
                })
            }
            RotateOutcome::Ineligible => Err(Error::Unauthorized {
                message: "refresh token is not eligible for rotation".into(),
            }),
        }
    }

    /// Mint a single-use OAuth2 authorization code (RFC 6749 §4.1), bound to
    /// `client_id` + `redirect_uri` + PKCE `code_challenge` at issue time
    /// and expiring in [`AUTH_CODE_TTL_SECS`] (specs/05-surfaces.md
    /// §3.1 R5). Redirect-uri validation policy is the caller's
    /// responsibility (`core::auth::validate_redirect_uri`, checked by
    /// `server/src/auth/oauth.rs` before calling this).
    ///
    /// `minted_by_family` is the session family (if any) of the credential
    /// that authorized this `/authorize` request — `server::auth::oauth`
    /// resolves it via `authenticate_with_origin` for the setup-code/API-key
    /// branch, and passes `None` for the setup-code branch itself and for an
    /// invite redemption, both of which have no session ancestry. Carried
    /// on the code so `redeem_auth_code` can hand it to the session this
    /// code ultimately mints.
    pub async fn issue_auth_code(
        &self,
        client_id: &str,
        user_id: &str,
        redirect_uri: &str,
        code_challenge: &str,
        minted_by_family: Option<String>,
    ) -> Result<IssuedAuthCode, Error> {
        let minted = mint_secret();
        let row = AuthCodeRow {
            id: new_ulid(),
            client_id: client_id.to_string(),
            user_id: user_id.to_string(),
            code_hash: minted.hash,
            code_challenge: code_challenge.to_string(),
            code_challenge_method: "S256".to_string(),
            redirect_uri: redirect_uri.to_string(),
            expires_at: rfc3339_from_now(AUTH_CODE_TTL_SECS),
            consumed_at: None,
            created_at: now_rfc3339(),
            minted_by_family,
            issued_family_id: None,
        };
        self.store.create_auth_code(&row).await?;
        Ok(IssuedAuthCode {
            row,
            secret: minted.secret,
        })
    }

    /// Redeem an authorization code for the user it was issued to (RFC 6749
    /// §4.1.3 + RFC 7636 §4.6 PKCE verification).
    ///
    /// Checks, in order: the code is known and unconsumed, unexpired, and
    /// that `client_id` + `redirect_uri` exactly match what was bound at
    /// issue time, that the redirect still passes the client's redirect
    /// policy ([`Self::validate_client_redirect_uri`] — a code persisted
    /// under an older, looser policy, such as one bound to the out-of-band
    /// sentinel, is not redeemable), then verifies `code_verifier` against
    /// the stored S256 challenge. On success the code is atomically marked
    /// consumed into a freshly allocated session family
    /// (`AuthStore::consume_auth_code` is a single "consume iff unconsumed"
    /// UPDATE, so a concurrent second redemption attempt always loses the
    /// race and fails here even if it passed every earlier check), and the
    /// associated user is returned with everything
    /// [`Self::issue_session_for_code`] needs to mint that session.
    ///
    /// **Replay revokes.** A code presented after it was consumed, while
    /// still unexpired, has leaked: whoever redeemed it first may be the
    /// attacker. So the session it was consumed into (`issued_family_id`)
    /// has its whole compromise closure revoked, whichever `client_id`,
    /// `redirect_uri` or verifier the replay carries — the consumed check
    /// runs before any of those. A replay that lost the consume race itself
    /// re-reads the code to find that session. A consumed code presented
    /// after it expired revokes nothing: by then it is a stale credential,
    /// not evidence of a leak. The sweep marks the family compromised, so
    /// a replay that sweeps it before the first exchange inserts its tokens
    /// leaves no live session either (`AuthStore::insert_token` refuses
    /// them).
    ///
    /// Every failure returns `Error::Unauthorized` with a distinct message;
    /// the HTTP surface (`server/src/auth/oauth.rs`) maps all of them
    /// uniformly to the RFC 6749 §5.2 `invalid_grant` JSON error — none of
    /// these messages are meant to leak which specific check failed to an
    /// untrusted caller.
    pub async fn redeem_auth_code(
        &self,
        code: &str,
        client_id: &str,
        redirect_uri: &str,
        code_verifier: &str,
    ) -> Result<RedeemedCode, Error> {
        let hash = hash_secret(code);
        let row = self
            .store
            .find_auth_code_by_hash(&hash)
            .await?
            .ok_or_else(|| Error::Unauthorized {
                message: "invalid or unknown authorization code".to_string(),
            })?;

        if row.consumed_at.is_some() {
            self.revoke_session_of_replayed_code(&row).await?;
            return Err(code_already_used());
        }
        if is_expired(&row.expires_at) {
            return Err(Error::Unauthorized {
                message: "authorization code expired".to_string(),
            });
        }
        if row.client_id != client_id {
            return Err(Error::Unauthorized {
                message: "client_id does not match the authorization code".to_string(),
            });
        }
        if row.redirect_uri != redirect_uri {
            return Err(Error::Unauthorized {
                message: "redirect_uri does not match the authorization code".to_string(),
            });
        }
        if !self
            .validate_client_redirect_uri(&row.client_id, &row.redirect_uri)
            .await?
        {
            return Err(Error::Unauthorized {
                message: "the authorization code's redirect_uri is not allowed".to_string(),
            });
        }
        if !verify_pkce_s256(code_verifier, &row.code_challenge) {
            return Err(Error::Unauthorized {
                message: "PKCE verification failed".to_string(),
            });
        }

        // The family is allocated before the consume and recorded by it, so
        // a replay arriving at any point after this write knows which
        // session to revoke — even one whose tokens are not inserted yet.
        let family_id = new_ulid();
        if !self.store.consume_auth_code(&row.id, &family_id).await? {
            // Either a concurrent redemption consumed the code first — this
            // attempt is then a replay like any other — or it expired in
            // the meantime, which revokes nothing.
            if let Some(current) = self.store.find_auth_code_by_hash(&hash).await? {
                if current.consumed_at.is_some() {
                    self.revoke_session_of_replayed_code(&current).await?;
                }
            }
            return Err(code_already_used());
        }

        let user = self
            .store
            .get_user(&row.user_id)
            .await?
            .ok_or_else(|| Error::Unauthorized {
                message: "authorization code's user no longer exists".to_string(),
            })?;
        Ok(RedeemedCode {
            user,
            client_id: row.client_id,
            family_id,
            minted_by_family: row.minted_by_family,
        })
    }

    /// The replay check of [`Self::redeem_auth_code`] on its own, for a
    /// `/token` request refused before redemption is attempted (one naming
    /// an unregistered `client_id`): if `code` names a consumed
    /// authorization code, revokes the session it was redeemed into exactly
    /// as a replay through `redeem_auth_code` would — nothing once the code
    /// has expired. An unknown or still-unconsumed code is left untouched,
    /// so it stays redeemable by the client it was issued to. Reports
    /// nothing either way: the caller answers the same whatever the code's
    /// state, so the refusal never tells it whether the code was redeemed.
    pub async fn sweep_replayed_code(&self, code: &str) -> Result<(), Error> {
        let row = self
            .store
            .find_auth_code_by_hash(&hash_secret(code))
            .await?;
        if let Some(row) = row.filter(|row| row.consumed_at.is_some()) {
            self.revoke_session_of_replayed_code(&row).await?;
        }
        Ok(())
    }

    /// Revoke the compromise closure of the session a consumed code `row`
    /// was redeemed into, unless the code has expired since.
    async fn revoke_session_of_replayed_code(&self, row: &AuthCodeRow) -> Result<(), Error> {
        if is_expired(&row.expires_at) {
            return Ok(());
        }
        if let Some(family) = &row.issued_family_id {
            self.store.revoke_compromised_family(family).await?;
        }
        Ok(())
    }
}

fn code_already_used() -> Error {
    Error::Unauthorized {
        message: "authorization code already used".to_string(),
    }
}
