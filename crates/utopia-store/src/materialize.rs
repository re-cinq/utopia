//! Open statements under a bound signature become typed facts (pieces 3 and 4 of decision 3 of 0044; see 0067, 0068).
//!
//! The typed graph is a view: one typed row = one triple, drawn from one or more open statements and their signature bindings.
//! The predicate is the attribute the binding gives; subject and object follow the binding's direction (reverse means the statement's object becomes the subject); literal values,
//! temporal axis, source time, and confidence come from the statement; evidence and qualifiers are each copied once; sources are recorded in `typed_fact_sources`,
//! with `from_statement_id` being the first. Statements carrying a mood qualifier do not count.
//!
//! Writing rows goes through the typed graph's own gate ([`crate::graph::insert_fact`] / [`crate::graph::insert_value_fact`]): the same assertion
//! with the same start reuses that row; a bare row is replaced by a timed observation and chained, and an "ended" marker closes the open row — two documents saying
//! the same thing make one edge on the timeline.
//!
//! Recomputation is a set operation, and the result is the same however many times it runs: first delete sources that no longer hold (statement voided, signature no longer bound,
//! bound to another attribute or reversed, the row itself voided), then void typed rows whose sources are all gone, and finally fill in the (statement, binding) pairs that should exist but do not
//! — a row with the same assertion absorbs the pair, and only when there is none is a new row created. No model call.
//!
//! The written rows are then **reconciled** (#899): on the write path, extraction and a confirmed state fact each recompute the timeline along the attribute's uniqueness
//! direction (`temporal::reconcile_new_fact`); a materialized row is the same kind of observation, so this step must not be skipped
//! — otherwise two values of a functional attribute would each stay open, and a later observation could not close the earlier one. Reconciliation runs
//! after the recomputation commits: each reconciliation opens its own transaction and takes its own locks, so it is not done inside the materialization transaction.

use sqlx::PgPool;
use utopia_core::AppResult;
use uuid::Uuid;

use crate::graph::{insert_fact_on, FactObject, Validity};
use serde_json::Value;

/// How a statement that states just one moment (start equals end) bound to a state attribute is read, see [`span_of`]: the binding says
/// `start` runs from that moment on, `end` runs up to that moment, and a binding that says `none` or says nothing reads the span named by that date
/// (0053 revision 2026-10-22). Previously `none` and unstated did not make typed rows (`MOMENT_UNREAD`), and every annual figure in four company
/// profiles was lost that way; copying the start and end would write a state that holds at no moment, so the end
/// moves to the end of the bucket, marked with `end_after_period`, so the reader can print the 2023 the original wrote
/// The attribute's datatype and unit; values are read by them ([`attribute_value`]). `rt` is the attribute bound to or implied by the rule,
/// when it is a relation the datatype is NULL and the value is written as-is
const SHAPE: &str = "CASE WHEN rt.kind = 'attribute' THEN rt.datatype END AS datatype, rt.unit";

/// What one round of recomputation wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Voided typed rows (their sources were all gone)
    pub retired: u64,
    /// Newly created typed rows
    pub added: u64,
    /// Statements merged into existing rows
    pub merged: u64,
    /// Implied rows derived by a rule (piece 5 of decision 3 of 0044), newly created
    pub implied: u64,
    /// The number of correction rows rewritten by reconciliation's automatic closing (#899)
    pub corrected: u64,
    /// The number of conflicts reconciliation could not decide and handed to a human
    pub conflicts: u32,
    /// How the copy for the whole base after commit ended (RC-019). The rows and the outcome above
    /// are committed however it ended.
    pub provenance: ProvenanceCopy,
}

/// How the copy of evidence and role words for the whole base ended, after the recompute
/// committed (RC-019).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProvenanceCopy {
    /// Nothing was left to copy: no mark of the base, and its full walk finished (RC-045)
    #[default]
    Done,
    /// Another run held the base, so the copy stopped and gave its connection back: run it again later
    Busy,
    /// A batch failed; the batches before it stay copied: run it again
    Failed,
    /// The copy used its time ([`PROVENANCE_BUDGET`]) and stopped after a committed batch with
    /// more left: queue a copy-only continuation ([`enqueue_provenance_copy`]) (RC-045)
    More,
    /// A full recompute of the base is queued, so the copy stopped after a committed batch and
    /// gave the base to it. Nothing to queue: that recompute runs the copy after itself (RC-045)
    Yielded,
}

/// How long one job copies (the walk or the marks) before it stops after the batch it is in and
/// hands the rest to a continuation, so the base's typed recompute is never shut out for longer
/// (RC-045).
pub const PROVENANCE_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

/// The payload field that marks a `materialize_typed` job as a copy-only continuation: it runs
/// the provenance copy for the base without recomputing it (RC-045). It keeps the recompute's
/// kind, and so its place in the claim order.
pub const PROVENANCE_ONLY: &str = "provenance_only";

/// Whether a `materialize_typed` job payload asks only for the provenance copy.
pub fn is_provenance_only(payload: &serde_json::Value) -> bool {
    payload.get(PROVENANCE_ONLY).and_then(|v| v.as_bool()) == Some(true)
}

/// What a `materialize_typed` job does once the copy for the rest of its base stopped (RC-045).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyFollowUp {
    /// The job ends: nothing was left, or a queued recompute takes the rest
    End,
    /// The job ends after queuing a copy-only continuation ([`enqueue_provenance_copy`])
    QueueContinuation,
    /// The job is parked behind the base's lock and comes back after this long, like a busy recompute: it spends no attempts
    /// while the lock is held (`Deferred::behind_lock`)
    Defer(std::time::Duration),
    /// The job fails, to be retried within its attempts
    Retry,
}

/// The job's follow-up for how its copy ended: a copy out of time queues a continuation, so a
/// recompute queued for the base meanwhile is claimed in between; one that stopped for a queued
/// recompute leaves the rest to it; a failed batch is retried (RC-019, RC-045).
///
/// A busy base: after the job's own recompute, which committed, the job ends and queues a copy-only continuation, as when
/// its time ran out. Parking it would run the whole recompute again only for the copy, and it would spend attempts once
/// its wait window was over: job 6056553 (10 Dec 2026) waited behind the lock for over an hour before it ran, and failed
/// on its copy. A copy-only job parks for ten seconds behind the lock: queuing a continuation of itself would be claimed
/// at once and meet the lock again.
pub fn job_follow_up(copy: ProvenanceCopy, run: JobRun) -> CopyFollowUp {
    match (copy, run) {
        (ProvenanceCopy::Done | ProvenanceCopy::Yielded, _) => CopyFollowUp::End,
        (ProvenanceCopy::More, _) | (ProvenanceCopy::Busy, JobRun::Recompute) => {
            CopyFollowUp::QueueContinuation
        }
        (ProvenanceCopy::Busy, JobRun::CopyOnly) => {
            CopyFollowUp::Defer(std::time::Duration::from_secs(10))
        }
        (ProvenanceCopy::Failed, _) => CopyFollowUp::Retry,
    }
}

/// Which `materialize_typed` run a copy followed: the copy right after the job's own recompute, or a copy-only continuation
/// ([`is_provenance_only`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobRun {
    Recompute,
    CopyOnly,
}

/// What a `materialize_typed` job returns once the copy for the rest of its base stopped: the
/// decision is [`job_follow_up`] (RC-019, RC-045).
pub async fn follow_up_job(
    pool: &PgPool,
    kb_id: Uuid,
    copy: ProvenanceCopy,
    run: JobRun,
) -> anyhow::Result<()> {
    match job_follow_up(copy, run) {
        CopyFollowUp::End => Ok(()),
        CopyFollowUp::QueueContinuation => {
            enqueue_provenance_copy(pool, kb_id).await?;
            Ok(())
        }
        CopyFollowUp::Defer(retry_in) => Err(anyhow::anyhow!("provenance copy waits for the base")
            .context(utopia_core::Deferred::behind_lock(retry_in))),
        CopyFollowUp::Retry => {
            anyhow::bail!("provenance copy failed after the recompute committed")
        }
    }
}

/// Whether a caller outside the job queue (phrase alignment's waiting recompute) queues a copy-only
/// continuation after its copy: whenever the copy did not finish, except when it stopped for a
/// queued recompute, which copies after itself (RC-045).
pub fn continuation_needed(copy: ProvenanceCopy) -> bool {
    !matches!(copy, ProvenanceCopy::Done | ProvenanceCopy::Yielded)
}

/// Queues the copy-only continuation for the base, unless one is queued already.
pub async fn enqueue_provenance_copy(pool: &PgPool, kb_id: Uuid) -> AppResult<()> {
    crate::jobs::enqueue_unless_queued(
        pool,
        crate::phrase_bindings::MATERIALIZE_KIND,
        serde_json::json!({ "kb_id": kb_id, PROVENANCE_ONLY: true }),
    )
    .await?;
    Ok(())
}

/// The copy-only continuation's run: the copy for the base, within [`PROVENANCE_BUDGET`], without
/// a recompute (RC-045).
pub async fn copy_provenance_job(pool: &PgPool, kb_id: Uuid) -> ProvenanceCopy {
    copy_rest(
        pool,
        kb_id,
        PROVENANCE_BATCH,
        PROVENANCE_BUDGET,
        CopyRun::Continuation,
    )
    .await
}

/// Keep the candidate snapshot in Postgres while the same transaction applies each row.
/// A SQLx row stream would borrow the connection across the writes. A non-holdable cursor
/// leaves the connection available between fetches. Transaction rollback closes all cursors.
struct CandidateRows<T> {
    fetches: std::vec::IntoIter<&'static str>,
    batch: std::vec::IntoIter<T>,
}

impl<T> CandidateRows<T>
where
    T: for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> + Send + Unpin,
{
    fn new(fetches: Vec<&'static str>) -> Self {
        Self {
            fetches: fetches.into_iter(),
            batch: Vec::new().into_iter(),
        }
    }

    async fn next(
        &mut self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> AppResult<Option<T>> {
        loop {
            if let Some(row) = self.batch.next() {
                return Ok(Some(row));
            }
            let Some(&fetch) = self.fetches.as_slice().first() else {
                return Ok(None);
            };
            self.batch = sqlx::query_as(fetch)
                .fetch_all(&mut **tx)
                .await?
                .into_iter();
            if self.batch.len() == 0 {
                self.fetches.next();
            }
        }
    }
}

/// A (statement, binding) pair to materialize, plus what to copy from the statement.
#[derive(sqlx::FromRow)]
struct Due {
    statement: Uuid,
    property: Uuid,
    direction: String,
    subject_id: Uuid,
    object_id: Option<Uuid>,
    /// When the object is an entity, its name: bound to a text attribute, the name is the value (0044 revision 2026-10-22)
    object_name: Option<String>,
    object_value: Option<serde_json::Value>,
    valid_from: Option<chrono::DateTime<chrono::Utc>>,
    valid_from_precision: Option<String>,
    valid_from_grade: Option<String>,
    valid_to: Option<chrono::DateTime<chrono::Utc>>,
    valid_to_precision: Option<String>,
    attested_from: Option<chrono::DateTime<chrono::Utc>>,
    confidence: f32,
    /// Which end the binding marks a moment on (start / end / none, NULL unknown)
    marks: Option<String>,
    /// The temporal semantics of the attribute bound to
    temporal: Option<String>,
    /// Whether what is bound is a relation or an attribute
    kind: String,
    /// When the bound thing is an attribute, its datatype and unit; values are read by them ([`attribute_value`])
    datatype: Option<String>,
    unit: Option<String>,
}

/// Recomputes one KB, waiting for the base's `typed_materialize` lock as long as another run holds it.
///
/// No job takes this path any more (RC-051): a job waiting here held its worker slot and a connection behind a full recompute, once for
/// eight hours. Jobs call [`materialize_or_queue`] or [`try_materialize`]; the tests that need a recompute to happen now call this.
pub async fn materialize(pool: &PgPool, kb_id: Uuid) -> AppResult<Outcome> {
    // A worker and a human review can recompute the same base concurrently.
    // Serialize before reading due statements, and use this connection for the
    // whole recompute so waiting runs cannot exhaust the pool with lock holders.
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('typed_materialize'), hashtext($1))")
        .bind(kb_id.to_string())
        .execute(&mut *tx)
        .await?;
    let (outcome, written) = materialize_in_tx(&mut tx, kb_id).await?;
    tx.commit().await?;
    let mut outcome = reconcile_written(pool, kb_id, outcome, &written).await?;
    outcome.provenance = copy_provenance_after(pool, kb_id).await;
    Ok(outcome)
}

