use super::*;

#[test]
fn mint_secret_has_ldb_prefix() {
    let minted = mint_secret();
    assert!(minted.secret.starts_with(TOKEN_PREFIX));
}

#[test]
fn mint_secret_body_is_43_chars_from_32_bytes() {
    // 32 bytes, base64url no-pad: ceil(32*8/6) = 43 chars.
    let minted = mint_secret();
    assert_eq!(minted.secret.len(), TOKEN_PREFIX.len() + 43);
}

#[test]
fn mint_secret_hash_matches_hash_secret() {
    let minted = mint_secret();
    assert_eq!(minted.hash, hash_secret(&minted.secret));
}

#[test]
fn two_minted_secrets_differ() {
    let a = mint_secret();
    let b = mint_secret();
    assert!(a.secret != b.secret, "two minted secrets must differ");
    assert_ne!(a.hash, b.hash);
}

#[test]
fn verify_secret_round_trip() {
    let minted = mint_secret();
    assert!(verify_secret(&minted.secret, &minted.hash));
}

#[test]
fn verify_secret_rejects_wrong_secret() {
    let minted = mint_secret();
    assert!(!verify_secret("ldb_totally-wrong-secret", &minted.hash));
}

#[test]
fn pkce_s256_round_trip_rfc7636_test_vector() {
    // RFC 7636 Appendix B.
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    assert!(verify_pkce_s256(verifier, challenge));
}

#[test]
fn pkce_s256_rejects_wrong_challenge() {
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    assert!(!verify_pkce_s256(verifier, "not-the-right-challenge"));
}

#[test]
fn pkce_s256_rejects_wrong_verifier() {
    let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    assert!(!verify_pkce_s256("some-other-verifier", challenge));
}

#[test]
fn rfc3339_from_now_matches_fixed_width_zero_padded_shape() {
    // `is_expired`/`expires_within` and the SQL boundaries in `store-libsql`
    // rely on lexicographic string ordering matching chronological ordering
    // for this exact `YYYY-MM-DDTHH:MM:SSZ` shape.
    let ts = rfc3339_from_now(0);
    assert_eq!(ts.len(), 20, "{ts}");
    assert!(ts.ends_with('Z'), "{ts}");
    assert_eq!(&ts[4..5], "-");
    assert_eq!(&ts[7..8], "-");
    assert_eq!(&ts[10..11], "T");
    assert_eq!(&ts[13..14], ":");
    assert_eq!(&ts[16..17], ":");
    assert!(
        ts[..19]
            .chars()
            .all(|c| c.is_ascii_digit() || c == '-' || c == 'T' || c == ':'),
        "{ts}"
    );
}

#[test]
fn rfc3339_from_now_saturates_instead_of_panicking_on_an_extreme_negative_delta() {
    // `Duration::seconds`/`DateTime + Duration` panic on overflow by
    // default; a config-sourced TTL (`unused_client_ttl_secs`) reaching
    // this as a huge negated delta must saturate, not crash the daemon.
    let ts = rfc3339_from_now(i64::MIN);
    assert!(ts.ends_with('Z'), "{ts}");
    assert!(
        is_expired(&ts),
        "a saturated-past timestamp is still expired"
    );
}

#[test]
fn rfc3339_from_now_saturates_instead_of_panicking_on_an_extreme_positive_delta() {
    let ts = rfc3339_from_now(i64::MAX);
    assert!(ts.ends_with('Z'), "{ts}");
    assert!(
        !is_expired(&ts),
        "a saturated-future timestamp is never expired"
    );
}

#[test]
fn is_expired_true_for_past_timestamp() {
    assert!(is_expired(&rfc3339_from_now(-10)));
}

#[test]
fn is_expired_false_for_future_timestamp() {
    assert!(!is_expired(&rfc3339_from_now(3600)));
}

#[test]
fn expires_within_true_for_an_already_expired_timestamp() {
    assert!(expires_within(&rfc3339_from_now(-10), 30));
}

#[test]
fn expires_within_true_for_a_timestamp_inside_the_margin() {
    assert!(expires_within(&rfc3339_from_now(10), 30));
}

#[test]
fn expires_within_false_for_a_timestamp_outside_the_margin() {
    assert!(!expires_within(&rfc3339_from_now(3600), 30));
}

#[test]
fn expires_within_zero_margin_matches_is_expired() {
    assert_eq!(
        expires_within(&rfc3339_from_now(-1), 0),
        is_expired(&rfc3339_from_now(-1))
    );
    assert_eq!(
        expires_within(&rfc3339_from_now(3600), 0),
        is_expired(&rfc3339_from_now(3600))
    );
}

