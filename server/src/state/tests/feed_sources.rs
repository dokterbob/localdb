//! Feed-source (`kind = "feed"`) tests.

use std::time::Duration;

use localdb_core::Error;

use super::common::make_state;

// --- #116: feed sources ---

#[tokio::test]
async fn add_feed_source_persists_clean_spec_and_config_json() {
    let (_dir, state) = make_state().await;
    state.add_store("notes", "private").await.unwrap();
    let source = state
        .add_source(
            "notes",
            "feed",
            serde_json::json!({
                "url": "https://example.com/feed.xml",
                "max_entries": 25,
                "fetch_full_content": false,
            }),
            "prose",
            None,
        )
        .await
        .unwrap();

    let fetched = state.get_source(&source.id).await.unwrap();
    assert_eq!(fetched.kind, "feed");
    assert_eq!(fetched.spec["url"], "https://example.com/feed.xml");
    assert_eq!(fetched.spec["max_entries"], 25);
    assert_eq!(fetched.spec["fetch_full_content"], false);
    // Never leak the raw config_json blob through the reconstructed spec.
    assert!(fetched.spec.get("config_json").is_none());
}

#[tokio::test]
async fn add_feed_source_bad_url_is_rejected() {
    let (_dir, state) = make_state().await;
    state.add_store("notes", "private").await.unwrap();
    let result = state
        .add_source(
            "notes",
            "feed",
            serde_json::json!({"url": "ftp://example.com/feed.xml"}),
            "prose",
            None,
        )
        .await;
    assert!(matches!(result, Err(Error::InvalidRequest { .. })));
    assert!(state
        .list_sources(&state.store_row("notes").await.unwrap())
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn add_feed_source_max_entries_zero_is_rejected() {
    let (_dir, state) = make_state().await;
    state.add_store("notes", "private").await.unwrap();
    let result = state
        .add_source(
            "notes",
            "feed",
            serde_json::json!({
                "url": "https://example.com/feed.xml",
                "max_entries": 0,
            }),
            "prose",
            None,
        )
        .await;
    assert!(matches!(result, Err(Error::InvalidRequest { .. })));
    assert!(state
        .list_sources(&state.store_row("notes").await.unwrap())
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn add_feed_source_refresh_is_accepted_and_surfaced() {
    let (_dir, state) = make_state().await;
    state.add_store("notes", "private").await.unwrap();
    let source = state
        .add_source(
            "notes",
            "feed",
            serde_json::json!({"url": "https://example.com/feed.xml"}),
            "prose",
            Some("1h"),
        )
        .await
        .unwrap();
    assert_eq!(source.refresh.as_deref(), Some("1h"));

    let fetched = state.get_source(&source.id).await.unwrap();
    assert_eq!(fetched.refresh.as_deref(), Some("1h"));
}

#[tokio::test]
async fn add_feed_source_registers_with_url_scheduler() {
    // A feed source with a refresh interval registers with the scheduler on
    // the same terms as a url source, so it actually gets polled.
    let (_dir, state) = make_state().await;
    state.add_store("notes", "private").await.unwrap();
    state
        .add_source(
            "notes",
            "feed",
            serde_json::json!({"url": "https://example.com/feed.xml"}),
            "prose",
            Some("1h"),
        )
        .await
        .unwrap();
    assert_eq!(state.scheduler_source_count().await, 1);
}

#[tokio::test]
async fn add_source_same_url_across_kinds_is_rejected_known_limitation() {
    // Known limitation (#116): `idx_sources_store_url` is UNIQUE on
    // (store_id, url) regardless of kind, so a url source and a feed
    // source can never coexist on the same URL within a store even
    // though they index semantically different content (raw page vs.
    // feed entries). This pins the current cross-kind ownership
    // behavior; making the constraint kind-aware is a follow-up, not
    // part of #116.
    let (_dir, state) = make_state().await;
    state.add_store("notes", "private").await.unwrap();
    state
        .add_source(
            "notes",
            "url",
            serde_json::json!({"url": "https://example.com/same"}),
            "prose",
            None,
        )
        .await
        .unwrap();

    let result = state
        .add_source(
            "notes",
            "feed",
            serde_json::json!({"url": "https://example.com/same"}),
            "prose",
            None,
        )
        .await;
    assert!(
        matches!(result, Err(Error::InvalidRequest { .. })),
        "expected InvalidRequest (duplicate URL across kinds), got: {:?}",
        result
    );
    assert_eq!(
        state
            .list_sources(&state.store_row("notes").await.unwrap())
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn remove_store_unregisters_all_sources() {
    let (_dir, state) = make_state().await;
    state.add_store("notes", "private").await.unwrap();
    state
        .add_source(
            "notes",
            "url",
            serde_json::json!({ "url": "https://example.com/a" }),
            "prose",
            Some("1h"),
        )
        .await
        .unwrap();
    state
        .add_source(
            "notes",
            "url",
            serde_json::json!({ "url": "https://example.com/b" }),
            "prose",
            Some("2h"),
        )
        .await
        .unwrap();
    state
        .add_source(
            "notes",
            "feed",
            serde_json::json!({ "url": "https://example.com/feed.xml" }),
            "prose",
            Some("3h"),
        )
        .await
        .unwrap();
    assert_eq!(state.scheduler_source_count().await, 3);
    state.remove_store("notes").await.unwrap();
    assert_eq!(
        state.scheduler_source_count().await,
        0,
        "url_scheduler should have 0 sources (url and feed alike) after remove_store"
    );
}

/// A store delete that fails inside the database leaves the store in
/// place, so its sources stay registered and keep refreshing.
#[tokio::test]
async fn remove_store_whose_delete_fails_keeps_its_sources_registered() {
    let (dir, state) = make_state().await;
    state.add_store("notes", "private").await.unwrap();
    state
        .add_source(
            "notes",
            "url",
            serde_json::json!({ "url": "https://example.com/a" }),
            "prose",
            Some("1h"),
        )
        .await
        .unwrap();
    assert_eq!(state.scheduler_source_count().await, 1);
    let conn = libsql::Builder::new_local(dir.path().join("localdb.db"))
        .build()
        .await
        .unwrap()
        .connect()
        .unwrap();
    conn.execute(
        "CREATE TRIGGER fail_store_delete BEFORE DELETE ON stores \
         BEGIN SELECT RAISE(FAIL, 'simulated store failure'); END",
        (),
    )
    .await
    .unwrap();

    assert!(state.remove_store("notes").await.is_err());
    assert_eq!(
        state.scheduler_source_count().await,
        1,
        "a failed delete must leave the store's sources registered"
    );
}

/// A caller dropped after the store row is deleted (an HTTP client that
/// disconnects from `DELETE /v1/stores/{name}`) does not cancel the
/// unregister: the removed store's sources still leave the scheduler, so no
/// tick keeps submitting refreshes for a store that no longer exists.
#[tokio::test]
async fn remove_store_dropped_after_its_delete_still_unregisters_the_sources() {
    let (_dir, state) = make_state().await;
    state.add_store("notes", "private").await.unwrap();
    for url in ["https://example.com/a", "https://example.com/b"] {
        state
            .add_source(
                "notes",
                "url",
                serde_json::json!({ "url": url }),
                "prose",
                Some("1h"),
            )
            .await
            .unwrap();
    }
    assert_eq!(state.scheduler_source_count().await, 2);

    // With the scheduler's lock held, the removal parks at the unregister
    // once the row is deleted; the caller is dropped right there.
    let lock = state.inner.url_scheduler.lock_records().await;
    let row_gone = async {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while state
            .inner
            .backend
            .get_store_by_name("notes")
            .await
            .unwrap()
            .is_some()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the store row was never deleted"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        _ = state.remove_store("notes") => {
            panic!("remove_store finished while the scheduler lock was held");
        }
        () = row_gone => {}
    }
    drop(lock);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while state.scheduler_source_count().await != 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the removed store's sources stayed registered after the caller was dropped"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
