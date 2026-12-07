use super::*;

const REDIRECT: &str = "http://127.0.0.1:53124/callback";
const STATE: &str = "expected-state";

fn parse(input: &str) -> Result<PastedAuth, PasteError> {
    parse_pasted_authorization(input, REDIRECT, STATE)
}

#[test]
fn a_matching_redirect_url_yields_its_code() {
    assert_eq!(
        parse("http://127.0.0.1:53124/callback?code=ldb_abc&state=expected-state"),
        Ok(PastedAuth::Code("ldb_abc".to_string()))
    );
}

#[test]
fn parameter_order_and_surrounding_whitespace_do_not_matter() {
    assert_eq!(
        parse("  http://127.0.0.1:53124/callback?state=expected-state&code=ldb_abc\n"),
        Ok(PastedAuth::Code("ldb_abc".to_string()))
    );
}

#[test]
fn a_url_from_another_attempt_is_rejected_by_state() {
    assert_eq!(
        parse("http://127.0.0.1:53124/callback?code=ldb_abc&state=other"),
        Err(PasteError::StateMismatch)
    );
}

#[test]
fn a_url_without_state_is_rejected() {
    assert_eq!(
        parse("http://127.0.0.1:53124/callback?code=ldb_abc"),
        Err(PasteError::StateMismatch)
    );
}

#[test]
fn a_url_for_another_redirect_is_rejected() {
    let expected = PasteError::RedirectMismatch {
        expected: REDIRECT.to_string(),
    };
    for url in [
        // port
        "http://127.0.0.1:9999/callback?code=c&state=expected-state",
        // path
        "http://127.0.0.1:53124/other?code=c&state=expected-state",
        "http://127.0.0.1:53124/callback/?code=c&state=expected-state",
        // host
        "http://localhost:53124/callback?code=c&state=expected-state",
        "http://evil.example:53124/callback?code=c&state=expected-state",
        // scheme
        "https://127.0.0.1:53124/callback?code=c&state=expected-state",
    ] {
        assert_eq!(parse(url), Err(expected.clone()), "{url}");
    }
}

#[test]
fn a_url_without_a_code_is_rejected() {
    assert_eq!(
        parse("http://127.0.0.1:53124/callback?state=expected-state"),
        Err(PasteError::MissingCode)
    );
    assert_eq!(
        parse("http://127.0.0.1:53124/callback?code=&state=expected-state"),
        Err(PasteError::MissingCode)
    );
}

#[test]
fn a_url_with_two_codes_is_rejected() {
    assert_eq!(
        parse("http://127.0.0.1:53124/callback?code=a&code=b&state=expected-state"),
        Err(PasteError::DuplicateParameter("code"))
    );
}

#[test]
fn a_url_with_two_states_is_rejected() {
    assert_eq!(
        parse("http://127.0.0.1:53124/callback?code=a&state=expected-state&state=expected-state"),
        Err(PasteError::DuplicateParameter("state"))
    );
}

#[test]
fn a_url_with_both_code_and_error_is_rejected() {
    for query in [
        "code=a&error=access_denied",
        // An empty value does not make the other parameter win.
        "code=a&error=",
        "code=&error=access_denied",
        "code=&error=",
    ] {
        assert_eq!(
            parse(&format!(
                "http://127.0.0.1:53124/callback?{query}&state=expected-state"
            )),
            Err(PasteError::CodeAndError),
            "{query}"
        );
    }
}

#[test]
fn an_empty_error_alone_is_not_a_denial() {
    assert_eq!(
        parse("http://127.0.0.1:53124/callback?error=&state=expected-state"),
        Err(PasteError::MissingCode)
    );
}

/// A denial's `error`/`error_description` come from a URL anyone can craft:
/// rendered, its control characters are escaped so they cannot drive the
/// terminal, while ordinary text (non-ASCII included) stays readable.
#[test]
fn a_denial_renders_control_characters_escaped() {
    let denied = parse(
        "http://127.0.0.1:53124/callback?error=access%1b%5b2J_denied\
         &error_description=caf%C3%A9+no%0d%0aerror%3a+fake%c2%9b31m&state=expected-state",
    )
    .unwrap();
    let rendered = denied.to_string();
    assert_eq!(
        rendered,
        "authorization failed: access\\u{1b}[2J_denied: café no\\r\\nerror: fake\\u{9b}31m"
    );
    assert!(
        !rendered.chars().any(char::is_control),
        "no control character may reach the terminal: {rendered:?}"
    );
}

#[test]
fn escape_control_chars_keeps_ordinary_text() {
    assert_eq!(
        escape_control_chars("plain text, café ✓"),
        "plain text, café ✓"
    );
    assert_eq!(escape_control_chars("a\tb\u{7f}c"), "a\\tb\\u{7f}c");
}