#[test]
fn generate_pkce_pair_round_trips_with_verify() {
    let (verifier, challenge) = generate_pkce_pair();
    assert!(verify_pkce_s256(&verifier, &challenge));
    assert_eq!(verifier.len(), 43, "32 bytes base64url no-pad is 43 chars");
}

#[test]
fn generate_pkce_pair_differs_each_call() {
    let (v1, _) = generate_pkce_pair();
    let (v2, _) = generate_pkce_pair();
    assert_ne!(v1, v2);
}

#[test]
fn pkce_rejects_invalid_verifier_even_with_matching_digest() {
    for verifier in [
        "a".into(),
        "x".repeat(42),
        "x".repeat(129),
        " ".repeat(43),
        "é".repeat(43),
    ] {
        let challenge = base64url_encode(&Sha256::digest(verifier.as_bytes()));
        assert!(!verify_pkce_s256(&verifier, &challenge));
    }
    for verifier in ["x".repeat(43), "x".repeat(128), "a-._~".repeat(10)] {
        let challenge = base64url_encode(&Sha256::digest(verifier.as_bytes()));
        assert!(verify_pkce_s256(&verifier, &challenge));
    }
}

#[test]
fn every_minted_secret_has_the_minted_syntax() {
    for i in 0..256 {
        let secret = mint_secret().secret;
        assert!(
            has_minted_secret_syntax(&secret),
            "minted secret #{i} (len {})",
            secret.len()
        );
    }
    // The all-zero and all-one bodies are the extremes of the encoding.
    assert!(has_minted_secret_syntax(&format!(
        "{TOKEN_PREFIX}{}",
        base64url_encode(&[0u8; 32])
    )));
    assert!(has_minted_secret_syntax(&format!(
        "{TOKEN_PREFIX}{}",
        base64url_encode(&[0xffu8; 32])
    )));
}

#[test]
fn near_misses_do_not_have_the_minted_syntax() {
    let secret = mint_secret().secret;
    let body = &secret[TOKEN_PREFIX.len()..];
    for (i, candidate) in [
        String::new(),
        TOKEN_PREFIX.to_string(),
        // truncated, or one character too many
        secret[..secret.len() - 1].to_string(),
        format!("{secret}A"),
        // no prefix, or another prefix
        body.to_string(),
        format!("LDB_{body}"),
        // a character outside base64url
        format!("{TOKEN_PREFIX}{}+", &body[..MINTED_SECRET_BODY_LEN - 1]),
        format!("{TOKEN_PREFIX}{}=", &body[..MINTED_SECRET_BODY_LEN - 1]),
        // a last character with stray low bits ('B' is index 1)
        format!("{TOKEN_PREFIX}{}B", &body[..MINTED_SECRET_BODY_LEN - 1]),
        // a truncated redirect URL
        "/callback?state=abc".to_string(),
    ]
    .iter()
    .enumerate()
    {
        assert!(
            !has_minted_secret_syntax(candidate),
            "near-miss case {i} (len {})",
            candidate.len()
        );
    }
}

#[test]
fn minted_secret_debug_redacts_the_plaintext() {
    let minted = MintedSecret {
        secret: "ldb_SENTINEL-minted-secret-must-not-leak".to_string(),
        hash: "hash-is-fine".to_string(),
    };
    let debug = format!("{minted:?}");
    assert!(
        !debug.contains("SENTINEL"),
        "Debug output carried the plaintext secret"
    );
    assert!(debug.contains("hash-is-fine"));
}

#[test]
fn a_generated_s256_challenge_is_valid() {
    let (_, challenge) = generate_pkce_pair();
    assert!(valid_pkce_challenge(&challenge));
}

#[test]
fn a_challenge_with_stray_trailing_bits_is_not_valid() {
    let (_, challenge) = generate_pkce_pair();
    let last = *challenge.as_bytes().last().unwrap();
    let index = B64URL_ALPHABET.iter().position(|&c| c == last).unwrap();
    let stray = B64URL_ALPHABET[index | 0b01] as char;
    let non_canonical = format!("{}{stray}", &challenge[..challenge.len() - 1]);
    assert_eq!(non_canonical.len(), 43);
    assert!(!valid_pkce_challenge(&non_canonical));
}

#[test]
fn a_challenge_of_the_wrong_length_or_alphabet_is_not_valid() {
    let (_, challenge) = generate_pkce_pair();
    assert!(!valid_pkce_challenge(&challenge[..42]));
    assert!(!valid_pkce_challenge(&format!("{challenge}A")));
    assert!(!valid_pkce_challenge(&format!("{}=", &challenge[..42])));
}
