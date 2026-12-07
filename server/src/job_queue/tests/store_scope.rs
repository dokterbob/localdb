//! `submit_for_store`/`list_jobs_with_store_ids`: each job carries the id of
//! the store row it was submitted for, apart from the name it displays.

use localdb_core::IndexJobScope;

use super::common::{ok_job, wait_for_done};
use crate::job_queue::{JobQueue, MAX_TERMINAL_JOBS};

#[tokio::test]
async fn jobs_are_listed_with_the_store_row_they_were_submitted_for() {
    let queue = JobQueue::new();
    let recorded = queue
        .submit_for_store("row-1", "docs", IndexJobScope::Store, ok_job)
        .await
        .unwrap();
    assert_eq!(recorded.store_id, "docs", "the job still displays the name");
    wait_for_done(&queue, &recorded.id).await;
    let plain = queue
        .submit("notes", IndexJobScope::Store, ok_job)
        .await
        .unwrap();
    wait_for_done(&queue, &plain.id).await;

    let listed = queue.list_jobs_with_store_ids().await;
    let row_of = |id: &str| {
        listed
            .iter()
            .find(|(job, _)| job.id == id)
            .map(|(_, row_id)| row_id.clone())
            .expect("job is listed")
    };
    assert_eq!(row_of(&recorded.id).as_deref(), Some("row-1"));
    assert_eq!(row_of(&plain.id), None);
}

/// The store row id lives in the job's registry entry: listing the jobs —
/// what every `GET /v1/status` does — never drops it, however often or
/// whenever it runs relative to a submission.
#[tokio::test]
async fn a_jobs_store_row_id_survives_status_reads() {
    let queue = JobQueue::new();
    queue.list_jobs_with_store_ids().await;
    let job = queue
        .submit_for_store("row-1", "docs", IndexJobScope::Store, ok_job)
        .await
        .unwrap();
    for _ in 0..3 {
        queue.list_jobs_with_store_ids().await;
        queue.list_jobs().await;
    }
    wait_for_done(&queue, &job.id).await;

    let listed = queue.list_jobs_with_store_ids().await;
    let row_id = listed
        .iter()
        .find(|(listed, _)| listed.id == job.id)
        .and_then(|(_, row_id)| row_id.as_deref());
    assert_eq!(row_id, Some("row-1"));
}

/// Evicting a terminal job takes its store row id with it: nothing about an
/// evicted job outlives its registry entry.
#[tokio::test]
async fn eviction_drops_a_jobs_store_row_id_with_the_job() {
    let queue = JobQueue::new();
    let job = queue
        .submit_for_store("row-evicted", "docs", IndexJobScope::Store, ok_job)
        .await
        .unwrap();
    let done = wait_for_done(&queue, &job.id).await;
    // Age the finished job past the retention grace, then fill the cap
    // with newer aged entries so it is the oldest terminal job.
    queue
        .registry
        .write()
        .await
        .get_mut(&job.id)
        .expect("the job is registered")
        .job
        .completed_at = Some("2000-01-01T00:00:00Z".to_string());
    for i in 0..MAX_TERMINAL_JOBS {
        let mut filler = done.clone();
        filler.id = format!("filler-{i:03}");
        filler.completed_at = Some("2020-01-01T00:00:00Z".to_string());
        queue.test_insert_job(filler).await;
    }

    let listed = queue.list_jobs_with_store_ids().await;
    assert!(listed.iter().all(|(listed, _)| listed.id != job.id));
    assert!(listed
        .iter()
        .all(|(_, row_id)| row_id.as_deref() != Some("row-evicted")));
    assert!(queue
        .registry
        .read()
        .await
        .values()
        .all(|entry| entry.store_row_id.as_deref() != Some("row-evicted")));
}