/// The typed rows written by this round (newly created or merged) are reconciled along their own uniqueness timelines (#899). Only state rows and
/// predicates that declare uniqueness have timelines; `timelines_of` filters by itself, and the others spin idle here
async fn reconcile_written(
    pool: &PgPool,
    kb_id: Uuid,
    mut outcome: Outcome,
    written: &[Uuid],
) -> AppResult<Outcome> {
    if !written.is_empty() {
        let report = crate::temporal::reconcile_facts(pool, kb_id, written).await?;
        outcome.corrected = report.corrected.len() as u64;
        outcome.conflicts = report.conflicts;
    }
    Ok(outcome)
}

/// The entry point inside a task (0051): **try the lock, do not wait.** If it gets `typed_materialize`, it runs the full recomputation
/// on this connection and commits; if it cannot get the lock, it rolls back and returns `None`, and the caller marks it `Deferred` to come back later.
///
/// Why not wait for the lock as `materialize` does: waiting for the lock holds a connection from the pool, so several decisions clicked in a row each
/// queue a job holding a connection, and the pool empties (0051 §Alternatives). Nor is it like the old
/// human entry point with its 2-second wait budget: a job has nobody in front of a screen, so a timeout merely pushes the same recomputation
/// to the next retry; it is better not to wait at all. A human's single click commits only the decision and this job (same transaction,
/// `phrase_bindings::decide_with_delivery`); what the screen waits on is an event, not a lock.
pub async fn try_materialize(pool: &PgPool, kb_id: Uuid) -> AppResult<Option<Outcome>> {
    try_materialize_run(pool, kb_id, Run::Marked).await
}

/// [`try_materialize`] over the whole base (RC-058): the nightly run, which also takes what no mark records.
pub async fn try_materialize_full(pool: &PgPool, kb_id: Uuid) -> AppResult<Option<Outcome>> {
    try_materialize_run(pool, kb_id, Run::Whole).await
}

/// [`try_materialize`] for the job a stopped run queued ([`is_rest_only`]): the due statements it left, without the
/// cleanup it already did (RC-054).
pub async fn try_materialize_rest(pool: &PgPool, kb_id: Uuid) -> AppResult<Option<Outcome>> {
    try_materialize_run(pool, kb_id, Run::Rest).await
}

async fn try_materialize_run(pool: &PgPool, kb_id: Uuid, run: Run) -> AppResult<Option<Outcome>> {
    let mut tx = pool.begin().await?;
    let acquired: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_xact_lock(hashtext('typed_materialize'), hashtext($1))",
    )
    .bind(kb_id.to_string())
    .fetch_one(&mut *tx)
    .await?;
    if !acquired {
        tx.rollback().await?;
        return Ok(None);
    }
    let (outcome, written) = materialize_in_tx_within(&mut tx, kb_id, run, WRITTEN_PER_RUN).await?;
    tx.commit().await?;
    let mut outcome = reconcile_written(pool, kb_id, outcome, &written).await?;
    outcome.provenance = copy_provenance_after(pool, kb_id).await;
    Ok(Some(outcome))
}

/// The error a `materialize_typed` job returns when [`try_materialize`] or [`try_materialize_rest`] found the base's
/// `typed_materialize` lock taken: come back in ten seconds. The lock is a transaction lock, so it ends with the run that holds
/// it; the job waits behind it without spending attempts, however long that run takes.
pub fn busy_error() -> anyhow::Error {
    anyhow::anyhow!("typed projection busy").context(utopia_core::Deferred::behind_lock(
        std::time::Duration::from_secs(10),
    ))
}

/// The recompute a job needs, without waiting for the lock (RC-051): [`try_materialize`], and when another run holds the base's
/// `typed_materialize` lock, a `materialize_typed` job of the base is queued, unless one is already queued, and `None` comes back at once.
///
/// The queued job reads the current binding when it runs, which is after the run that holds the lock, so a binding written before this
/// call is still projected. It takes the try-lock path of its own and defers while the base is busy (0051).
pub async fn materialize_or_queue(pool: &PgPool, kb_id: Uuid) -> AppResult<Option<Outcome>> {
    if let Some(outcome) = try_materialize(pool, kb_id).await? {
        return Ok(Some(outcome));
    }
    crate::jobs::enqueue_unless_queued(
        pool,
        crate::phrase_bindings::MATERIALIZE_KIND,
        serde_json::json!({ "kb_id": kb_id }),
    )
    .await?;
    Ok(None)
}

/// The copy for the whole base once the recompute and its reconciliation committed. Neither a busy
/// base nor a failure undoes the recompute: its rows, their evidence and its outcome are committed
/// and a copied batch stays copied. The caller reports how it ended
/// ([`Outcome::provenance`]) and the copy is run again until it finds nothing left (RC-019, RC-045).
async fn copy_provenance_after(pool: &PgPool, kb_id: Uuid) -> ProvenanceCopy {
    copy_rest(
        pool,
        kb_id,
        PROVENANCE_BATCH,
        PROVENANCE_BUDGET,
        CopyRun::AfterRecompute,
    )
    .await
}

/// Which copy runs, and so when it gives the base to a queued full recompute (RC-045).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CopyRun {
    /// The copy right after its own recompute: it copies for its whole budget before it gives the
    /// base to a queued recompute. A large base nearly always has the next recompute queued, so a
    /// copy that yielded at once copied nothing, round after round.
    AfterRecompute,
    /// A copy-only continuation: it gives the base to a queued recompute before every batch.
    Continuation,
}

/// The copy for the base as a job runs it: for at most `budget`, giving the base to a queued full
/// recompute as `run` says (RC-045).
pub(crate) async fn copy_rest(
    pool: &PgPool,
    kb_id: Uuid,
    batch: i64,
    budget: std::time::Duration,
    run: CopyRun,
) -> ProvenanceCopy {
    match copy_provenance_within(pool, kb_id, batch, Some(budget), run, || async { Ok(()) }).await {
        Ok(CopyEnd::Finished(_)) => ProvenanceCopy::Done,
        Ok(CopyEnd::Busy) => ProvenanceCopy::Busy,
        Ok(CopyEnd::OutOfTime(_)) => ProvenanceCopy::More,
        Ok(CopyEnd::Yielded(_)) => ProvenanceCopy::Yielded,
        Err(e) => {
            tracing::warn!(%kb_id, error = %e, "provenance copy failed after the recompute committed");
            ProvenanceCopy::Failed
        }
    }
}

/// The most typed rows one recompute writes from bound statements before it commits (RC-054).
///
/// The recompute is one transaction under the base's lock, and it writes a row at a time: about fifty a second on the
/// internal cluster. Three million due statements were one transaction of twenty hours there, which every restart of
/// the pod rolled back whole, so no recompute of that base finished. A run that reaches this number commits what it
/// wrote and queues the next run in the same transaction. Nothing else is needed to resume: a statement that has its
/// typed row is no longer due.
///
/// The run's transaction also holds row locks on the facts it touched until it commits, and other jobs wait for them.
/// Under load the internal cluster's largest base wrote about 15 rows a second, so 100,000 rows were a transaction of
/// nearly two hours, and on 10 Dec 2026 statement extractions waiting for its locks took all 44 pool connections and
/// stopped the worker. 10,000 rows are about ten minutes there. Each run reads the due statements again first, which
/// costs minutes on such a base, so the limit is not set lower.
pub const WRITTEN_PER_RUN: u64 = 10_000;

/// Which part of a recompute a run does (RC-054).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Run {
    /// Everything: the cleanup of sources and rows that no longer hold (steps 0 to 2) over the whole base, then the
    /// due statements, and the witnesses of every typed row. The nightly run, and a base's first run after migration
    /// 9031 (RC-058).
    Whole,
    /// The cleanup and the witness sync for what the base's marks reach (RC-058), then the due statements. A base
    /// that has not had its first full run yet runs [`Run::Whole`] instead.
    Marked,
    /// The due statements a run that stopped at [`WRITTEN_PER_RUN`] left. The cleanup is not repeated: the stopped run
    /// did it, and on a large base it is the longer part (over an hour on the internal cluster, #199). A binding
    /// changed since then has queued a whole recompute of its own.
    Rest,
}

/// The payload field that marks a `materialize_typed` job as the run after one that stopped at its limit ([`Run::Rest`]).
pub const REST_ONLY: &str = "rest_only";

/// The payload field that marks a `materialize_typed` job as the nightly run over the whole base (RC-058).
pub const FULL: &str = "full";

/// The hour of the nightly full recompute, UTC (RC-058): night in Europe, where the internal cluster's users work, and
/// three hours before Lore's nightly jobs at 05:00.
pub const FULL_RUN_HOUR_UTC: u32 = 2;

/// How long from `now` until the next nightly full recompute.
pub fn until_next_full_run(now: chrono::DateTime<chrono::Utc>) -> std::time::Duration {
    use chrono::Duration;
    let today = now
        .date_naive()
        .and_hms_opt(FULL_RUN_HOUR_UTC, 0, 0)
        .expect("a valid hour")
        .and_utc();
    let next = if now < today {
        today
    } else {
        today + Duration::days(1)
    };
    (next - now).to_std().unwrap_or_default()
}

/// The bases that have live typed rows: the ones the nightly full recompute runs for (RC-058).
pub async fn bases_with_typed_rows(pool: &PgPool) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT kb.id FROM knowledge_bases kb
          WHERE EXISTS (SELECT 1 FROM facts f
                         WHERE f.kb_id = kb.id AND f.layer = 'typed' AND f.invalidated_at IS NULL)",
    )
    .fetch_all(pool)
    .await?)
}

/// Whether a `materialize_typed` job payload asks for the whole base.
pub fn is_full(payload: &serde_json::Value) -> bool {
    payload.get(FULL).and_then(|v| v.as_bool()) == Some(true)
}

/// Whether a `materialize_typed` job payload asks only for the statements a stopped run left.
pub fn is_rest_only(payload: &serde_json::Value) -> bool {
    payload.get(REST_ONLY).and_then(|v| v.as_bool()) == Some(true)
}

async fn materialize_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kb_id: Uuid,
) -> AppResult<(Outcome, Vec<Uuid>)> {
    materialize_in_tx_within(tx, kb_id, Run::Whole, WRITTEN_PER_RUN).await
}

