use crate::auth::AuthMode;
use crate::daemon::resolve_auth_mode;
use localdb_core::{
    config::schema::{ServerAuthMode, ServerConfig},
    Error,
};
use std::net::SocketAddr;
#[test]
fn resolve_auth_mode_auto_loopback_is_open() {
    assert_eq!(
        resolve_auth_mode(loopback(), &server(ServerAuthMode::Auto)).unwrap(),
        AuthMode::Open
    );
}

#[test]
fn resolve_auth_mode_auto_non_loopback_is_enforced() {
    assert_eq!(
        resolve_auth_mode(non_loopback(), &server(ServerAuthMode::Auto)).unwrap(),
        AuthMode::Enforced
    );
}

#[test]
fn resolve_auth_mode_auto_ipv6_loopback_is_open() {
    assert_eq!(
        resolve_auth_mode("[::1]:7700".parse().unwrap(), &server(ServerAuthMode::Auto)).unwrap(),
        AuthMode::Open
    );
}

#[test]
fn resolve_auth_mode_auto_wildcard_is_enforced() {
    // An unspecified bind is reachable from any network — non-loopback
    // for enforcement purposes.
    assert_eq!(
        resolve_auth_mode(
            "0.0.0.0:7700".parse().unwrap(),
            &server(ServerAuthMode::Auto)
        )
        .unwrap(),
        AuthMode::Enforced
    );
}

#[test]
fn resolve_auth_mode_required_loopback_is_enforced() {
    assert_eq!(
        resolve_auth_mode(loopback(), &server(ServerAuthMode::Required)).unwrap(),
        AuthMode::Enforced
    );
}

#[test]
fn resolve_auth_mode_required_non_loopback_is_enforced() {
    assert_eq!(
        resolve_auth_mode(non_loopback(), &server(ServerAuthMode::Required)).unwrap(),
        AuthMode::Enforced
    );
}

#[test]
fn resolve_auth_mode_off_loopback_is_open() {
    assert_eq!(
        resolve_auth_mode(loopback(), &server(ServerAuthMode::Off)).unwrap(),
        AuthMode::Open
    );
}

#[test]
fn resolve_auth_mode_off_non_loopback_is_invalid_config() {
    let err = resolve_auth_mode(non_loopback(), &server(ServerAuthMode::Off)).unwrap_err();
    assert!(
        matches!(err, Error::InvalidConfig { ref message } if message.contains("192.0.2.1")),
        "expected InvalidConfig naming the bind address, got: {err:?}"
    );
}

#[test]
fn resolve_auth_mode_off_wildcard_is_invalid_config() {
    let err = resolve_auth_mode(
        "0.0.0.0:7700".parse().unwrap(),
        &server(ServerAuthMode::Off),
    )
    .unwrap_err();
    assert!(matches!(err, Error::InvalidConfig { .. }));
}

fn loopback() -> SocketAddr {
    "127.0.0.1:7700".parse().unwrap()
}
fn non_loopback() -> SocketAddr {
    "192.0.2.1:7700".parse().unwrap()
}

fn server(auth: ServerAuthMode) -> ServerConfig {
    ServerConfig {
        auth,
        ..Default::default()
    }
}

fn behind_public_url(auth: ServerAuthMode) -> ServerConfig {
    ServerConfig {
        public_url: Some("https://localdb.example.com".to_string()),
        ..server(auth)
    }
}

fn behind_trusted_proxy(auth: ServerAuthMode) -> ServerConfig {
    let mut config = server(auth);
    config.abuse_limits.trusted_proxies = vec!["127.0.0.1".to_string()];
    config
}

fn is_proxy_refusal(result: Result<AuthMode, Error>) -> bool {
    matches!(
        result,
        Err(Error::InvalidConfig { ref message })
            if message.contains("'required'") && message.contains("'off'")
    )
}

#[test]
fn resolve_auth_mode_auto_loopback_with_public_url_is_invalid_config() {
    let result = resolve_auth_mode(loopback(), &behind_public_url(ServerAuthMode::Auto));
    assert!(
        is_proxy_refusal(result),
        "auto on loopback behind a public_url must refuse to start, naming both choices"
    );
}

#[test]
fn resolve_auth_mode_auto_loopback_with_trusted_proxies_is_invalid_config() {
    let result = resolve_auth_mode(loopback(), &behind_trusted_proxy(ServerAuthMode::Auto));
    assert!(
        is_proxy_refusal(result),
        "auto on loopback with trusted_proxies must refuse to start, naming both choices"
    );
}

#[test]
fn resolve_auth_mode_auto_non_loopback_with_public_url_is_enforced() {
    assert_eq!(
        resolve_auth_mode(non_loopback(), &behind_public_url(ServerAuthMode::Auto)).unwrap(),
        AuthMode::Enforced
    );
}

#[test]
fn resolve_auth_mode_required_behind_a_proxy_is_enforced() {
    assert_eq!(
        resolve_auth_mode(loopback(), &behind_public_url(ServerAuthMode::Required)).unwrap(),
        AuthMode::Enforced
    );
    assert_eq!(
        resolve_auth_mode(loopback(), &behind_trusted_proxy(ServerAuthMode::Required)).unwrap(),
        AuthMode::Enforced
    );
}

#[test]
fn resolve_auth_mode_explicit_off_loopback_behind_a_proxy_is_open() {
    assert_eq!(
        resolve_auth_mode(loopback(), &behind_public_url(ServerAuthMode::Off)).unwrap(),
        AuthMode::Open
    );
    assert_eq!(
        resolve_auth_mode(loopback(), &behind_trusted_proxy(ServerAuthMode::Off)).unwrap(),
        AuthMode::Open
    );
}
