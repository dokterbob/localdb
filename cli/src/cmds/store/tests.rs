use super::*;

fn outcome(visibility: &str) -> StoreOutcome {
    StoreOutcome {
        name: "team".to_string(),
        id: "s1".to_string(),
        visibility: visibility.to_string(),
    }
}

#[test]
fn set_visibility_line_names_the_store_and_its_visibility() {
    assert_eq!(
        set_visibility_line(&outcome("shared")),
        "Store 'team' is now shared"
    );
    assert_eq!(
        set_visibility_line(&outcome("private")),
        "Store 'team' is now private"
    );
}

#[test]
fn store_outcome_json_reports_the_visibility() {
    assert_eq!(
        outcome("shared").to_json(),
        json!({ "status": "ok", "name": "team", "id": "s1", "visibility": "shared" })
    );
}

#[test]
fn store_list_line_ends_with_the_visibility() {
    let entry = StoreListEntry {
        name: "team".to_string(),
        visibility: "shared".to_string(),
        backend: "libsql".to_string(),
    };
    assert_eq!(store_list_line(&entry), "team [libsql] shared");
}

/// The daemon's own values win over the requested ones, which only fill in
/// for fields it left out; without an id there is no store to report.
#[test]
fn store_outcome_from_daemon_prefers_the_daemons_answer() {
    let full = json!({ "name": "renamed", "id": "s1", "visibility": "private" });
    let read = StoreOutcome::from_daemon(&full, "team", &StoreVisibility::Shared).unwrap();
    assert_eq!(read.to_json()["name"], "renamed");
    assert_eq!(read.to_json()["visibility"], "private");

    let sparse = json!({ "id": "s1" });
    let read = StoreOutcome::from_daemon(&sparse, "team", &StoreVisibility::Shared).unwrap();
    assert_eq!(read.to_json(), outcome("shared").to_json());

    let missing_id = json!({ "name": "team", "visibility": "shared" });
    let Err(err) = StoreOutcome::from_daemon(&missing_id, "team", &StoreVisibility::Shared) else {
        panic!("a response without an id must be refused");
    };
    assert_eq!(err.exit_code(), 1);
}