/// [`materialize_in_tx`] with the part to do, and the run's limit as an argument so a test reaches it with a handful of
/// statements.
async fn materialize_in_tx_within(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kb_id: Uuid,
    run: Run,
    written_per_run: u64,
) -> AppResult<(Outcome, Vec<Uuid>)> {
    // The statements that scan the whole base (steps 0 to 3, the implication scans and the
    // attestation sync) are not cached: a cached statement switches to a generic plan after a few
    // runs, and a generic plan cannot see how many rows `kb_id = $1` selects. The source cleanup's
    // generic plan ran for hours on a production base where the plan for its own id takes two
    // seconds (#1298). The per-row statements in the loops stay cached.
    // The rows written this round (newly created and merged) are reconciled after commit
    let mut written: Vec<Uuid> = Vec::new();
    // The run's own writes record no marks (migration 9031): it takes them into account itself
    sqlx::query("SELECT set_config('utopia.typed_recompute', 'on', true)")
        .execute(&mut **tx)
        .await?;
    // Marks exist only from migration 9031 on: a base reads them once it had a full run since (RC-058)
    let run = if run == Run::Marked && !marked::had_full_run(tx, kb_id).await? {
        Run::Whole
    } else {
        run
    };
    // What the marks reach, for a marked run; a full run covers it all and forgets the same marks (RC-058)
    // A full run holds the base row before it writes, so a base delete cannot deadlock with it (RC-058)
    if run == Run::Whole && !marked::hold_base(tx, kb_id).await? {
        return Ok((Outcome::default(), written));
    }
    let mut reach = match run {
        Run::Marked => marked::reach(tx, kb_id).await?,
        Run::Whole => marked::read_all(tx, kb_id).await?,
        Run::Rest => marked::Reach::default(),
    };
    let retired = if run == Run::Marked {
        // 1 and 2 for what the marks reach (RC-058): the sources of the reached statements that no longer hold, then the
        // reached rows left without a source. Step 0 is a repair of rows written before #966 and waits for the nightly run;
        // 1b reads only the base's rules and stays whole
        // The rows whose sources step 1 deletes are found by those sources, so they are taken from the delete itself,
        // and step 2 and the witness sync reach them as rows
        let cut: Vec<Uuid> = if reach.statements.is_empty() {
            Vec::new()
        } else {
            sqlx::query_scalar(&format!(
                "{} RETURNING src.fact_id",
                source_cleanup_sql(true)
            ))
            .persistent(false)
            .bind(kb_id)
            .bind(&reach.statements)
            .fetch_all(&mut **tx)
            .await?
        };
        let lost = implied_source_cleanup(tx, kb_id).await?;
        reach.rows.extend(cut);
        reach.rows.extend(lost);
        reach.rows.sort_unstable();
        reach.rows.dedup();
        marked::retire_reached(tx, kb_id, &reach.statements, &reach.rows).await?
    } else if run == Run::Whole {
        // 0. A materialized state row whose start equals its end (copied as-is before #966 wrote a moment) holds at no moment: void it; its statement
        //    is recomputed in step 3 with the reading the binding gives — "joined that day" and "since that day" settle again into a span starting that day.
        //    Only copies are recognized: it has a source statement whose two ends are exactly this moment (typed rows check typed_fact_sources; implied rows
        //    check implied_fact_sources). A row a human edited to have equal start and end also carries from_statement_id, implied, and
        //    source links (#967, #911) and looks like a computed one, but its source statement is not this moment, so it is left alone:
        //    the invariant blocks new ones from now on, and humans fix the old ones by hand. It runs before step 1: until the binding gives the reading, a statement at that moment does not count as a source, and step 1 would delete this link first.
        //    Only computed rows are touched (from_statement_id or
        //    implied, the same guard as step 2): a row a human wrote that absorbed a statement also has source links, but it is not computed
        let emptied = sqlx::query(
            "UPDATE facts t
            SET invalidated_at = now()
          WHERE t.kb_id = $1 AND t.layer = 'typed' AND t.invalidated_at IS NULL
            AND t.valid_from IS NOT NULL AND t.valid_to = t.valid_from
            AND (t.from_statement_id IS NOT NULL OR t.implied)
            AND EXISTS (SELECT 1 FROM relation_types r
                         WHERE r.id = t.predicate_id AND r.temporal = 'state')
            AND EXISTS (SELECT 1 FROM facts s
                         WHERE s.valid_from = t.valid_from AND s.valid_to = t.valid_from
                           AND (s.id IN (SELECT ts.statement_id FROM typed_fact_sources ts
                                          WHERE ts.fact_id = t.id)
                             OR s.id IN (SELECT i.statement_id FROM implied_fact_sources i
                                          WHERE i.fact_id = t.id)))",
        )
        .persistent(false)
        .bind(kb_id)
        .execute(&mut **tx)
        .await?
        .rows_affected();

        // 1. Delete sources that no longer hold: the statement is dead, the row is dead, the signature no longer binds, the attribute or direction changed, or the statement now carries a mood
        sqlx::query(&source_cleanup_sql(false))
            .persistent(false)
            .bind(kb_id)
            .execute(&mut **tx)
            .await?;

        implied_source_cleanup(tx, kb_id).await?;

        // 2. Void typed rows whose sources are all gone: only computed rows are touched (those with from_statement_id, or rule-derived); human-written rows are left alone
        let retired = sqlx::query(
            "UPDATE facts t
            SET invalidated_at = now()
          WHERE t.kb_id = $1 AND t.layer = 'typed' AND t.invalidated_at IS NULL
            AND (t.from_statement_id IS NOT NULL OR t.implied)
            AND NOT EXISTS (SELECT 1 FROM typed_fact_sources src WHERE src.fact_id = t.id)
            AND NOT EXISTS (SELECT 1 FROM implied_fact_sources i WHERE i.fact_id = t.id)
            -- A row an edge set holds is the source's, whatever a statement did to it since (RC-055)
            AND NOT EXISTS (SELECT 1 FROM edge_set_members held WHERE held.fact_id = t.id)",
        )
        .persistent(false)
        .bind(kb_id)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        retired + emptied
    } else {
        0
    };

    // 3. (statement, binding) pairs that should exist but do not: the statement is alive, the signature is bound, no mood, and no live row yet has it as a source
    //    with the same predicate. reverse only makes sense for a relation between two things (a literal cannot be a subject)
    sqlx::query(&format!(
        "DECLARE utopia_due NO SCROLL CURSOR FOR {}",
        due_sql()
    ))
    .persistent(false)
    .bind(kb_id)
    .execute(&mut **tx)
    .await?;
    let mut due = CandidateRows::<Due>::new(vec!["FETCH FORWARD 256 FROM utopia_due"]);

    let (mut added, mut merged) = (0u64, 0u64);
    // Bound values that cannot be read under their datatype: (statement, attribute, the original word), recorded as discarded rows at the end
    let mut unreadable = UnreadableRows::default();
    // Whether this run stopped at its limit with statements still due
    let mut more = false;
    while let Some(d) = due.next(tx).await? {
        // Counted in rows written, not statements read: a statement that writes nothing (an unreadable value, a moment
        // with no reading) is due again on every run, and a limit on those would stop each run at the same place
        if added + merged >= written_per_run {
            more = true;
            break;
        }
        let reverse = d.direction == "reverse";
        // A moment statement under a state attribute is read as the binding says (#966, 0053 revision 2026-10-22): a start is written as from that moment
        // on, an end as up to that moment (through the `insert_fact_on` "ended on some day" path, closing the open span),
        // and if neither or nothing is said, the attribute is read as the span named by that date, and a relation writes nothing (see `span_of`)
        let Some(validity) = span_of(
            d.kind == "attribute",
            d.temporal.as_deref() == Some("state"),
            d.marks.as_deref(),
            d.valid_from,
            d.valid_from_precision.as_deref(),
            d.valid_from_grade.as_deref(),
            d.valid_to,
            d.valid_to_precision.as_deref(),
            d.attested_from,
        ) else {
            continue;
        };
        // A text attribute bound to a statement whose object is an entity: the object's name is the value (0044 revision 2026-10-22)
        let named_value = (d.kind == "attribute")
            .then(|| {
                d.object_name
                    .as_deref()
                    .map(|n| serde_json::json!({ "value": n }))
            })
            .flatten();
        let object_value = named_value.as_ref().or(d.object_value.as_ref());
        let object_id = if d.kind == "attribute" {
            None
        } else {
            d.object_id
        };
        let (fact, new) = match (reverse, object_id, object_value) {
            (true, Some(object), _) => {
                insert_fact_on(
                    tx,
                    kb_id,
                    object,
                    Some(d.property),
                    FactObject::Entity(d.subject_id),
                    validity,
                    d.confidence,
                )
                .await?
            }
            (false, Some(object), _) => {
                insert_fact_on(
                    tx,
                    kb_id,
                    d.subject_id,
                    Some(d.property),
                    FactObject::Entity(object),
                    validity,
                    d.confidence,
                )
                .await?
            }
            (false, None, Some(value)) => {
                // A value that cannot be read as the attribute's datatype: the statement stays in the open graph and this pair is not written — but a row must be recorded
                // (`attr_datatype`); before, nothing was said, and a number missing from the graph went unexplained
                let Some(value) = attribute_value(value, d.datatype.as_deref(), d.unit.as_deref())
                else {
                    unreadable.push(tx, d.statement, d.property, value).await?;
                    continue;
                };
                insert_fact_on(
                    tx,
                    kb_id,
                    d.subject_id,
                    Some(d.property),
                    FactObject::Value(&value),
                    validity,
                    d.confidence,
                )
                .await?
            }
            _ => continue,
        };
        written.push(fact);
        if new {
            added += 1;
            sqlx::query("UPDATE facts SET from_statement_id = $2 WHERE id = $1 AND from_statement_id IS NULL")
                .bind(fact)
                .bind(d.statement)
                .execute(&mut **tx)
                .await?;
            // A new row replaces a bare row (time refinement, on the supersedes chain): the replaced row's sources move along with it,
            // so this round converges, instead of waiting for the next round to delete the old sources as "no longer holding" and re-add them
            sqlx::query(
                "INSERT INTO typed_fact_sources (fact_id, statement_id)
                 SELECT $1, src.statement_id
                   FROM facts n JOIN typed_fact_sources src ON src.fact_id = n.supersedes
                  WHERE n.id = $1
                 ON CONFLICT DO NOTHING",
            )
            .bind(fact)
            .execute(&mut **tx)
            .await?;
            sqlx::query(
                "DELETE FROM typed_fact_sources src
                  USING facts n
                  WHERE n.id = $1 AND src.fact_id = n.supersedes",
            )
            .bind(fact)
            .execute(&mut **tx)
            .await?;
        } else {
            merged += 1;
        }
        sqlx::query(
            "INSERT INTO typed_fact_sources (fact_id, statement_id) VALUES ($1, $2)
             ON CONFLICT DO NOTHING",
        )
        .bind(fact)
        .bind(d.statement)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query("CLOSE utopia_due").execute(&mut **tx).await?;
    // 3a. Computed implied rows from approved rules (piece 5 of decision 3 of 0044). Readings only check the cache: this round does not compute those missing from the cache;
    //     they are computed after `read_phrases` fills it in. Phrase rules trigger on statements, category-word rules trigger on entities
    let implied = imply_in_tx(tx, kb_id, &mut written, &mut unreadable).await?;
    unreadable.replace_drops(tx, kb_id).await?;
    // Evidence and role words of the rows written this run (newly created, merged, implied) are copied here, after 3a, so they commit and are reconciled
    // together with the rows (0070 decision 4). Every other live row of the base whose statements were marked gets what it lacks after commit, a batch per
    // transaction ([`copy_provenance`], RC-019, RC-045): that part used to run here for the whole base and held this transaction, and its row locks, for an hour.
    copy_written(tx, &written).await?;
    // 3b. Witnesses follow the source statement (0064 decisions 3, 5): typed rows have no provenance of their own. The write entry used by materialization and implied-row
    //     computation fills in the current moment when a statement has no witness (the default for facts written by humans); here it is switched back to the statement's.
    //     Runs after 3a: rule-derived rows are written this way too.
    //     Existing rows whose witness moved, together with newly written rows, are reconciled after commit: the witness is the moment the timeline uses for ordering.
    //     A marked run syncs the rows that follow the reached statements and the rows it wrote or reached; a run for the rest of
    //     a stopped run the rows it wrote; the full run every row of the base (RC-058)
    match run {
        Run::Whole => written.extend(sync_typed_attestation(&mut **tx, kb_id, None).await?),
        Run::Marked => {
            written.extend(
                sync_typed_attestation_following(&mut **tx, kb_id, &reach.statements).await?,
            );
            let rows: Vec<Uuid> = written.iter().chain(&reach.rows).copied().collect();
            if !rows.is_empty() {
                written.extend(sync_typed_attestation(&mut **tx, kb_id, Some(&rows)).await?);
            }
        }
        Run::Rest => {
            if !written.is_empty() {
                let rows = written.clone();
                written.extend(sync_typed_attestation(&mut **tx, kb_id, Some(&rows)).await?);
            }
        }
    }
    if run == Run::Whole {
        marked::record_full_run(tx, kb_id).await?;
    }
    marked::forget_marks(tx, kb_id, &reach.read).await?;
    if reach.more {
        // The run read its share of a long backlog of marks; the next takes the rest (RC-058)
        crate::jobs::enqueue_unless_queued_tx(
            tx,
            crate::phrase_bindings::MATERIALIZE_KIND,
            serde_json::json!({ "kb_id": kb_id }),
        )
        .await?;
    }
    if more {
        // Queued last: enqueuing takes the lock that a person's decision on this base waits on, and everything above
        // can take minutes. Committed with the rows, so a stopped run always has its successor
        tracing::info!(%kb_id, written = added + merged, "typed recompute stopped at its limit, the next run is queued");
        crate::jobs::enqueue_unless_queued_tx(
            tx,
            crate::phrase_bindings::MATERIALIZE_KIND,
            serde_json::json!({ "kb_id": kb_id, REST_ONLY: true }),
        )
        .await?;
    }
    Ok((
        Outcome {
            retired,
            added,
            merged,
            implied,
            corrected: 0,
            conflicts: 0,
            provenance: ProvenanceCopy::Done,
        },
        written,
    ))
}

/// Step 1b of a recompute: deletes the sources of implied rows that no longer hold, and returns the implied rows that lost one. Sources of implied rows: the rule no longer approves them, the statement that triggered them died or changed its signature, or the entity is gone or changed its category word;
/// same rule as step 1, only the source table is different (implied_fact_sources). It reads the base's rules, not its rows, so a marked run runs it whole (RC-058)
async fn implied_source_cleanup(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kb_id: Uuid,
) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(&format!(
        "DELETE FROM implied_fact_sources i
          USING implication_rules r
          WHERE i.rule_id = r.id AND r.kb_id = $1
            AND (r.status <> 'approved'
                 OR (i.statement_id IS NOT NULL AND NOT EXISTS (
                        SELECT 1 FROM facts s
                          JOIN entities se ON se.id = s.subject_id
                     LEFT JOIN entities oe ON oe.id = s.object_id
                         WHERE s.id = i.statement_id AND s.layer = 'open' AND s.invalidated_at IS NULL
                           AND r.trigger = 'phrase' AND {RULE_MATCH}))
                 OR (i.entity_id IS NOT NULL AND NOT EXISTS (
                        SELECT 1 FROM entities e
                         WHERE e.id = i.entity_id AND e.merged_into IS NULL
                           AND r.trigger = 'kind_word' AND {KIND} = r.phrase)))
         RETURNING i.fact_id",
        RULE_MATCH = crate::implication_rules::RULE_MATCH,
        KIND = kind_word_sql("e.specific_type"),
    ))
    .persistent(false)
    .bind(kb_id)
    .fetch_all(&mut **tx)
    .await?)
}

