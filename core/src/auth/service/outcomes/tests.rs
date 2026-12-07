use super::*;

const SENTINEL: &str = "ldb_SENTINEL-outcome-secret-must-not-leak";

fn assert_redacted(debug: &str) {
    assert!(
        !debug.contains(SENTINEL),
        "Debug output carried the sentinel secret"
    );
    assert!(debug.contains(REDACTED));
}

#[test]
fn redeem_outcome_closed_debug_redacts_request_secret() {
    let outcome = RedeemOutcome::Closed {
        request_id: "req-1".to_string(),
        request_secret: SENTINEL.to_string(),
    };
    let debug = format!("{outcome:?}");
    assert_redacted(&debug);
    assert!(debug.contains("req-1"));
}

#[test]
fn authorize_invite_outcome_closed_debug_redacts_request_secret() {
    let outcome = AuthorizeInviteOutcome::Closed {
        request_id: "req-2".to_string(),
        request_secret: SENTINEL.to_string(),
    };
    let debug = format!("{outcome:?}");
    assert_redacted(&debug);
    assert!(debug.contains("req-2"));
}

#[test]
fn poll_outcome_approved_debug_redacts_credential() {
    let outcome = PollOutcome::Approved {
        credential: SENTINEL.to_string(),
    };
    assert_redacted(&format!("{outcome:?}"));
    assert_eq!(format!("{:?}", PollOutcome::Pending), "Pending");
}
