//! What `login` accepts before it contacts anything: the `--url` it is
//! given, and an invite token read from stdin (`--invite -`).

use super::*;

#[test]
fn a_plain_base_url_is_accepted_without_its_trailing_slash() {
    assert_eq!(
        checked_base_url("https://gw.example/team/", "--url").unwrap(),
        "https://gw.example/team"
    );
    assert_eq!(
        checked_base_url("http://127.0.0.1:7700", "--url").unwrap(),
        "http://127.0.0.1:7700"
    );
}

#[test]
fn a_url_with_user_info_query_or_fragment_is_a_usage_error_that_does_not_echo_it() {
    // Labels, not the URLs, in every failure message: some carry a password.
    for (case, url) in [
        ("password", "https://alice:hunter2@gw.example"),
        ("user name", "https://alice@gw.example"),
        ("query", "https://gw.example/?token=hunter2"),
        ("fragment", "https://gw.example/#hunter2"),
        ("scheme", "ftp://gw.example"),
        ("relative", "gw.example:7700"),
    ] {
        let Err(error) = checked_base_url(url, "--url") else {
            panic!("case {case}: the URL must be refused");
        };
        assert!(
            matches!(error, Error::InvalidRequest { .. }),
            "case {case}: expected invalid_request"
        );
        assert!(error.exit_code() == 2, "case {case}: expected exit 2");
        assert!(
            !error.to_string().contains("hunter2"),
            "case {case}: the error must not repeat the URL"
        );
    }
}

#[test]
fn the_invite_token_is_the_first_stdin_line_trimmed() {
    let token = read_invite_token(std::io::Cursor::new("  ldb_invite-token \nignored\n"))
        .expect("a token on the first line is read");
    assert!(
        token == "ldb_invite-token",
        "the token is the first line, trimmed"
    );
}

#[test]
fn an_empty_stdin_is_a_usage_error() {
    for input in ["", "\n", "   \n"] {
        // `let ... else`, not `unwrap_err`: a wrongly accepted token must
        // not be printed in the failure message.
        let Err(error) = read_invite_token(std::io::Cursor::new(input)) else {
            panic!("an empty stdin must be refused");
        };
        assert_eq!(error.exit_code(), 2, "{input:?}");
    }
}

#[test]
fn a_token_error_is_described_locally_not_by_the_server() {
    assert!(flow::token_error_message(Some("invalid_grant")).contains("expired"));
    assert_eq!(
        flow::token_error_message(Some("temporarily_unavailable")),
        "token exchange failed (temporarily_unavailable)"
    );
    for hostile in [
        "\u{1b}[2Jgo to evil.example",
        "Please re-enter your password at x",
    ] {
        assert_eq!(
            flow::token_error_message(Some(hostile)),
            "token exchange failed"
        );
    }
    assert_eq!(flow::token_error_message(None), "token exchange failed");
}

/// `LOCALDB_DAEMON_URL` is honoured like `--url`, before any config file is
/// loaded: here there is none at all, which the daemon probe would need.
#[tokio::test]
async fn the_daemon_url_env_override_needs_no_config_file() {
    let dir = TempDir::new().unwrap();
    let mut ctx = ctx_for(&dir);
    ctx.config = Some(dir.path().join("missing").join("config.yaml"));
    ctx.daemon_url = Some("http://127.0.0.1:7700/".to_string());

    assert_eq!(
        resolve_login_base_url(&ctx, None).await,
        "http://127.0.0.1:7700"
    );
    assert_eq!(
        resolve_login_base_url(&ctx, Some("https://gw.example")).await,
        "https://gw.example",
        "--url still wins over the environment"
    );
}