/// How many live typed rows one batch of [`copy_provenance`] covers, in the walk and after it
/// (RC-045).
const PROVENANCE_BATCH: i64 = 2_000;

/// How many of the base's marks one copy batch looks at, oldest first after the run's cleanup cursor,
/// for marks whose statement nothing follows (RC-045).
const MARK_CLEANUP_WINDOW: i64 = 10_000;

/// The statements of [`forget_marks_without_followers`]: the first reads the base's `window` oldest
/// marks after the cursor `$3`, each with whether nothing follows its fact; the second deletes those
/// by primary key.
/// Each follower check is a sublink with `OFFSET 0`, which the planner does not pull up into an
/// anti-join (it drops a constant `LIMIT 1` from an `EXISTS` and pulls that up): it stays one key
/// lookup per mark on `typed_fact_sources_statement_idx` / `implied_fact_sources_statement_idx`.
/// Deleting by `seq` keeps the delete on `provenance_marks_pkey`; a `DELETE … USING` the picked
/// rows could be planned as a join that reads every mark of the base.
pub(crate) const FORGET_MARKS_PICK_SQL: &str = "SELECT o.seq, o.statement_id, o.copied_to IS NULL,
            NOT EXISTS (SELECT 1 FROM typed_fact_sources s
                         WHERE s.statement_id = o.statement_id OFFSET 0)
        AND NOT EXISTS (SELECT 1 FROM implied_fact_sources s
                         WHERE s.statement_id = o.statement_id OFFSET 0)
       FROM (SELECT seq, statement_id, copied_to FROM provenance_marks
              WHERE kb_id = $1 AND seq > $3 ORDER BY kb_id, seq LIMIT $2) o";

/// See [`FORGET_MARKS_PICK_SQL`].
pub(crate) const FORGET_MARKS_DELETE_SQL: &str =
    "DELETE FROM provenance_marks WHERE kb_id = $1 AND seq = ANY($2)";

/// Deletes, among the base's `window` oldest marks after `cleaned_to`, those whose fact nothing
/// follows (no
/// `typed_fact_sources` or `implied_fact_sources` row names it): they would be read and deleted
/// without copying anything. Nothing is lost: the evidence or role word behind such a mark is
/// committed, and a follower added later marks the fact through the link triggers, after which the
/// copy reads all of the fact's evidence. Looks at `window` marks at most, so a batch stays short
/// however many marks the base holds (RC-045). Runs in every copy batch once the base's walk is done.
///
/// `cleaned_to` is the copy run's cleanup cursor: it moves to the highest `seq` looked at, so the
/// next batch of the run does not check again the followed marks that wait for the copy. A new run
/// starts at 0. A mark that commits later with a lower `seq`, or loses its follower after it was
/// looked at, is left to the copy, which consumes it.
pub(crate) async fn forget_marks_without_followers(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kb_id: Uuid,
    cleaned_to: &mut i64,
    window: i64,
) -> AppResult<u64> {
    let looked: Vec<LookedAtMark> = sqlx::query_as(FORGET_MARKS_PICK_SQL)
        .persistent(false)
        .bind(kb_id)
        .bind(window)
        .bind(*cleaned_to)
        .fetch_all(&mut **tx)
        .await?;
    let Some(last) = looked.iter().map(|&(seq, ..)| seq).max() else {
        return Ok(0);
    };
    *cleaned_to = last;
    let seqs: Vec<i64> = looked
        .iter()
        .filter(|&&(.., unfollowed)| unfollowed)
        .map(|&(seq, ..)| seq)
        .collect();
    delete_marks(tx, kb_id, &seqs).await
}

/// One row of [`FORGET_MARKS_PICK_SQL`]: the mark's `seq`, its statement, whether the copy has not begun it
/// (`copied_to` is null), and whether nothing follows its fact.
type LookedAtMark = (i64, Uuid, bool, bool);

/// Deletes the given marks of the base by primary key ([`FORGET_MARKS_DELETE_SQL`]).
async fn delete_marks(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kb_id: Uuid,
    seqs: &[i64],
) -> AppResult<u64> {
    if seqs.is_empty() {
        return Ok(0);
    }
    Ok(sqlx::query(FORGET_MARKS_DELETE_SQL)
        .persistent(false)
        .bind(kb_id)
        .bind(seqs)
        .execute(&mut **tx)
        .await?
        .rows_affected())
}

/// The most statements one [`MarkSweep`] remembers, so its memory stays bounded (about 50 MB). A statement past it
/// keeps its marks, and is copied as often as it is marked.
const SWEEP_REMEMBERS: usize = 1_000_000;

/// The pass over a base's marks before a run copies (RC-077): it deletes the marks whose fact nothing follows, and of
/// the marks that name the same statement it keeps the first. The copy reads all of a statement's evidence whenever it
/// takes one of its marks, so a statement marked thousands of times was read thousands of times for nothing.
#[derive(Default)]
pub(crate) struct MarkSweep {
    /// The highest `seq` looked at
    pub(crate) swept_to: i64,
    /// The mark kept for each statement met so far
    kept: std::collections::HashMap<Uuid, i64>,
    pub(crate) looked: u64,
    pub(crate) deleted: u64,
}

/// Sweeps the base's `window` oldest marks after `sweep.swept_to` in the caller's transaction, which holds the base's
/// `typed_materialize` lock and the base row. Returns whether marks are left after them.
///
/// Deleting a second mark of a statement loses nothing: the evidence behind it is committed, or the mark would not be
/// visible, and the kept mark's copy, which starts later, reads all of the statement's evidence. That needs the kept
/// mark to be there still. Between two windows the lock is free and another run may have taken it, so each kept mark is
/// read again here; only a copy deletes marks, and it holds the lock. A mark the copy has begun (`copied_to`) is
/// neither kept for others nor deleted: its first rows were copied before the later evidence came.
pub(crate) async fn sweep_marks(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kb_id: Uuid,
    sweep: &mut MarkSweep,
    window: i64,
) -> AppResult<bool> {
    let looked: Vec<LookedAtMark> = sqlx::query_as(FORGET_MARKS_PICK_SQL)
        .persistent(false)
        .bind(kb_id)
        .bind(window)
        .bind(sweep.swept_to)
        .fetch_all(&mut **tx)
        .await?;
    let earlier: Vec<i64> = looked
        .iter()
        .filter(|(.., unfollowed)| !unfollowed)
        .filter_map(|(_, statement, ..)| sweep.kept.get(statement).copied())
        .collect();
    let there: std::collections::HashSet<i64> = if earlier.is_empty() {
        Default::default()
    } else {
        sqlx::query_scalar(
            "SELECT seq FROM provenance_marks
              WHERE kb_id = $1 AND seq = ANY($2) AND copied_to IS NULL",
        )
        .persistent(false)
        .bind(kb_id)
        .bind(&earlier)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .collect()
    };
    let before = sweep.swept_to;
    let mut seqs = Vec::new();
    for &(seq, statement, not_begun, unfollowed) in &looked {
        sweep.swept_to = sweep.swept_to.max(seq);
        if unfollowed {
            seqs.push(seq);
            continue;
        }
        if !not_begun {
            continue;
        }
        match sweep.kept.get(&statement) {
            // Kept in this window, or in an earlier one and still there
            Some(kept) if *kept > before || there.contains(kept) => seqs.push(seq),
            Some(_) => {
                sweep.kept.insert(statement, seq);
            }
            None if sweep.kept.len() < SWEEP_REMEMBERS => {
                sweep.kept.insert(statement, seq);
            }
            None => {}
        }
    }
    sweep.looked += looked.len() as u64;
    sweep.deleted += delete_marks(tx, kb_id, &seqs).await?;
    Ok(looked.len() as i64 == window)
}

/// Copies the evidence and role words onto the rows this run wrote, inside the recompute's
/// transaction, a batch at a time, so a new or merged row is never visible or reconciled without
/// them.
async fn copy_written(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    written: &[Uuid],
) -> AppResult<u64> {
    let mut rows = written.to_vec();
    rows.sort_unstable();
    rows.dedup();
    let mut copied = 0;
    for batch in rows.chunks(PROVENANCE_BATCH as usize) {
        copied += copy_batch(tx, batch).await?;
    }
    Ok(copied)
}

/// Copies onto the live typed rows of the base the evidence and role words of their source
/// statements that they do not have yet (0070 decision 4), after the recompute committed, **one
/// transaction per batch** (RC-019), reading only the rows that follow statements marked since the
/// last copy (RC-045).
///
/// Inside the recompute's transaction (RC-015) the copy held that transaction open for an hour on
/// `re-cinq/lore-security`, and with it the key-share locks its inserts take on every typed row,
/// chunk and document they point at: every `FOR UPDATE` on one of those rows (closing a statement,
/// re-pushing a document) waited for the whole run, the pool filled up and the queue stopped
/// (2026-12-01, twice). A batch now commits on its own, so a lock is held for one batch.
///
/// A batch reads the oldest marks of the base (`provenance_marks`, migration 9026: a fact gained an
/// evidence row or a role word, a typed row gained a source, or a typed row came back to life),
/// copies onto at most `batch` live typed rows that follow those statements, and deletes exactly
/// the marks whose rows it has all copied ([`copy_step`]). Walking every typed row
/// took 4–10 hours on that base (2026-12-09) when few statements had changed. Until the base has
/// had one full walk since the marks exist ([`walk_batch`]), the batches walk the base instead,
/// from where the last committed batch stopped.
///
/// Each batch first tries the base's `typed_materialize` lock, before it touches a row, so no
/// recompute runs during a batch. When another run holds the base, the copy stops at once and
/// returns `None`, giving its connection back instead of waiting with it (0051): the marks it did
/// not read stay, and a walk resumes where it stopped, so a stopped copy is run again until one
/// finds no mark left and returns the number copied. A copied row stays copied, and the next run
/// skips what is there.
///
/// A job copies for at most [`PROVENANCE_BUDGET`] and stops after the batch it is in
/// ([`ProvenanceCopy::More`]). A copy-only continuation looks before every batch whether a full
/// recompute of the base is queued, and stops for it ([`ProvenanceCopy::Yielded`]); the copy right
/// after a recompute copies its whole budget first, and then stops for a queued recompute. Between two batches the base's lock is
/// free for milliseconds only, and a queued recompute tries it every ten seconds, so without both a
/// long walk shut the base's recompute out for hours (RC-045).
#[cfg(test)]
pub(crate) async fn copy_provenance(
    pool: &PgPool,
    kb_id: Uuid,
    batch: i64,
) -> AppResult<Option<u64>> {
    copy_provenance_between(pool, kb_id, batch, || async { Ok(()) }).await
}

/// [`copy_provenance`] without a time budget, calling `between` after every committed batch (tests
/// look at the locks there). `None` when it stopped for another run.
#[cfg(test)]
pub(crate) async fn copy_provenance_between<F, Fut>(
    pool: &PgPool,
    kb_id: Uuid,
    batch: i64,
    between: F,
) -> AppResult<Option<u64>>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = AppResult<()>>,
{
    Ok(
        match copy_provenance_within(pool, kb_id, batch, None, CopyRun::Continuation, between)
            .await?
        {
            CopyEnd::Finished(copied) => Some(copied),
            CopyEnd::Busy | CopyEnd::OutOfTime(_) | CopyEnd::Yielded(_) => None,
        },
    )
}

