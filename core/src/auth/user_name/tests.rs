use super::*;

fn rejected(name: &str) -> bool {
    matches!(validate_user_name(name), Err(Error::InvalidRequest { .. }))
}

#[test]
fn an_ordinary_name_is_accepted_and_trimmed() {
    assert_eq!(
        validate_user_name("  grace hopper ").unwrap(),
        "grace hopper"
    );
}

#[test]
fn an_empty_or_blank_name_is_rejected() {
    assert!(rejected(""));
    assert!(rejected("   \t "));
}

#[test]
fn a_name_with_a_control_character_is_rejected() {
    assert!(rejected("evil\u{1b}[2Jname"));
    assert!(rejected("two\nlines"));
    assert!(rejected("c1\u{9b}control"));
}

#[test]
fn a_name_longer_than_the_cap_is_rejected_by_characters_not_bytes() {
    assert!(validate_user_name(&"é".repeat(MAX_USER_NAME_CHARS)).is_ok());
    assert!(rejected(&"a".repeat(MAX_USER_NAME_CHARS + 1)));
}

#[test]
fn a_ulid_shaped_name_is_rejected_in_either_case() {
    let id = crate::ids::new_ulid();
    assert!(rejected(&id));
    assert!(rejected(&id.to_lowercase()));
    // 26 characters that are not a ULID are an ordinary name.
    assert!(validate_user_name("abcdefghijklmnopqrstuvwxyz").is_ok());
}

#[test]
fn a_dot_segment_name_is_rejected_but_dots_elsewhere_are_not() {
    assert!(rejected("."));
    assert!(rejected(".."));
    assert!(rejected(" .. "));
    assert!(validate_user_name("...").is_ok());
    assert!(validate_user_name(".alice").is_ok());
    assert!(validate_user_name("a.b").is_ok());
}
