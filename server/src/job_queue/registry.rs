//! The job registry and its bounded terminal-job retention: the shared
//! job_id → job map every `JobQueue` path reads and writes, and the
//! eviction that keeps its terminal history under a cap.
//!
//! An entry carries, beside the job clients see, the id of the store row
//! the job was submitted for. `IndexJob.store_id` carries the store's
//! name, which a store deleted and re-created under that name shares;
//! anything that scopes jobs to the stores a caller may see — a member's
//! job count on `GET /v1/status` — matches on the row id instead. Holding
//! both in one entry, under one lock, means the id is set when the job
//! becomes visible and leaves with it when it is evicted.

use std::collections::HashMap;
use std::sync::Arc;

use localdb_core::{IndexJob, IndexJobState};
use tokio::sync::RwLock;

/// One registry entry: the job, and the id of the store row it was
/// submitted for — `None` for a job submitted without one
/// (`JobQueue::submit`), which no store-scoped view counts.
#[derive(Debug, Clone)]
pub(super) struct RegisteredJob {
    pub(super) job: IndexJob,
    pub(super) store_row_id: Option<String>,
}

#[cfg(test)]
impl From<IndexJob> for RegisteredJob {
    fn from(job: IndexJob) -> Self {
        Self {
            job,
            store_row_id: None,
        }
    }
}

/// Shared job registry: job_id → [`RegisteredJob`].
pub(super) type JobRegistry = Arc<RwLock<HashMap<String, RegisteredJob>>>;

/// Maximum number of terminal (`Done`/`Failed`) jobs retained in the
/// registry. Pending/Running
/// jobs are never evicted regardless of this cap — only completed history
/// is bounded. Without this, a long-running daemon with scheduled URL/feed
/// refreshes would grow the registry without bound, and `GET /v1/jobs`
/// clones+serializes the whole thing on every call. Jobs are an ephemeral
/// operational record, not a permanent history — see
/// `evict_oldest_terminal_jobs_over_cap` and specs/05-surfaces.md's
/// `GET /jobs`/`GET /jobs/{id}` entries for the resulting contract (an
/// evicted job's id eventually 404s).
///
/// The cap is a target, not a hard ceiling: jobs terminal for less than
/// [`TERMINAL_RETENTION_GRACE_SECS`] are never evicted, so a burst of >cap
/// completions inside the grace window can
/// exceed it temporarily — bounded by the burst itself, and trimmed back to
/// the cap as entries age past the grace.
pub(super) const MAX_TERMINAL_JOBS: usize = 200;

/// How long a terminal job is immune to eviction after completing, regardless
/// of `MAX_TERMINAL_JOBS` pressure.
///
/// Covers the submit→first-attach window that in-band terminal delivery
/// ([`JobEvent::Terminal`](super::JobEvent::Terminal)) cannot: a daemon client can only subscribe to
/// `GET /v1/jobs/{id}/events` (or start polling `GET /v1/jobs/{id}`) after
/// `POST /v1/jobs` has returned, so a job that completes and is evicted in
/// that gap would 404 its own submitter's very first attach request. With
/// the grace, the client's first request always still finds the job (any
/// realistic submit→attach latency is far under a minute); once attached,
/// the SSE stream's terminal frame is delivered in-band and eviction is
/// irrelevant. `job_exec::run_job` never finishes meaningfully faster than
/// the grace on a non-trivial store anyway — this exists for the empty/tiny
/// store case where a job can complete in milliseconds.
pub(super) const TERMINAL_RETENTION_GRACE_SECS: u64 = 60;

/// The eviction cutoff for "now": terminal jobs whose `completed_at` is at
/// or after this instant are within [`TERMINAL_RETENTION_GRACE_SECS`] and
/// must not be evicted. Same fixed-width RFC 3339 shape as `completed_at`
/// itself (`localdb_core::ingestion::now_rfc3339`), so plain string
/// comparison orders correctly.
pub(super) fn terminal_eviction_cutoff() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    localdb_core::ingestion::format_secs_rfc3339(
        now_secs.saturating_sub(TERMINAL_RETENTION_GRACE_SECS),
    )
}