/// How [`copy_provenance_within`] stopped; the numbers are the evidence and role-word rows copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CopyEnd {
    /// Nothing left to copy
    Finished(u64),
    /// Another run held the base
    Busy,
    /// The budget was used after a committed batch, with more left
    OutOfTime(u64),
    /// A full recompute of the base is queued
    Yielded(u64),
}

/// Whether a full recompute of the base is queued (a copy-only continuation does not count), so a
/// running copy hands the base to it.
async fn recompute_waits(pool: &PgPool, kb_id: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM jobs
                         WHERE kind = $1 AND status = 'queued' AND payload->>'kb_id' = $2
                           AND NOT payload ? $3)",
    )
    .persistent(false)
    .bind(crate::phrase_bindings::MATERIALIZE_KIND)
    .bind(kb_id.to_string())
    .bind(PROVENANCE_ONLY)
    .fetch_one(pool)
    .await?)
}

/// How [`sweep_before_copy`] stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SweepEnd {
    /// Every mark was looked at, or the base is gone
    Swept,
    /// The base has not finished its walk, which consumes no mark
    Walking,
    /// Another run held the base
    Busy,
    /// A full recompute of the base is queued
    Yielded,
    /// The sweep used its time, with marks left to look at
    OutOfTime,
}

/// Sweeps the base's marks, `window` at a time and each window in its own transaction, before a run copies (RC-077).
/// The locks are those of a copy batch, in the same order: the base's `typed_materialize` lock, then the base row, then
/// marks. A continuation stops before every window when a full recompute of the base is queued.
pub(crate) async fn sweep_before_copy(
    pool: &PgPool,
    kb_id: Uuid,
    window: i64,
    run: CopyRun,
    sweep: &mut MarkSweep,
    out_of_time: impl Fn() -> bool,
) -> AppResult<SweepEnd> {
    let end = loop {
        if run == CopyRun::Continuation && recompute_waits(pool, kb_id).await? {
            break SweepEnd::Yielded;
        }
        let mut tx = pool.begin().await?;
        if !try_lock_base(&mut tx, kb_id).await? {
            tx.rollback().await?;
            break SweepEnd::Busy;
        }
        let walked: Option<bool> = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM typed_provenance_walks w
                             WHERE w.kb_id = b.id AND w.completed_at IS NOT NULL)
               FROM knowledge_bases b WHERE b.id = $1 FOR KEY SHARE OF b",
        )
        .persistent(false)
        .bind(kb_id)
        .fetch_optional(&mut *tx)
        .await?;
        if walked != Some(true) {
            tx.rollback().await?;
            break if walked.is_none() {
                SweepEnd::Swept
            } else {
                SweepEnd::Walking
            };
        }
        let more = sweep_marks(&mut tx, kb_id, sweep, window).await?;
        tx.commit().await?;
        if !more {
            break SweepEnd::Swept;
        }
        if out_of_time() {
            break SweepEnd::OutOfTime;
        }
    };
    if sweep.deleted > 0 {
        tracing::info!(%kb_id, looked = sweep.looked, deleted = sweep.deleted, ?end, "provenance marks swept");
    }
    Ok(end)
}

/// Tries the base's `typed_materialize` lock for the transaction, without waiting.
async fn try_lock_base(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kb_id: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT pg_try_advisory_xact_lock(hashtext('typed_materialize'), hashtext($1))",
    )
    .bind(kb_id.to_string())
    .fetch_one(&mut **tx)
    .await?)
}

/// The copy loop: first the sweep of the marks ([`sweep_before_copy`]), for at most half of `budget`, then
/// a batch per transaction until nothing is left, another run holds the base, or
/// `budget` is used (checked after every committed batch). A continuation also stops before every
/// batch when a full recompute of the base is queued; the copy after a recompute looks only once
/// its budget is used, and then stops for a queued recompute rather than for a continuation.
/// `between` runs after every committed batch.
pub(crate) async fn copy_provenance_within<F, Fut>(
    pool: &PgPool,
    kb_id: Uuid,
    batch: i64,
    budget: Option<std::time::Duration>,
    run: CopyRun,
    mut between: F,
) -> AppResult<CopyEnd>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = AppResult<()>>,
{
    let started = std::time::Instant::now();
    let mut copied = 0;
    let out_of_time = || budget.is_some_and(|budget| started.elapsed() >= budget);
    // The run's cleanup cursor, shared by its batches (see `forget_marks_without_followers`). The sweep moves it on, so
    // the batches look only at marks the sweep has not seen
    let mut cleaned_to = 0;
    let mut swept = false;
    loop {
        // While the base walks there is nothing to sweep: asked again before every batch, so the sweep also runs when
        // the walk ends within this run
        if !swept {
            let since = std::time::Instant::now();
            let half_used = || budget.is_some_and(|budget| since.elapsed() * 2 >= budget);
            let mut sweep = MarkSweep::default();
            let window = MARK_CLEANUP_WINDOW;
            match sweep_before_copy(pool, kb_id, window, run, &mut sweep, half_used).await? {
                SweepEnd::Swept | SweepEnd::OutOfTime => {
                    swept = true;
                    cleaned_to = sweep.swept_to;
                }
                SweepEnd::Walking => {}
                SweepEnd::Busy => return Ok(CopyEnd::Busy),
                SweepEnd::Yielded => return Ok(CopyEnd::Yielded(copied)),
            }
        }
        if run == CopyRun::Continuation && recompute_waits(pool, kb_id).await? {
            return Ok(CopyEnd::Yielded(copied));
        }
        let mut tx = pool.begin().await?;
        if !try_lock_base(&mut tx, kb_id).await? {
            tx.rollback().await?;
            return Ok(CopyEnd::Busy);
        }
        let step = copy_step(&mut tx, kb_id, batch, &mut cleaned_to, || async { Ok(()) }).await?;
        tx.commit().await?;
        let Some(n) = step else {
            return Ok(CopyEnd::Finished(copied));
        };
        copied += n;
        between().await?;
        if out_of_time() {
            // A queued recompute copies after itself: no continuation needed
            if recompute_waits(pool, kb_id).await? {
                return Ok(CopyEnd::Yielded(copied));
            }
            return Ok(CopyEnd::OutOfTime(copied));
        }
    }
}

/// One batch of [`copy_provenance`] in the caller's transaction, which holds the base's
/// `typed_materialize` lock: a batch of the full walk while the base has not finished one, else
/// at most `batch` typed rows that follow the oldest marks. `None` when there is nothing left to
/// copy. `cleaned_to` is the run's cleanup cursor. `before_consume` runs after the batch copied and before it deletes or advances the marks
/// it worked on (a test commits a mark there).
///
/// The batch takes the oldest marks, in order, as long as the rows that follow their statements
/// stay within `batch`, so a lock is held for at most `batch` rows (RC-019), and deletes exactly
/// those marks. When the oldest mark alone has more rows than that, the batch copies the next
/// `batch` of them by id after its `copied_to`, and advances `copied_to` instead; the batch that
/// finds fewer than `batch` left deletes the mark. A mark is only deleted once every row that
/// follows its statement was copied.
pub(crate) async fn copy_step<F, Fut>(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kb_id: Uuid,
    batch: i64,
    cleaned_to: &mut i64,
    before_consume: F,
) -> AppResult<Option<u64>>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = AppResult<()>>,
{
    copy_step_paused(
        tx,
        kb_id,
        batch,
        cleaned_to,
        || async { Ok(()) },
        before_consume,
    )
    .await
}

/// [`copy_step`], calling `after_cleanup` once the batch holds the base row and its cleanup ran (a
/// test deletes the base there).
pub(crate) async fn copy_step_paused<G, GFut, F, Fut>(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kb_id: Uuid,
    batch: i64,
    cleaned_to: &mut i64,
    after_cleanup: G,
    before_consume: F,
) -> AppResult<Option<u64>>
where
    G: FnOnce() -> GFut,
    GFut: std::future::Future<Output = AppResult<()>>,
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = AppResult<()>>,
{
    // The base row first, before any mark: a base's delete holds its row and then waits for its
    // marks (the forget trigger), so a batch that locked marks first and then asked for the base
    // row or one of its facts would deadlock with it. Holding the row, the batch either runs
    // before the delete or, once the delete committed, finds no row and ends without writing.
    let base: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM knowledge_bases WHERE id = $1 FOR KEY SHARE")
            .persistent(false)
            .bind(kb_id)
            .fetch_optional(&mut **tx)
            .await?;
    if base.is_none() {
        return Ok(None);
    }
    match walk_batch(tx, kb_id, batch).await? {
        Walk::Batch(copied) => return Ok(Some(copied)),
        Walk::BaseGone => return Ok(None),
        Walk::Finished => {}
    }
    // Only once the walk is done: a walk batch consumes no mark, so a cleanup there would look at
    // the same oldest marks in every batch
    forget_marks_without_followers(tx, kb_id, cleaned_to, MARK_CLEANUP_WINDOW).await?;
    after_cleanup().await?;
    let marks: Vec<(i64, Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT seq, statement_id, copied_to FROM provenance_marks
          WHERE kb_id = $1 ORDER BY kb_id, seq LIMIT $2",
    )
    .persistent(false)
    .bind(kb_id)
    .bind(batch)
    .fetch_all(&mut **tx)
    .await?;
    let Some(&(first_seq, first_statement, first_copied_to)) = marks.first() else {
        return Ok(None);
    };
    let mut statements: Vec<Uuid> = marks.iter().map(|(_, s, _)| *s).collect();
    statements.sort_unstable();
    statements.dedup();
    // Both lookups go by the statement: `typed_fact_sources_statement_idx` (0068) and
    // `implied_fact_sources_statement_idx` (0073)
    let counts: std::collections::HashMap<Uuid, i64> = sqlx::query_as(
        "SELECT statement_id, count(*) FROM (
             SELECT statement_id, fact_id FROM typed_fact_sources WHERE statement_id = ANY($1)
             UNION
             SELECT statement_id, fact_id FROM implied_fact_sources WHERE statement_id = ANY($1)) s
          GROUP BY statement_id",
    )
    .persistent(false)
    .bind(&statements)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .collect();
    let rows_of = |statement: &Uuid| counts.get(statement).copied().unwrap_or(0);

    if rows_of(&first_statement) > batch {
        let rows: Vec<Uuid> = sqlx::query_scalar(
            "SELECT fact_id FROM (
                 SELECT fact_id FROM typed_fact_sources WHERE statement_id = $1
                 UNION
                 SELECT fact_id FROM implied_fact_sources WHERE statement_id = $1) s
              WHERE fact_id > $2 ORDER BY fact_id LIMIT $3",
        )
        .persistent(false)
        .bind(first_statement)
        .bind(first_copied_to.unwrap_or_else(Uuid::nil))
        .bind(batch)
        .fetch_all(&mut **tx)
        .await?;
        let copied = copy_batch(tx, &rows).await?;
        before_consume().await?;
        match rows.last() {
            Some(&last) if rows.len() as i64 == batch => {
                sqlx::query(
                    "UPDATE provenance_marks SET copied_to = $3 WHERE kb_id = $1 AND seq = $2",
                )
                .persistent(false)
                .bind(kb_id)
                .bind(first_seq)
                .bind(last)
                .execute(&mut **tx)
                .await?;
            }
            _ => {
                sqlx::query("DELETE FROM provenance_marks WHERE kb_id = $1 AND seq = $2")
                    .persistent(false)
                    .bind(kb_id)
                    .bind(first_seq)
                    .execute(&mut **tx)
                    .await?;
            }
        }
        return Ok(Some(copied));
    }

    // The oldest marks whose statements' rows fit in one batch; a statement marked twice counts once
    let (mut seqs, mut taken) = (Vec::new(), Vec::new());
    let mut total = 0;
    for (seq, statement, _) in &marks {
        if !taken.contains(statement) {
            if total + rows_of(statement) > batch {
                break;
            }
            total += rows_of(statement);
            taken.push(*statement);
        }
        seqs.push(*seq);
    }
    let mut rows: Vec<Uuid> = sqlx::query_scalar(
        "SELECT fact_id FROM typed_fact_sources WHERE statement_id = ANY($1)
         UNION
         SELECT fact_id FROM implied_fact_sources WHERE statement_id = ANY($1)",
    )
    .persistent(false)
    .bind(&taken)
    .fetch_all(&mut **tx)
    .await?;
    rows.sort_unstable();
    let copied = copy_batch(tx, &rows).await?;
    before_consume().await?;
    // Exactly the marks this batch read. Sequence values are not handed out in commit order: a mark
    // with a lower `seq` than one read here may commit after this batch's copy read the evidence,
    // so `seq <= max` would delete a mark whose evidence was not copied.
    sqlx::query("DELETE FROM provenance_marks WHERE kb_id = $1 AND seq = ANY($2)")
        .persistent(false)
        .bind(kb_id)
        .bind(&seqs)
        .execute(&mut **tx)
        .await?;
    Ok(Some(copied))
}