#[test]
fn an_error_url_surfaces_error_and_description() {
    let result = parse(
        "http://127.0.0.1:53124/callback?error=access_denied\
         &error_description=the+user+said+no&state=expected-state",
    );
    assert_eq!(
        result,
        Ok(PastedAuth::Denied {
            error: "access_denied".to_string(),
            description: Some("the user said no".to_string()),
        })
    );
    assert_eq!(
        result.unwrap().to_string(),
        "authorization failed: access_denied: the user said no"
    );
}

#[test]
fn an_error_url_without_description() {
    assert_eq!(
        parse("http://127.0.0.1:53124/callback?error=access_denied&state=expected-state"),
        Ok(PastedAuth::Denied {
            error: "access_denied".to_string(),
            description: None,
        })
    );
}

#[test]
fn an_error_url_from_another_attempt_is_rejected() {
    assert_eq!(
        parse("http://127.0.0.1:53124/callback?error=access_denied&state=other"),
        Err(PasteError::StateMismatch)
    );
}

#[test]
fn a_malformed_url_never_falls_through_to_a_bare_code() {
    for input in [
        "127.0.0.1:53124/callback?code=ldb_abc&state=expected-state",
        "/callback?code=ldb_abc&state=expected-state",
        "?code=ldb_abc&state=expected-state",
        "code=ldb_abc",
        "error=access_denied",
        "http://[::1/callback?code=ldb_abc",
    ] {
        assert_eq!(parse(input), Err(PasteError::MalformedUrl), "{input}");
    }
}

#[test]
fn a_scheme_only_url_is_held_to_the_redirect_rules() {
    // `localhost:53124/...` parses as a URL with scheme `localhost`, so it
    // is a URL, not a bare code — and it fails the redirect check.
    assert!(matches!(
        parse("localhost:53124/callback?code=ldb_abc&state=expected-state"),
        Err(PasteError::RedirectMismatch { .. })
    ));
}

#[test]
fn a_bare_code_is_trimmed_and_accepted_without_a_state_check() {
    let code = crate::auth::mint_secret().secret;
    assert_eq!(parse(&format!("  {code} \r\n")), Ok(PastedAuth::Code(code)));
}

/// Bare input is a code only if it has the exact syntax of an issued one:
/// a truncated redirect URL must never be sent to `/token` as a code (and
/// end the wait), whatever it looks like.
#[test]
fn bare_input_without_the_code_syntax_is_rejected() {
    let code = crate::auth::mint_secret().secret;
    for (i, input) in [
        "/callback?state=expected-state".to_string(),
        "/callback".to_string(),
        "127.0.0.1:53124/callb".to_string(),
        "http".to_string(),
        "ldb_abc".to_string(),
        code[..code.len() - 1].to_string(),
        format!("{code}x"),
        format!("\"{code}\""),
        "a code with spaces".to_string(),
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(
            parse(input),
            Err(PasteError::NotACode),
            "case {i} (len {})",
            input.len()
        );
    }
}

#[test]
fn empty_input_is_rejected() {
    assert_eq!(parse(""), Err(PasteError::Empty));
    assert_eq!(parse("  \n"), Err(PasteError::Empty));
}

#[test]
fn every_error_has_a_message() {
    for error in [
        PasteError::Empty,
        PasteError::MalformedUrl,
        PasteError::RedirectMismatch {
            expected: REDIRECT.to_string(),
        },
        PasteError::StateMismatch,
        PasteError::DuplicateParameter("code"),
        PasteError::CodeAndError,
        PasteError::MissingCode,
        PasteError::NotACode,
    ] {
        assert!(!error.to_string().is_empty(), "{error:?}");
    }
    assert!(PasteError::RedirectMismatch {
        expected: REDIRECT.to_string()
    }
    .to_string()
    .contains(REDIRECT));
}

#[test]
fn the_callback_form_applies_the_same_rules() {
    assert_eq!(
        parse_authorization_response(
            "http://127.0.0.1:53124/callback?code=c&state=expected-state",
            REDIRECT,
            STATE
        ),
        Ok(PastedAuth::Code("c".to_string()))
    );
    assert_eq!(
        parse_authorization_response("http://127.0.0.1:53124/favicon.ico", REDIRECT, STATE),
        Err(PasteError::RedirectMismatch {
            expected: REDIRECT.to_string()
        })
    );
}

#[test]
fn pasted_code_debug_redacts_the_code() {
    let debug = format!("{:?}", PastedAuth::Code("ldb_SENTINEL-code".to_string()));
    assert!(
        !debug.contains("SENTINEL"),
        "Debug output carried the authorization code"
    );
    assert!(debug.contains("<redacted>"));
}