/// Evict the oldest terminal (`Done`/`Failed`) jobs, by `(completed_at,
/// id)`, until `registry` holds at most `cap` of them. Pending/Running jobs
/// are never touched — only
/// the terminal subset is counted against `cap` at all. A no-op when
/// terminal count is already at or under `cap` (the common case).
///
/// Called inline, still holding the caller's registry write lock, right
/// after every write that transitions a job to a terminal state (`submit`'s
/// send-failure path, and both of `process_job`'s terminal-write sites) —
/// so eviction is atomic with the write that triggered it, no separate lock
/// acquisition needed. `protect_id` is the job whose terminal transition
/// triggered this call: it is never an eviction candidate, no matter how it
/// sorts. Without that guarantee, `completed_at`'s
/// whole-second resolution means a burst of >`cap` completions inside one
/// second all tie on the sort key, and the just-completed job could evict
/// *itself* — `process_job` would then close its progress channel while
/// `get_job` on its id already 404s, so a CLI attached to that job
/// (`next_job_event` → poll fallback) reports a successful job as an attach
/// failure. Protecting the transitioning job can leave the registry one
/// over `cap` for the duration of that job's own tick in a same-second
/// burst — the next terminal write evicts it normally once it is no longer
/// the one in transition.
///
/// `completed_at` is an RFC 3339 string
/// (`localdb_core::ingestion::now_rfc3339`, fixed-width/zero-padded/UTC),
/// which sorts correctly under plain string comparison — no need to parse
/// it into a real timestamp type just to order by it. Ties (same second)
/// break deterministically by job id — a ULID, so lexicographic order is
/// creation order at millisecond granularity (within one millisecond a
/// ULID's random component makes the order arbitrary, but still a fixed
/// property of the ids, not of `HashMap` iteration order, which varies run
/// to run).
///
/// `cutoff` is the retention-grace boundary:
/// only terminal jobs strictly older than it (`completed_at < cutoff`) are
/// eviction candidates. Production passes [`terminal_eviction_cutoff`]
/// (now minus [`TERMINAL_RETENTION_GRACE_SECS`]); see that constant's doc
/// for why recently-terminal jobs must survive even over-cap. When the
/// protected/grace-covered set alone exceeds `cap`, the registry stays
/// over cap until entries age out — deliberate, bounded by the burst.
///
/// `cap` and `cutoff` are parameters (not read from the constants
/// internally) purely so tests can drive this with small, readable values
/// instead of needing `MAX_TERMINAL_JOBS` (200) real entries or a real
/// minute-long wait to observe the behavior.
pub(super) fn evict_oldest_terminal_jobs_over_cap(
    registry: &mut HashMap<String, RegisteredJob>,
    cap: usize,
    protect_id: &str,
    cutoff: &str,
) {
    let terminal_count = registry
        .values()
        .map(|entry| &entry.job)
        .filter(|j| matches!(j.state, IndexJobState::Done | IndexJobState::Failed))
        .count();
    if terminal_count <= cap {
        return;
    }

    let mut candidates: Vec<(String, String)> = registry
        .values()
        .map(|entry| &entry.job)
        .filter(|j| matches!(j.state, IndexJobState::Done | IndexJobState::Failed))
        .filter(|j| j.id != protect_id)
        .filter(|j| j.completed_at.as_deref().unwrap_or_default() < cutoff)
        .map(|j| (j.completed_at.clone().unwrap_or_default(), j.id.clone()))
        .collect();

    // Oldest first: ascending by `(completed_at, id)` — tuple order chosen
    // so a plain sort is the sort we want.
    candidates.sort();
    let overflow = terminal_count - cap;
    for (_, id) in candidates.into_iter().take(overflow) {
        registry.remove(&id);
    }
}