/// What one call of [`walk_batch`] did.
enum Walk {
    /// A batch of the walk ran (0 rows for the batch that recorded the walk as finished)
    Batch(u64),
    /// The base has finished its walk: the marks take over
    Finished,
    /// The base no longer exists: nothing to copy, and nothing written
    BaseGone,
}

/// One batch of the base's full walk, while the base has not finished one since the marks exist
/// (RC-045): the next `batch` live typed rows by id after where the last committed batch stopped.
/// [`Walk::Finished`] once the walk is finished, so the marks take over, and [`Walk::BaseGone`]
/// without writing anything when the base no longer exists.
///
/// A base starts its walk with its first copy. Marks written before or during the walk stay: the
/// copy reads them once the walk is finished, as any other marks, a batch per transaction (rows a
/// batch walked past can still gain evidence, and that marks their statements). The batch that
/// finds no row left records that the walk is finished.
async fn walk_batch(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kb_id: Uuid,
    batch: i64,
) -> AppResult<Walk> {
    let walk: Option<(Uuid, bool)> = sqlx::query_as(
        "SELECT walked_to, completed_at IS NOT NULL FROM typed_provenance_walks WHERE kb_id = $1",
    )
    .persistent(false)
    .bind(kb_id)
    .fetch_optional(&mut **tx)
    .await?;
    let after = match walk {
        Some((_, true)) => return Ok(Walk::Finished),
        Some((walked_to, false)) => walked_to,
        None => {
            // Only for a base that exists, holding its row until this batch commits, so a base deleted
            // meanwhile (between two batches, or before a queued job started) gets no walk again
            let started = sqlx::query(
                "INSERT INTO typed_provenance_walks (kb_id, walked_to)
                 SELECT id, $2 FROM knowledge_bases WHERE id = $1 FOR KEY SHARE",
            )
            .persistent(false)
            .bind(kb_id)
            .bind(Uuid::nil())
            .execute(&mut **tx)
            .await?
            .rows_affected();
            if started == 0 {
                return Ok(Walk::BaseGone);
            }
            Uuid::nil()
        }
    };
    let rows: Vec<Uuid> = sqlx::query_scalar(
        // Keyed as `(kb_id, id)` so the scan stays on `facts_kb_id_key`: written as `id > $2`
        // Postgres walked `facts_pkey` through every other base's rows first (over a minute
        // for one batch of a late base on our cluster; this way 0.2 s).
        "SELECT id FROM facts
          WHERE kb_id = $1 AND layer = 'typed' AND invalidated_at IS NULL
            AND (kb_id, id) > ($1, $2)
          ORDER BY kb_id, id LIMIT $3",
    )
    .persistent(false)
    .bind(kb_id)
    .bind(after)
    .bind(batch)
    .fetch_all(&mut **tx)
    .await?;
    let Some(&last) = rows.last() else {
        sqlx::query("UPDATE typed_provenance_walks SET completed_at = now() WHERE kb_id = $1")
            .persistent(false)
            .bind(kb_id)
            .execute(&mut **tx)
            .await?;
        return Ok(Walk::Batch(0));
    };
    let copied = copy_batch(tx, &rows).await?;
    sqlx::query("UPDATE typed_provenance_walks SET walked_to = $2 WHERE kb_id = $1")
        .persistent(false)
        .bind(kb_id)
        .bind(last)
        .execute(&mut **tx)
        .await?;
    Ok(Walk::Batch(copied))
}

/// One batch of [`copy_provenance`]: the given typed rows, each checked again to be live, and
/// every lookup bound to their keys.
async fn copy_batch(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    rows: &[Uuid],
) -> AppResult<u64> {
    // The copy's own writes: a typed row nothing follows gets no mark for them (migration 9028).
    // Only the copy may skip that mark: it runs under the base's `typed_materialize` lock, so a
    // follower created meanwhile is worked off by a later batch, which reads these rows
    set_provenance_copy(tx, true).await?;
    // On an error the transaction is aborted and rolls back, which discards the flag; resetting it
    // there would fail too and hide the error
    let copied = copy_batch_rows(tx, rows).await?;
    set_provenance_copy(tx, false).await?;
    Ok(copied)
}

/// Sets the transaction-local flag `utopia.provenance_copy` that tells the marking trigger the
/// evidence and role words being written are the copy's own (migration 9028).
async fn set_provenance_copy(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    on: bool,
) -> AppResult<()> {
    sqlx::query("SELECT set_config('utopia.provenance_copy', $1, true)")
        .persistent(false)
        .bind(if on { "on" } else { "off" })
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The copy of [`copy_batch_rows`] for evidence: `$1` are the typed rows.
const COPY_EVIDENCE_SQL: &str =
    "INSERT INTO fact_evidence (fact_id, chunk_id, quote, document_id, doc_version,
                                    proposed_predicate, quote_start, quote_end)
         SELECT src.fact_id, e.chunk_id, e.quote, e.document_id, e.doc_version,
                e.proposed_predicate, e.quote_start, e.quote_end
           FROM (SELECT fact_id, statement_id FROM typed_fact_sources WHERE fact_id = ANY($1)
                  UNION ALL
                 SELECT fact_id, statement_id FROM implied_fact_sources WHERE fact_id = ANY($1)) src
           JOIN facts t ON t.id = src.fact_id AND t.invalidated_at IS NULL
           JOIN fact_evidence e ON e.fact_id = src.statement_id
          -- one key lookup per candidate: OFFSET 0 keeps the check from becoming a join (RC-061)
          WHERE NOT EXISTS (SELECT 1 FROM fact_evidence h
                             WHERE h.fact_id = src.fact_id AND h.chunk_id = e.chunk_id OFFSET 0)
         ON CONFLICT DO NOTHING";

/// The copy of [`copy_batch_rows`] for role words: `$1` are the typed rows.
const COPY_ROLE_WORDS_SQL: &str =
    "INSERT INTO statement_qualifiers (fact_id, role, value, entity_id, chunk_id)
         SELECT src.fact_id, q.role, q.value, q.entity_id, q.chunk_id
           FROM (SELECT fact_id, statement_id FROM typed_fact_sources WHERE fact_id = ANY($1)
                  UNION ALL
                 SELECT fact_id, statement_id FROM implied_fact_sources WHERE fact_id = ANY($1)) src
           JOIN facts t ON t.id = src.fact_id AND t.invalidated_at IS NULL
           JOIN statement_qualifiers q ON q.fact_id = src.statement_id
          -- one key lookup per candidate: OFFSET 0 keeps the check from becoming a join (RC-061)
          WHERE NOT EXISTS (SELECT 1 FROM statement_qualifiers h
                             WHERE h.fact_id = src.fact_id AND h.role = q.role
                               AND h.chunk_id = q.chunk_id OFFSET 0)
         ON CONFLICT DO NOTHING";

/// Copies onto the given typed rows the evidence and role words of their sources that they lack.
///
/// Whether a typed row already holds a row is checked in the statement's snapshot by that row's
/// whole primary key, one lookup per candidate, so the copy never reads the rows a typed row
/// already holds (RC-061). `OFFSET 0` keeps the `NOT EXISTS` a subplan: as an anti join bounded by
/// the batch's rows (`h.fact_id = ANY($1)`) the planner, which expects 2,351 evidence rows per fact
/// where most have one, read every evidence row of every typed row in the batch. A typed row that
/// had gathered 356,000 evidence rows from former sources made one batch of 2,000 take 126 s
/// instead of 0.5 s, and a recompute on `re-cinq/lore-security` spent 15 and 21 minutes on one
/// copy (2026-12-11). The check stays ahead of `ON CONFLICT`: a key check at the insert sees a row
/// that a concurrent purge has just deleted with its chunk as gone, and the insert would then fail
/// on the chunk's foreign key and roll the batch back.
async fn copy_batch_rows(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    rows: &[Uuid],
) -> AppResult<u64> {
    let mut copied = 0;
    copied += sqlx::query(COPY_EVIDENCE_SQL)
        .persistent(false)
        .bind(rows)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    copied += sqlx::query(COPY_ROLE_WORDS_SQL)
        .persistent(false)
        .bind(rows)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    Ok(copied)
}

/// Which typed rows a witness sync touches.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SyncScope {
    /// Every typed row of the base.
    Base,
    /// The rows given in `$2`.
    Rows,
    /// The rows that follow the statements given in `$2`: materialized from them, or read from them by a rule.
    FollowingStatements,
}

/// The witness sync as one statement. For the whole base it gathers every source of the base. For given rows, or for
/// the rows that follow given statements, it gathers only those rows' sources: with the rows named on the outer
/// `UPDATE` alone, Postgres still aggregated every source of the base before it looked at them, and a recompute for
/// seven facts read the base's whole `facts` and all of `typed_fact_sources` (RC-012). The rows that follow given
/// statements are resolved inside the statement, so a row a timeline correction put in place of one of them (it
/// carries the source links over) is synced as well. The rows it moves are the same as before.
fn typed_attestation_sql(scope: SyncScope) -> String {
    let (rows, of_materialized, of_implied, touched) = match scope {
        SyncScope::Base => ("", "", "", "$2::uuid[] IS NULL"),
        SyncScope::Rows => (
            "",
            "WHERE ts.fact_id = ANY($2)",
            "WHERE i.fact_id = ANY($2)",
            "t.id = ANY($2)",
        ),
        SyncScope::FollowingStatements => (
            "WITH following AS MATERIALIZED (
                 SELECT ts.fact_id FROM typed_fact_sources ts WHERE ts.statement_id = ANY($2)
                 UNION
                 SELECT i.fact_id FROM implied_fact_sources i WHERE i.statement_id = ANY($2))",
            "WHERE ts.fact_id IN (SELECT fact_id FROM following)",
            "WHERE i.fact_id IN (SELECT fact_id FROM following)",
            "t.id IN (SELECT fact_id FROM following)",
        ),
    };
    format!(
        "{rows}
         UPDATE facts t
            SET attested_from = src.at, attested_by = src.by
           FROM (SELECT u.fact_id,
                        min(u.attested_from) AS at,
                        (array_agg(u.attested_by ORDER BY u.attested_from NULLS LAST, u.statement_id))[1] AS by
                   FROM (SELECT ts.fact_id, ts.statement_id,
                                CASE WHEN k.invalidated_at IS NULL THEN k.attested_from END AS attested_from,
                                CASE WHEN k.invalidated_at IS NULL THEN k.attested_by END AS attested_by
                           FROM typed_fact_sources ts
                           JOIN facts k ON k.id = ts.statement_id AND k.kb_id = $1
                          {of_materialized}
                         UNION ALL
                         -- 规则的来源按规则的库筛：类别词规则的来源是实体，没有陈述
                         SELECT i.fact_id, i.statement_id, s.attested_from, s.attested_by
                           FROM implied_fact_sources i
                           JOIN implication_rules r ON r.id = i.rule_id AND r.kb_id = $1
                      LEFT JOIN facts s ON s.id = i.statement_id AND s.kb_id = $1
                                       AND s.invalidated_at IS NULL
                          {of_implied}) u
                  GROUP BY u.fact_id) src
          WHERE t.id = src.fact_id AND t.kb_id = $1 AND t.layer = 'typed'
            AND t.invalidated_at IS NULL
            AND {touched}
            AND (t.implied
                 OR EXISTS (SELECT 1 FROM typed_fact_sources ts WHERE ts.fact_id = t.id))
            AND (t.attested_from IS DISTINCT FROM src.at
                 OR t.attested_by IS DISTINCT FROM src.by)
          RETURNING t.id"
    )
}

