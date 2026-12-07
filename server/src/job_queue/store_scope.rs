//! Jobs keyed on the store *row* they were submitted for, not just its
//! name: `IndexJob.store_id` carries the name clients display, and a store
//! deleted and re-created under the same name shares it. Anything that
//! scopes jobs to stores a caller may see — a member's job count on
//! `GET /v1/status` — matches on the row id each registry entry holds.

use super::*;

impl JobQueue {
    /// [`Self::submit`] for a resolved store row: the job is named by
    /// `store_name`, as every job is, and also records `store_row_id`, so
    /// [`Self::list_jobs_with_store_ids`] can tell it apart from a job on a
    /// different store that once had the same name.
    pub async fn submit_for_store<F, Fut>(
        &self,
        store_row_id: &str,
        store_name: &str,
        scope: IndexJobScope,
        task: F,
    ) -> Result<IndexJob, Error>
    where
        F: FnOnce(ProgressSink) -> Fut + Send + 'static,
        Fut: Future<Output = Result<IndexJobStats, Error>> + Send + 'static,
    {
        self.submit_recording(store_name, Some(store_row_id.to_string()), scope, task)
            .await
    }

    /// Every job [`Self::list_jobs`] returns, each paired with the id of the
    /// store row it was submitted for — `None` for a job submitted without
    /// one (plain [`Self::submit`]). The id lives in the job's own registry
    /// entry, so it is listed exactly as long as the job is.
    pub async fn list_jobs_with_store_ids(&self) -> Vec<(IndexJob, Option<String>)> {
        self.list_registered(|entry| (entry.job.clone(), entry.store_row_id.clone()))
            .await
    }
}
