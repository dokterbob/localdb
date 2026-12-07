//! `submit_for_store`/`list_jobs_with_store_ids`: each job carries the id of
//! the store row it was submitted for, apart from the name it displays.

use localdb_core::IndexJobScope;

use super::common::{ok_job, wait_for_done};
use crate::job_queue::JobQueue;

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