/// The witness of a typed row = the earliest witness among its source statements, together with that date's name; if no source statement has a witness,
/// neither does it (it holds at any moment, 0064 decision 5). Source statements come in two places: those materialized into this row
/// (`typed_fact_sources`), and those a rule read this row from (`implied_fact_sources`); for category-word rules
/// the source is the entity, which carries no witness.
///
/// Rows moved by this: those materialized from statements, and those computed by rules (`implied`). A human-written row is left alone when rule conclusions merge into it:
/// its witness is the moment a human wrote it, and `attest_earlier` has already moved it earlier when merging
///
/// Returns the rows whose witness moved. The witness is the moment the unique timeline uses to order rows with no start (`temporal::DATED_AT`),
/// so after commit the caller must reconcile these rows (`temporal::reconcile_moved_facts`) — only the timelines these rows are in,
/// not the whole KB
///
/// A voided source statement bears no witness: materialization itself first removes them from the sources, but the document-deletion path
/// (`documents::reattest_tx`) runs before materialization, when the statement was just voided along with the document and the source table is not yet updated.
/// `only`: touch only these rows (on document deletion, only those citing that document, whose timelines are already locked); `None` is the whole KB
/// (and then only these rows' sources are read, see [`typed_attestation_sql`])
pub async fn sync_typed_attestation<'e>(
    ex: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    kb_id: Uuid,
    only: Option<&[Uuid]>,
) -> AppResult<Vec<Uuid>> {
    let scope = if only.is_some() {
        SyncScope::Rows
    } else {
        SyncScope::Base
    };
    let moved = sqlx::query_scalar(&typed_attestation_sql(scope))
        .persistent(false)
        .bind(kb_id)
        .bind(only)
        .fetch_all(ex)
        .await?;
    Ok(moved)
}

/// Syncs the witness of the typed rows that follow these statements: materialized from them, or read from them by a rule.
/// A caller that attested a document's statements syncs these rows instead of the whole base (RC-012). The rows are
/// resolved in the same statement that updates them. Returns the rows whose witness moved, as [`sync_typed_attestation`] does.
pub async fn sync_typed_attestation_following<'e>(
    ex: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    kb_id: Uuid,
    statements: &[Uuid],
) -> AppResult<Vec<Uuid>> {
    if statements.is_empty() {
        return Ok(Vec::new());
    }
    let moved = sqlx::query_scalar(&typed_attestation_sql(SyncScope::FollowingStatements))
        .persistent(false)
        .bind(kb_id)
        .bind(statements)
        .fetch_all(ex)
        .await?;
    Ok(moved)
}

#[derive(sqlx::FromRow)]
struct Implied {
    rule: Uuid,
    statement: Option<Uuid>,
    entity: Option<Uuid>,
    subject_id: Uuid,
    property: Uuid,
    object_id: Option<Uuid>,
    object_value: Option<serde_json::Value>,
    valid_from: Option<chrono::DateTime<chrono::Utc>>,
    valid_from_precision: Option<String>,
    valid_from_grade: Option<String>,
    valid_to: Option<chrono::DateTime<chrono::Utc>>,
    valid_to_precision: Option<String>,
    attested_from: Option<chrono::DateTime<chrono::Utc>>,
    confidence: f32,
    /// Temporal semantics of the conclusion attribute: a moment statement landing on a state attribute is read as a span (the rule has no marks)
    temporal: String,
    /// Whether the conclusion is an attribute or a relation: a moment statement is read as a span only on an attribute
    kind: String,
    datatype: Option<String>,
    unit: Option<String>,
}

async fn imply_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kb_id: Uuid,
    written: &mut Vec<Uuid>,
    unreadable: &mut UnreadableRows,
) -> AppResult<u64> {
    // Phrase rules: live statements without mood under the signature; the object is the reading's answer (the entity or value from the cache),
    // with no reading, it is the statement's object. Those that already have a live implied row with this statement as the source are not computed again
    sqlx::query(&format!(
        "DECLARE utopia_by_statement NO SCROLL CURSOR FOR SELECT r.id AS rule, s.id AS statement, NULL::uuid AS entity,
                s.subject_id, r.conclude_property_id AS property,
                CASE WHEN r.reading IS NULL THEN s.object_id ELSE pr.entity_id END AS object_id,
                CASE WHEN r.reading IS NULL THEN s.object_value ELSE pr.value END AS object_value,
                s.valid_from, s.valid_from_precision, s.valid_from_grade, s.valid_to, s.valid_to_precision,
                s.attested_from, s.confidence, rt.temporal, rt.kind, {SHAPE}
           FROM implication_rules r
           JOIN relation_types rt ON rt.id = r.conclude_property_id
           JOIN facts s ON s.kb_id = r.kb_id AND s.layer = 'open' AND s.invalidated_at IS NULL
           JOIN entities se ON se.id = s.subject_id
      LEFT JOIN entities oe ON oe.id = s.object_id
      LEFT JOIN phrase_readings pr ON r.reading IS NOT NULL AND pr.kb_id = r.kb_id
                                   AND pr.reading = r.reading AND pr.phrase = {TEXT}
          WHERE r.kb_id = $1 AND r.status = 'approved' AND r.trigger = 'phrase'
            AND {RULE_MATCH}
            AND {NO_MOOD}
            AND (r.reading IS NULL OR pr.entity_id IS NOT NULL OR pr.value IS NOT NULL)
            AND NOT EXISTS (SELECT 1 FROM errata_actions ea
                             WHERE ea.statement_id = s.id AND ea.predicate_id = r.conclude_property_id
                               AND ea.status = 'applied' AND ea.action IN ('retract', 'revise'))
            AND NOT EXISTS (SELECT 1 FROM implied_fact_sources i JOIN facts t ON t.id = i.fact_id
                             WHERE i.rule_id = r.id AND i.statement_id = s.id AND t.invalidated_at IS NULL)
          ORDER BY s.id",
        TEXT = crate::implication_rules::object_text_sql(),
        RULE_MATCH = crate::implication_rules::RULE_MATCH,
        NO_MOOD = no_mood_spoken(),
    ))
    .persistent(false)
    .bind(kb_id)
    .execute(&mut **tx)
    .await?;
    // Category-word rules: live entities carrying this category word; the object must come from a reading (the category word itself has no object)
    sqlx::query(&format!(
        "DECLARE utopia_by_entity NO SCROLL CURSOR FOR SELECT r.id AS rule, NULL::uuid AS statement, e.id AS entity,
                e.id AS subject_id, r.conclude_property_id AS property,
                pr.entity_id AS object_id, pr.value AS object_value,
                NULL::timestamptz AS valid_from, NULL::text AS valid_from_precision, NULL::text AS valid_from_grade,
                NULL::timestamptz AS valid_to, NULL::text AS valid_to_precision,
                NULL::timestamptz AS attested_from, 0.9::real AS confidence, rt.temporal, rt.kind, {SHAPE}
           FROM implication_rules r
           JOIN relation_types rt ON rt.id = r.conclude_property_id
           JOIN entities e ON e.kb_id = r.kb_id AND e.merged_into IS NULL AND {KIND} = r.phrase
           JOIN phrase_readings pr ON pr.kb_id = r.kb_id AND pr.reading = r.reading AND pr.phrase = r.phrase
          WHERE r.kb_id = $1 AND r.status = 'approved' AND r.trigger = 'kind_word' AND r.reading IS NOT NULL
            AND (pr.entity_id IS NOT NULL OR pr.value IS NOT NULL)
            AND NOT EXISTS (SELECT 1 FROM implied_fact_sources i JOIN facts t ON t.id = i.fact_id
                             WHERE i.rule_id = r.id AND i.entity_id = e.id AND t.invalidated_at IS NULL)
          ORDER BY e.id",
        KIND = kind_word_sql("e.specific_type"),
    ))
    .persistent(false)
    .bind(kb_id)
    .execute(&mut **tx)
    .await?;

    let mut implied = 0u64;
    let mut candidates = CandidateRows::<Implied>::new(vec![
        "FETCH FORWARD 256 FROM utopia_by_statement",
        "FETCH FORWARD 256 FROM utopia_by_entity",
    ]);
    while let Some(d) = candidates.next(tx).await? {
        // Rules have no marks (#966): when a moment statement implies a state attribute, the conclusion for an attribute is read as a span named by that date,
        // and a relation's is not an implied row (0053 revision 2026-10-22, same as materialization)
        let Some(validity) = span_of(
            d.kind == "attribute",
            d.temporal == "state",
            None,
            d.valid_from,
            d.valid_from_precision.as_deref(),
            d.valid_from_grade.as_deref(),
            d.valid_to,
            d.valid_to_precision.as_deref(),
            d.attested_from,
        ) else {
            continue;
        };
        let value;
        let object = match (d.object_id, &d.object_value) {
            (Some(o), _) => FactObject::Entity(o),
            (None, Some(v)) => {
                let Some(read) = attribute_value(v, d.datatype.as_deref(), d.unit.as_deref())
                else {
                    // The source of a category-word rule is an entity, so there is no document to record; a phrase rule records it on the statement that triggered it
                    if let Some(statement) = d.statement {
                        unreadable.push(tx, statement, d.property, v).await?;
                    }
                    continue;
                };
                value = read;
                FactObject::Value(&value)
            }
            _ => continue,
        };
        // An entity does not imply itself: reading "Virginia" as "United States" is right, while reading "France" as "France"
        // is a self-loop
        if matches!(object, FactObject::Entity(o) if o == d.subject_id) {
            continue;
        }
        let (fact, new) = insert_fact_on(
            tx,
            kb_id,
            d.subject_id,
            Some(d.property),
            object,
            validity,
            d.confidence,
        )
        .await?;
        written.push(fact);
        if new {
            implied += 1;
            sqlx::query("UPDATE facts SET implied = TRUE WHERE id = $1")
                .bind(fact)
                .execute(&mut **tx)
                .await?;
        }
        sqlx::query(
            "INSERT INTO implied_fact_sources (fact_id, rule_id, statement_id, entity_id)
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(fact)
        .bind(d.rule)
        .bind(d.statement)
        .bind(d.entity)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query("CLOSE utopia_by_statement")
        .execute(&mut **tx)
        .await?;
    sqlx::query("CLOSE utopia_by_entity")
        .execute(&mut **tx)
        .await?;
    Ok(implied)
}

/// The span of a statement when it lands as a typed row. Different start and end are copied as-is; a moment with equal start and end lands on a state attribute, read as the binding says
/// (#966): `start` runs from that moment, `end` runs up to it (through the "ended on some day" path). `none`, or nothing said:
/// it lands on the **attribute** and is read as the span named by that date (0053 revision 2026-10-22) — "2023 revenue of 5.8 billion" is
/// a quantity for the year 2023: the start is that year, the end is the end of the bucket, marked with `end_after_period`, so the reader can print the 2023
/// the original wrote; landing on a relation still makes no row — "joined on 2023-06-01" read as a one-day tenure would shut the
/// open row that starts that same day on the next day (the write entry's rule: same start, an end now given, and the row still open means close it), which is a wrong end.
/// A moment without precision is not a bucket, so no span can be read from it, and it returns None too
#[allow(clippy::too_many_arguments)]
fn span_of<'a>(
    attribute: bool,
    state: bool,
    marks: Option<&str>,
    from: Option<chrono::DateTime<chrono::Utc>>,
    from_precision: Option<&'a str>,
    from_grade: Option<&'a str>,
    to: Option<chrono::DateTime<chrono::Utc>>,
    to_precision: Option<&'a str>,
    attested_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Option<Validity<'a>> {
    let moment = state && from.is_some() && from == to;
    Some(match (moment, marks) {
        (false, _) => Validity {
            from,
            from_precision,
            from_grade,
            to,
            to_precision,
            attested_at,
            end_after_period: false,
        },
        (true, Some("start")) => Validity {
            from,
            from_precision,
            from_grade,
            to: None,
            to_precision: None,
            attested_at,
            end_after_period: false,
        },
        (true, Some("end")) => Validity {
            from: None,
            from_precision: None,
            from_grade: None,
            to: from,
            to_precision: from_precision,
            attested_at,
            end_after_period: false,
        },
        (true, _) => {
            if !attribute {
                return None;
            }
            let start = from?;
            let end = crate::graph::bucket_end(start, from_precision);
            if end <= start {
                return None;
            }
            Validity {
                from,
                from_precision,
                from_grade,
                to: Some(end),
                to_precision: from_precision,
                attested_at,
                end_after_period: true,
            }
        }
    })
}

/// The original words of the value cell, given to discarded rows as a sample: `{"value": "over 2000 staff"}` → `over 2000 staff`
fn raw_text(raw: &Value) -> String {
    match raw.get("value").unwrap_or(raw) {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Stage invalid values a page at a time. The user-facing sample is limited to 200
/// characters, and the final reduction keeps the earliest statement per document and detail.
#[derive(Default)]
struct UnreadableRows {
    staged: bool,
    statements: Vec<Uuid>,
    properties: Vec<Uuid>,
    samples: Vec<String>,
}

impl UnreadableRows {
    async fn push(
        &mut self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        statement: Uuid,
        property: Uuid,
        value: &Value,
    ) -> AppResult<()> {
        self.statements.push(statement);
        self.properties.push(property);
        self.samples
            .push(raw_text(value).chars().take(200).collect());
        if self.statements.len() == 256 {
            self.flush(tx).await?;
        }
        Ok(())
    }

    async fn flush(&mut self, tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> AppResult<()> {
        if self.statements.is_empty() {
            return Ok(());
        }
        if !self.staged {
            sqlx::query("CREATE TEMP TABLE utopia_unreadable (statement uuid, property uuid, raw text) ON COMMIT DROP")
                .execute(&mut **tx).await?;
            self.staged = true;
        }
        sqlx::query("INSERT INTO pg_temp.utopia_unreadable SELECT * FROM unnest($1::uuid[], $2::uuid[], $3::text[])")
            .bind(&self.statements).bind(&self.properties).bind(&self.samples)
            .execute(&mut **tx).await?;
        self.statements.clear();
        self.properties.clear();
        self.samples.clear();
        Ok(())
    }

    async fn replace_drops(
        mut self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        kb_id: Uuid,
    ) -> AppResult<()> {
        self.flush(tx).await?;
        let reason = crate::extraction_drops::reason::ATTR_DATATYPE;
        crate::extraction_drops::replace_reason_tx(tx, kb_id, reason, &[]).await?;
        if self.staged {
            sqlx::query(
                "WITH candidates AS (
                    SELECT fe.document_id, left(rt.key, 120) AS detail, x.statement,
                           left(se.canonical_name || ' → ' || x.raw, 200) AS example
                      FROM pg_temp.utopia_unreadable x
                      JOIN relation_types rt ON rt.id=x.property AND rt.kb_id=$1
                      JOIN facts s ON s.id=x.statement
                      JOIN entities se ON se.id=s.subject_id
                      JOIN LATERAL (SELECT e.document_id FROM fact_evidence e
                                     WHERE e.fact_id=x.statement AND e.document_id IS NOT NULL
                                     ORDER BY e.quote_start NULLS LAST LIMIT 1) fe ON true)
                 INSERT INTO extraction_drops (kb_id, document_id, reason, detail, example, count)
                 SELECT DISTINCT ON (document_id, detail) $1, document_id, $2, detail, example,
                        count(*) OVER (PARTITION BY document_id, detail)
                   FROM candidates ORDER BY document_id, detail, statement",
            )
            .persistent(false)
            .bind(kb_id)
            .bind(reason)
            .execute(&mut **tx)
            .await?;
            sqlx::query("DROP TABLE pg_temp.utopia_unreadable")
                .execute(&mut **tx)
                .await?;
        }
        Ok(())
    }
}

/// The shape of an open statement's value (`{"value": "about 230m"}`) when it lands on an attribute: the `value` cell is read by datatype and unit into
/// a number, a date, or a boolean ([`utopia_extract::attribute_value`]); other keys are copied as-is; a value bound to a relation is kept as-is.
///
/// **If it cannot be read, nothing is written** (None). Previously the original characters were copied: a "registered capital" declared as a number in units of ten-thousand yuan held
/// `"about 230m"`, exported as `"about 230m"^^xsd:decimal`, which matched nothing for comparison, reconciliation, or rules.
/// The statement still sits in the open graph, and none of the original characters are lost. It is read only here, not at the `insert_fact_on` gate: humans and corrections
/// write relative dates on date attributes (`relative`), which is a different kind of value
fn attribute_value(raw: &Value, datatype: Option<&str>, unit: Option<&str>) -> Option<Value> {
    let Some(datatype) = datatype else {
        return Some(raw.clone());
    };
    let read = utopia_extract::attribute_value(datatype, unit, raw.get("value").unwrap_or(raw))?;
    let mut out = if raw.is_object() {
        raw.clone()
    } else {
        serde_json::json!({})
    };
    out["value"] = read;
    Some(out)
}

/// Statement `s` has no speaking `mood` (0070 decision 2): a re-push dropped the mood, so a mood on an old chunk no longer blocks
fn no_mood_spoken() -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM statement_qualifiers q WHERE q.fact_id = s.id AND q.role = 'mood' AND {})",
        crate::record_axis::role_word_speaks_now("q")
    )
}

/// Normalization of category words (same as type_bindings): here it must match the entity's specific_type in SQL
fn kind_word_sql(col: &str) -> String {
    format!("lower(btrim(regexp_replace({col}, '\\s+', ' ', 'g')))")
}

/// The number of live typed rows derived from statements in the KB.
pub async fn count(pool: &PgPool, kb_id: Uuid) -> AppResult<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM facts
          WHERE kb_id = $1 AND layer = 'typed' AND from_statement_id IS NOT NULL
            AND invalidated_at IS NULL",
    )
    .bind(kb_id)
    .fetch_one(pool)
    .await?)
}

/// The statement for step 3: (statement, binding) pairs that should exist but do not.
/// Starts from the bound bindings, first takes only open statements whose wording matches (both CTEs compute it separately), then joins the entities.
/// Normalized wording joins that the planner cannot estimate the row count for, so for each binding it rereads all entities:
/// in a test, 300k entities read 9 million rows; in production 85–93 seconds. The condition and the result rows are unchanged.
fn due_sql() -> String {
    format!(
        "WITH bound AS MATERIALIZED (
             SELECT b.* FROM phrase_bindings b WHERE b.kb_id = $1 AND b.status = 'bound'),
         stmts AS MATERIALIZED (
             SELECT s.*, {NORM} AS norm
               FROM facts s
              WHERE s.kb_id = $1 AND s.layer = 'open' AND s.invalidated_at IS NULL
                AND {NORM} IN (SELECT phrase FROM bound))
         SELECT s.id AS statement, b.relation_type_id AS property, b.direction,
                s.subject_id, s.object_id, oe.canonical_name AS object_name, s.object_value,
                s.valid_from, s.valid_from_precision, s.valid_from_grade,
                s.valid_to, s.valid_to_precision,
                s.attested_from, s.confidence, b.marks,
                rt.temporal, rt.kind, {SHAPE}
           FROM stmts s
           JOIN bound b ON b.phrase = s.norm
           JOIN entities se ON se.id = s.subject_id
      LEFT JOIN entities oe ON oe.id = s.object_id
           JOIN relation_types rt ON rt.id = b.relation_type_id
          WHERE b.subject_type_id IS NOT DISTINCT FROM se.type_id
            AND b.object_is_value = (s.object_id IS NULL)
            AND (s.object_id IS NULL OR b.object_type_id IS NOT DISTINCT FROM oe.type_id)
            AND (b.direction = 'forward' OR s.object_id IS NOT NULL)
            AND {NO_MOOD}
            -- 勘误撤过的（陈述, 属性）不再算（0044 决定 7）：撤销要站得住
            AND NOT EXISTS (SELECT 1 FROM errata_actions ea
                             WHERE ea.statement_id = s.id AND ea.predicate_id = b.relation_type_id
                               AND ea.status = 'applied' AND ea.action IN ('retract', 'revise'))
            AND NOT EXISTS (SELECT 1 FROM typed_fact_sources src JOIN facts t ON t.id = src.fact_id
                             WHERE src.statement_id = s.id AND t.invalidated_at IS NULL
                               AND t.predicate_id = b.relation_type_id)
          ORDER BY s.id",
        NORM = kind_word_sql("s.phrase"),
        NO_MOOD = no_mood_spoken(),
    )
}

/// The statement for step 1: delete the base's sources that no longer hold.
///
/// A source holds while its typed row `t` and its statement `s` are live in the base, the statement's subject entity exists, no mood speaks on the
/// statement, and a bound binding of the base matches: its phrase equals the statement's phrase normalized as kind words are, its relation type is
/// the row's predicate, the classes at both ends are the same (empty matches empty), whether the object is a literal matches, and the row's subject
/// is the statement's subject (`forward`) or its object (`reverse`).
///
/// Written as a correlated NOT EXISTS over a join with `phrase_bindings`, the planner estimated the binding match as one row and rescanned it for
/// each source: on a KB with 690k sources it ran for twelve hours. Built once as a CTE it took two minutes, but that CTE started from
/// `phrase_bindings`: the planner read `status = 'bound'` and the `direction` the OR implies as independent, though only bound rows carry a
/// direction, estimated 34 bound rows for a base with 1,767, and for each one read every live row of the predicate, its sources and their
/// statements: over an hour under the base's lock on a base of 2.8 million live typed rows. Starting from the sources with the set
/// materialized needed several GB of temporary files on such a base, past the cluster's `temp_file_limit`.
///
/// Now each of the base's sources is checked on its own: its statement is read by key, then its two entities, then the bindings of that phrase
/// through the unique index on (`kb_id`, `phrase`, `subject_type_id`, `object_type_id`, `object_is_value`). A phrase can have several bindings
/// there, one per class signature; only with the classes and `object_is_value` pinned to the statement's can at most one match, and `LIMIT 1`
/// stops the lookup at the first. The check sits under `NOT (... AND EXISTS ...)`, which the planner keeps as
/// a subplan per source rather than a join, and the bindings are a `LATERAL` subquery with `LIMIT 1`, which is never flattened: no plan can start
/// from the bindings, and nothing is hashed or sorted for the check. The direction is tested with a `CASE`, which adds no `direction` filter to
/// the binding estimate. The condition and the deleted rows are unchanged.
fn source_cleanup_sql(reached_only: bool) -> String {
    // A marked run checks only the sources of the statements its marks reach, found through `typed_fact_sources_statement_idx` (RC-058)
    let reached = if reached_only {
        "AND src.statement_id = ANY($2)"
    } else {
        ""
    };
    format!(
        "DELETE FROM typed_fact_sources src
          USING facts t
          WHERE src.fact_id = t.id AND t.kb_id = $1 {reached}
            AND NOT (t.invalidated_at IS NULL AND EXISTS (
                SELECT 1
                  FROM facts s
                  JOIN entities se ON se.id = s.subject_id
             LEFT JOIN entities oe ON oe.id = s.object_id
            CROSS JOIN LATERAL (
                       SELECT 1 FROM phrase_bindings b
                        WHERE b.kb_id = $1 AND b.phrase = {NORM}
                          AND b.status = 'bound' AND b.relation_type_id = t.predicate_id
                          AND b.subject_type_id IS NOT DISTINCT FROM se.type_id
                          AND b.object_is_value = (s.object_id IS NULL)
                          AND (s.object_id IS NULL OR b.object_type_id IS NOT DISTINCT FROM oe.type_id)
                          AND CASE b.direction WHEN 'forward' THEN t.subject_id = s.subject_id
                                               WHEN 'reverse' THEN t.subject_id = s.object_id END
                        LIMIT 1) binding
                 WHERE s.id = src.statement_id AND s.kb_id = $1 AND s.invalidated_at IS NULL
                   AND {NO_MOOD}))",
        NORM = kind_word_sql("s.phrase"),
        NO_MOOD = no_mood_spoken(),
    )
}

#[path = "materialize_marked.rs"]
mod marked;

#[cfg(test)]
#[path = "materialize_delivery_tests.rs"]
mod delivery_tests;

#[cfg(test)]
#[path = "materialize_plan_tests.rs"]
mod plan_tests;

#[cfg(test)]
#[path = "materialize_source_cleanup_tests.rs"]
mod source_cleanup_tests;

#[cfg(test)]
#[path = "materialize_unreadable_tests.rs"]
mod unreadable_tests;

#[cfg(test)]
#[path = "materialize_period_tests.rs"]
mod period_tests;

#[cfg(test)]
#[path = "materialize_provenance_tests.rs"]
mod provenance_tests;

#[cfg(test)]
#[path = "materialize_provenance_followers_tests.rs"]
mod provenance_followers_tests;
#[cfg(test)]
#[path = "materialize_provenance_marks_tests.rs"]
mod provenance_marks_tests;
#[cfg(test)]
#[path = "materialize_provenance_sweep_tests.rs"]
mod provenance_sweep_tests;
