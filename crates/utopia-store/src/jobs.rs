//! Task queue: Postgres `FOR UPDATE SKIP LOCKED` consumption.
//! The worker runs in the same process as the API (tokio task); failures retry with a backoff of 30s * attempts²,
//! unless the handler marks the task as `utopia_core::Terminal`, in which case it stops after one attempt (see [`retry_delay`]).
//! Concurrent consumption: the scheduling loop tops up "running < target count", and each task runs in its own task;
//! the target count is hot-read through an AtomicUsize, so changing concurrency in system settings takes effect immediately, no restart needed.

use chrono::{DateTime, Utc};
use sqlx::{postgres::PgListener, PgPool, Postgres, Transaction};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use utopia_core::AppResult;
use uuid::Uuid;

pub const JOB_CHANNEL: &str = "utopia_jobs";

/// Extraction of a document that goes through the chat model.
pub const EXTRACT_DOCUMENT: &str = "extract_document";
/// Extraction of a document of a `statements` source: no model call, so it is claimed ahead of model work (migration 9018).
pub const EXTRACT_STATEMENTS: &str = "extract_statements";
/// Both extraction kinds; a document has at most one queued job of either.
pub const EXTRACTION_KINDS: [&str; 2] = [EXTRACT_DOCUMENT, EXTRACT_STATEMENTS];

/// SQL for the extraction kind of the document whose id the SQL expression `document_id` yields:
/// by its source, and `extract_document` when it has none. Shared by every place that queues an extraction.
pub fn extraction_kind_sql(document_id: &str) -> String {
    format!(
        "coalesce((SELECT CASE WHEN s.kind = 'statements' THEN '{EXTRACT_STATEMENTS}' END
                     FROM documents d JOIN sources s ON s.id = d.source_id
                    WHERE d.id = {document_id}), '{EXTRACT_DOCUMENT}')"
    )
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub payload: serde_json::Value,
    pub attempts: i32,
    pub max_attempts: i32,
    pub locked_at: DateTime<Utc>,
}

/// The dedup comparison: the payload with `deferred_since` removed equals `$2`. Deferral (`persist_outcome`) writes it into the queued
/// task payload. It is bookkeeping, not part of what the task does, so dedup must ignore it, otherwise a deferred task can never absorb new enqueues.
/// A macro is used so the constant SQL can be built with `concat!`; the `md5(...)` half must match migration 9015's index expression word for word,
/// or the planner would not use the index.
macro_rules! same_payload_ignoring_deferral {
    () => {
        "md5((payload - 'deferred_since')::text) = md5($2::text) AND (payload - 'deferred_since') = $2"
    };
}

/// The SQL of `enqueue_unless_pending` (text unchanged; extracted only so plan tests can use it).
const ENQUEUE_UNLESS_PENDING_SQL: &str = concat!(
    "INSERT INTO jobs (kind, payload, run_at)
         SELECT $1, $2, now() + make_interval(secs => $3)
          WHERE NOT EXISTS (SELECT 1 FROM jobs WHERE kind = $1 AND ",
    same_payload_ignoring_deferral!(),
    " AND status IN ('queued', 'running'))
         RETURNING id"
);

const ENQUEUE_UNLESS_QUEUED_SQL: &str = concat!(
    "INSERT INTO jobs (kind, payload)
         SELECT $1, $2
          WHERE NOT EXISTS (SELECT 1 FROM jobs WHERE kind = $1 AND ",
    same_payload_ignoring_deferral!(),
    " AND status = 'queued')
         RETURNING id"
);

const ENQUEUE_UNLESS_QUEUED_AFTER_SQL: &str = concat!(
    "INSERT INTO jobs (kind, payload, run_at)
         SELECT $1, $2, now() + make_interval(secs => $3)
          WHERE NOT EXISTS (SELECT 1 FROM jobs WHERE kind = $1 AND ",
    same_payload_ignoring_deferral!(),
    " AND status = 'queued')
         RETURNING id"
);

const ENQUEUE_QUEUED_ONCE_SQL: &str = concat!(
    "INSERT INTO jobs (kind, payload, max_attempts)
         SELECT $1, $2, $3
          WHERE NOT EXISTS (SELECT 1 FROM jobs WHERE kind = $1 AND ",
    same_payload_ignoring_deferral!(),
    " AND status = 'queued')
         RETURNING id"
);

const FIND_QUEUED_SQL: &str = concat!(
    "SELECT id FROM jobs WHERE kind = $1 AND ",
    same_payload_ignoring_deferral!(),
    " AND status = 'queued' ORDER BY id LIMIT 1"
);

/// The same kind of task with the same payload already queued is not queued again: when a batch of documents each finish extraction and all want to trigger the same library-level task
/// (type resolution, reconciliation), queuing ten times runs it ten times, and the last nine see the library as the first run left it.
/// Returns None = one is already queued
/// Serialize the callers that queue one kind with one payload, until the caller's transaction ends (RC-025).
///
/// The guarded inserts below check for a twin with `NOT EXISTS` and insert in one statement, which is not atomic against a
/// concurrent insert: on the internal cluster on 2026-12-02 five `reattest_facts` workers that finished together each saw no
/// queued inference run for their base and inserted one, within four milliseconds. Holding this lock first, a caller's statement
/// starts after the previous caller committed and sees its row. The key leaves out `deferred_since`, as the twin check does.
async fn lock_enqueue(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
    payload: &serde_json::Value,
) -> AppResult<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended($1 || ' ' || ($2::jsonb - 'deferred_since')::text, 25))",
    )
    .bind(kind)
    .bind(payload)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Queue a thing unless the same thing is **already queued or running**.
///
/// The only difference from [`enqueue_unless_queued`] is the "running" half, and that half is what batch edits
/// trip over: the ontology page creates 28 attributes in one go, queuing once per attribute; after the first starts running, the other 27 no longer
/// collide with a "queued" one, so they become 28 queued copies that run serially 28 times. Tasks that use this entry point must **look back at the end
/// for new work themselves** (both aligned tasks do this), otherwise changes that arrived while it was running would be lost.
///
/// `after` is **debounce**: in a batch of edits, the first one queues a task to run a few seconds later, and every other one hits
/// this "queued" and does not queue again. Without it, on an empty database a run takes only a few hundred milliseconds, and 42 creations would still queue
/// a dozen copies: the "running" half only blocks when the task is really running.
pub async fn enqueue_unless_pending(
    pool: &PgPool,
    kind: &str,
    payload: serde_json::Value,
    after: Duration,
) -> AppResult<Option<i64>> {
    let mut tx = pool.begin().await?;
    lock_enqueue(&mut tx, kind, &payload).await?;
    let row: Option<(i64,)> = sqlx::query_as(ENQUEUE_UNLESS_PENDING_SQL)
        .bind(kind)
        .bind(payload)
        .bind(after.as_secs_f64())
        .fetch_optional(&mut *tx)
        .await?;
    if row.is_some() {
        notify_worker_tx(&mut tx).await?;
    }
    tx.commit().await?;
    Ok(row.map(|(id,)| id))
}

pub async fn enqueue_unless_queued(
    pool: &PgPool,
    kind: &str,
    payload: serde_json::Value,
) -> AppResult<Option<i64>> {
    let mut tx = pool.begin().await?;
    let id = enqueue_unless_queued_tx(&mut tx, kind, payload).await?;
    tx.commit().await?;
    Ok(id)
}

/// Same as [`enqueue_unless_queued`], but queued inside the caller's transaction: the task commits and rolls back together with the other writes in the transaction.
/// When a person defines a category word, the judgment and the task aligned to its phrase are either both present or both absent: committing the judgment first and queuing after
/// means a process exit between the two steps leaves only the judgment, and nobody dedupes the signature it changed.
pub async fn enqueue_unless_queued_tx(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
    payload: serde_json::Value,
) -> AppResult<Option<i64>> {
    lock_enqueue(tx, kind, &payload).await?;
    let row: Option<(i64,)> = sqlx::query_as(ENQUEUE_UNLESS_QUEUED_SQL)
        .bind(kind)
        .bind(payload)
        .fetch_optional(&mut **tx)
        .await?;
    if row.is_some() {
        notify_worker_tx(tx).await?;
    }
    Ok(row.map(|(id,)| id))
}

/// Same as [`enqueue_unless_queued_tx`], but when merged into the queued copy, returns **its id** (the caller has to hand the job id out).
/// Only matches queued copies, not running ones (decision 0051: a running task may already have read the state from before this judgment).
/// The trailing `None` branch is a race: the queued copy was claimed between the check and the insert, so queue a new one honestly; tests cannot construct this.
pub async fn enqueue_queued_once_tx(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
    payload: serde_json::Value,
    max_attempts: i32,
) -> AppResult<i64> {
    if !(1..=32).contains(&max_attempts) {
        return Err(utopia_core::AppError::Validation(
            "max_attempts must be between 1 and 32".into(),
        ));
    }
    lock_enqueue(tx, kind, &payload).await?;
    let inserted: Option<i64> = sqlx::query_scalar(ENQUEUE_QUEUED_ONCE_SQL)
        .bind(kind)
        .bind(&payload)
        .bind(max_attempts)
        .fetch_optional(&mut **tx)
        .await?;
    if let Some(id) = inserted {
        notify_worker_tx(tx).await?;
        return Ok(id);
    }
    let existing: Option<i64> = sqlx::query_scalar(FIND_QUEUED_SQL)
        .bind(kind)
        .bind(&payload)
        .fetch_optional(&mut **tx)
        .await?;
    match existing {
        Some(id) => Ok(id),
        None => enqueue_with_max_attempts_tx(tx, kind, payload, max_attempts).await,
    }
}

/// Same as [`enqueue_unless_queued`], but runs later. It only blocks queued copies, not running ones: the case where the caller
/// is exactly the running task that wants to queue another one for itself later; use this rather than `enqueue_unless_pending`
pub async fn enqueue_unless_queued_after(
    pool: &PgPool,
    kind: &str,
    payload: serde_json::Value,
    after: Duration,
) -> AppResult<Option<i64>> {
    let mut tx = pool.begin().await?;
    lock_enqueue(&mut tx, kind, &payload).await?;
    let row: Option<(i64,)> = sqlx::query_as(ENQUEUE_UNLESS_QUEUED_AFTER_SQL)
        .bind(kind)
        .bind(payload)
        .bind(after.as_secs_f64())
        .fetch_optional(&mut *tx)
        .await?;
    if row.is_some() {
        notify_worker_tx(&mut tx).await?;
    }
    tx.commit().await?;
    Ok(row.map(|(id,)| id))
}

/// Whether this library has this kind of task queued or running (judged by kb_id in the payload, not by the whole payload:
/// the same kind of task's payload may carry an extra reask)
pub async fn pending_for_kb(pool: &PgPool, kind: &str, kb_id: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM jobs
                         WHERE kind = $1 AND status IN ('queued', 'running')
                           AND payload->>'kb_id' = $2)",
    )
    .bind(kind)
    .bind(kb_id.to_string())
    .fetch_one(pool)
    .await?)
}

/// Whether a job of this kind for this base that was claimed before this one is still running (RC-025).
///
/// A handler that works on a whole base asks this first and defers when it is true, so two runs of one base never hold the
/// base in memory at once. "Before" is the claim time, then the id: the id alone is not the order runs start in, since a
/// claim takes the earliest `run_at` and an older job may be waiting out a backoff. The order is total, so of two runs that
/// ask at the same moment exactly one goes ahead.
pub async fn running_twin_before(
    pool: &PgPool,
    kind: &str,
    kb_id: Uuid,
    job: &Job,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM jobs
                         WHERE kind = $1 AND status = 'running'
                           AND payload->>'kb_id' = $2 AND id <> $3
                           AND (locked_at, id) < ($4, $3))",
    )
    .bind(kind)
    .bind(kb_id.to_string())
    .bind(job.id)
    .bind(job.locked_at)
    .fetch_one(pool)
    .await?)
}

pub async fn enqueue(pool: &PgPool, kind: &str, payload: serde_json::Value) -> AppResult<i64> {
    enqueue_with_max_attempts(pool, kind, payload, 3).await
}

/// Enqueue with an explicit, finite retry budget. Callers cannot turn an external system's task into infinite retries.
pub async fn enqueue_with_max_attempts(
    pool: &PgPool,
    kind: &str,
    payload: serde_json::Value,
    max_attempts: i32,
) -> AppResult<i64> {
    if !(1..=32).contains(&max_attempts) {
        return Err(utopia_core::AppError::Validation(
            "max_attempts must be between 1 and 32".into(),
        ));
    }
    let mut tx = pool.begin().await?;
    let id = enqueue_with_max_attempts_tx(&mut tx, kind, payload, max_attempts).await?;
    tx.commit().await?;
    Ok(id)
}

/// Shares a transaction with the ledger change; the job must not be written before the entry, otherwise a process exit in the window would leave
/// a hydration task that cannot be found from the entry.
pub async fn enqueue_with_max_attempts_tx(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
    payload: serde_json::Value,
    max_attempts: i32,
) -> AppResult<i64> {
    if !(1..=32).contains(&max_attempts) {
        return Err(utopia_core::AppError::Validation(
            "max_attempts must be between 1 and 32".into(),
        ));
    }
    let (id,): (i64,) = sqlx::query_as(
        "INSERT INTO jobs (kind, payload, max_attempts) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(kind)
    .bind(payload)
    .bind(max_attempts)
    .fetch_one(&mut **tx)
    .await?;
    notify_worker_tx(tx).await?;
    Ok(id)
}

/// Queues one `extract_document` and returns the id of the queued one. If the same document and the same proposer already have an untouched one
/// queued, this joins it: `DO UPDATE` locks it until commit, and a worker claim skips it; once it has been claimed,
/// it is no longer in the unique index and another one is queued as usual. The unique index `jobs_one_queued_extraction_per_proposal`
/// stands in the way, so two places queueing at once do not each insert one.
pub async fn enqueue_extraction(pool: &PgPool, payload: serde_json::Value) -> AppResult<i64> {
    let mut tx = pool.begin().await?;
    let id = enqueue_extraction_tx(&mut tx, payload).await?;
    tx.commit().await?;
    Ok(id)
}

pub async fn enqueue_extraction_tx(
    tx: &mut Transaction<'_, Postgres>,
    payload: serde_json::Value,
) -> AppResult<i64> {
    Ok(enqueue_extractions_tx(tx, &[payload]).await?[0])
}

/// Same as [`enqueue_extraction_tx`], several documents at once; no two of `payloads` may fold into the same row.
///
/// Each document is queued under its extraction kind ([`extraction_kind_sql`]): a `statements` source's document as
/// `extract_statements`, any other as `extract_document`. Each kind folds into its own untouched queued job, through
/// `jobs_one_queued_extraction_per_proposal` (0128) and `jobs_one_queued_statements_extraction` (9027).
pub async fn enqueue_extractions_tx(
    tx: &mut Transaction<'_, Postgres>,
    payloads: &[serde_json::Value],
) -> AppResult<Vec<i64>> {
    let kind = extraction_kind_sql("(p->>'document_id')::uuid");
    let ids = sqlx::query_scalar(&format!(
        "WITH incoming AS (
             SELECT p, {kind} AS kind FROM unnest($1::jsonb[]) AS t(p)
         ),
         statements AS (
             INSERT INTO jobs (kind, payload)
             SELECT kind, p FROM incoming WHERE kind = '{EXTRACT_STATEMENTS}'
             ON CONFLICT ((payload->>'document_id'), (coalesce(payload->>'proposed_by', '')),
                          (coalesce(payload->>'proposed_token', '')))
                WHERE kind = '{EXTRACT_STATEMENTS}' AND status = 'queued' AND attempts = 0
             DO UPDATE SET payload = jobs.payload
             RETURNING id
         ),
         documents AS (
             INSERT INTO jobs (kind, payload)
             SELECT kind, p FROM incoming WHERE kind = '{EXTRACT_DOCUMENT}'
             ON CONFLICT ((payload->>'document_id'), (coalesce(payload->>'proposed_by', '')),
                          (coalesce(payload->>'proposed_token', '')))
                WHERE kind = '{EXTRACT_DOCUMENT}' AND status = 'queued' AND attempts = 0
             DO UPDATE SET payload = jobs.payload
             RETURNING id
         )
         SELECT id FROM statements UNION ALL SELECT id FROM documents"
    ))
    .bind(payloads)
    .fetch_all(&mut **tx)
    .await?;
    notify_worker_tx(tx).await?;
    Ok(ids)
}

/// Like [`enqueue_with_max_attempts_tx`], but due only after `after`. Counted from the moment of insertion
/// (`clock_timestamp()`): `now()` is when the transaction started, and in a long transaction the delay would be used up by commit
pub async fn enqueue_with_max_attempts_after_tx(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
    payload: serde_json::Value,
    max_attempts: i32,
    after: Duration,
) -> AppResult<i64> {
    if !(1..=32).contains(&max_attempts) {
        return Err(utopia_core::AppError::Validation(
            "max_attempts must be between 1 and 32".into(),
        ));
    }
    let (id,): (i64,) = sqlx::query_as(
        "INSERT INTO jobs (kind, payload, max_attempts, run_at)
         VALUES ($1, $2, $3, clock_timestamp() + make_interval(secs => $4))
         RETURNING id",
    )
    .bind(kind)
    .bind(payload)
    .bind(max_attempts)
    .bind(after.as_secs_f64())
    .fetch_one(&mut **tx)
    .await?;
    notify_worker_tx(tx).await?;
    Ok(id)
}

/// Wake idle workers only after the transaction containing the job is committed.
/// PostgreSQL delivers `NOTIFY` at commit, so a worker can never wake up before
/// the row it needs to claim is visible.
pub(crate) async fn notify_worker_tx(tx: &mut Transaction<'_, Postgres>) -> AppResult<()> {
    sqlx::query("SELECT pg_notify($1, '')")
        .bind(JOB_CHANNEL)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Idle polling interval. Not needed when notifications arrive; it covers retries whose `run_at` is in the future,
/// notifications lost during reconnection, and those a few workers were woken for by the same notification but did not win (#517).
pub const IDLE_POLL: Duration = Duration::from_secs(2);

/// How an idle wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    /// Someone enqueued and the notification arrived
    Notified,
    /// A full poll interval passed and nothing came
    Polled,
}

/// Set up the wake-up listener. `None` = could not be set up; the worker relies on polling alone, behaving as if there were no notifications.
///
/// Once this connection is taken from the pool it is **held the whole time**: LISTEN is connection-level state, and returning it loses it.
/// The pool cap (`db.rs`) is one fewer for others from then on; jobs runs only one worker, so only this one is lost.
pub async fn listen_for_jobs(pool: &PgPool) -> Option<PgListener> {
    let mut listener = match PgListener::connect_with(pool).await {
        Ok(listener) => listener,
        Err(e) => {
            tracing::error!(error = %e, "jobs worker failed to set up notification listener, falling back to polling");
            return None;
        }
    };
    if let Err(e) = listener.listen(JOB_CHANNEL).await {
        tracing::error!(error = %e, "jobs worker failed to listen for notifications, falling back to polling");
        return None;
    }
    Some(listener)
}

/// Idle wait: wake up if a notification arrives first, otherwise wait for the full `poll`.
///
/// A listening error must not immediately claim again: if the database can claim but the listen connection cannot reconnect (a full pool is one such case),
/// the loop would become a tight loop of "claim once, warn one line". On error, sleep for one poll cycle;
/// the next `recv` reconnects by itself.
pub async fn wait_for_work(listener: Option<&mut PgListener>, poll: Duration) -> Wake {
    let Some(listener) = listener else {
        tokio::time::sleep(poll).await;
        return Wake::Polled;
    };
    match tokio::time::timeout(poll, listener.recv()).await {
        Ok(Ok(_)) => Wake::Notified,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "jobs worker notification listen failed, continuing to poll");
            tokio::time::sleep(poll).await;
            Wake::Polled
        }
        Err(_) => Wake::Polled,
    }
}

/// Scope for requeueing failed tasks (#216). All three conditions are nullable; empty = unlimited.
///
/// **Per-library scoping resolves the payload**: the task table has no kb column; a payload carries only one of `document_id` /
/// `source_id` / `kb_id`, each resolved to its library. System tasks without a library are only touched when the library is unlimited.
#[derive(Debug, Default, Clone, Copy)]
pub struct RequeueScope<'a> {
    pub kb_id: Option<Uuid>,
    pub kind: Option<&'a str>,
    /// Only enqueue those that failed after this moment: the "run again" scope on the alert is exactly the failure window
    pub failed_since: Option<DateTime<Utc>>,
}

/// The library-scope SQL predicate; `$N` is the library id; `requeue_failed` and `failed_count` share
const KB_SCOPE: &str = "(
       (j.payload ? 'kb_id' AND j.payload->>'kb_id' = $KB::text)
    OR (j.payload ? 'document_id' AND EXISTS (
            SELECT 1 FROM documents d
             WHERE d.id::text = j.payload->>'document_id' AND d.kb_id = $KB))
    OR (j.payload ? 'source_id' AND EXISTS (
            SELECT 1 FROM sources s
             WHERE s.id::text = j.payload->>'source_id' AND s.kb_id = $KB)))";

/// A failed extraction put back would collide with its kind's untouched queued job (`jobs_one_queued_extraction_per_proposal`,
/// `jobs_one_queued_statements_extraction`): the same document and proposer already has one queued, or an earlier failure,
/// also inside `since`, goes back first. Such a job stays failed: the queued one reads the same chunks, so no work is lost.
const EXTRACTION_ALREADY_COVERED: &str = "j.kind IN ('extract_document', 'extract_statements') AND EXISTS (
       SELECT 1 FROM jobs o
        WHERE o.kind = j.kind
          AND o.payload->>'document_id' = j.payload->>'document_id'
          AND coalesce(o.payload->>'proposed_by', '') = coalesce(j.payload->>'proposed_by', '')
          AND coalesce(o.payload->>'proposed_token', '') = coalesce(j.payload->>'proposed_token', '')
          AND ((o.status = 'queued' AND o.attempts = 0) OR (o.status = 'failed' AND o.id < j.id
                AND ($2::timestamptz IS NULL OR o.updated_at >= $2))))";

/// Put the failed tasks in scope back on the queue: `attempts` reset to zero, due immediately.
///
/// RSS hydration is excluded: its source admission policy owns retries.
/// Other handlers are all idempotent (this is what makes reclaiming orphans at startup safe);
/// before this, `failed` was a terminal state: when credits ran out, a batch of documents all failed, and after topping up you could only click each one or re-extract the whole source
pub async fn requeue_failed(pool: &PgPool, scope: RequeueScope<'_>) -> AppResult<u64> {
    let mut tx = pool.begin().await?;
    let sql = format!(
        "UPDATE jobs j
            SET status = 'queued', attempts = 0, run_at = now(), updated_at = now()
          WHERE j.status = 'failed' AND j.kind <> 'hydrate_rss_entry'
            AND ($1::text IS NULL OR j.kind = $1)
            AND ($2::timestamptz IS NULL OR j.updated_at >= $2)
            AND ($3::uuid IS NULL OR {})
            AND NOT ({})",
        KB_SCOPE.replace("$KB", "$3"),
        EXTRACTION_ALREADY_COVERED
    );
    // A push after this UPDATE took its snapshot queued the same extraction, and the one put back hits the unique index.
    // Go again: the new snapshot sees it, and that one stays failed
    let res = loop {
        match sqlx::query(&sql)
            .bind(scope.kind)
            .bind(scope.failed_since)
            .bind(scope.kb_id)
            .execute(&mut *tx)
            .await
        {
            Err(e)
                if matches!(
                    e.as_database_error().and_then(|d| d.constraint()),
                    Some(
                        "jobs_one_queued_extraction_per_proposal"
                            | "jobs_one_queued_statements_extraction"
                    )
                ) =>
            {
                tx = pool.begin().await?
            }
            res => break res?,
        }
    };
    let count = res.rows_affected();
    if count > 0 {
        notify_worker_tx(&mut tx).await?;
    }
    tx.commit().await?;
    Ok(count)
}

/// Count of failed items in scope: the settings page's line "N failed tasks"
pub async fn failed_count(pool: &PgPool, kb_id: Option<Uuid>) -> AppResult<i64> {
    let sql = format!(
        "SELECT count(*) FROM jobs j
          WHERE j.status = 'failed' AND ($1::uuid IS NULL OR {})",
        KB_SCOPE.replace("$KB", "$1")
    );
    Ok(sqlx::query_scalar(&sql).bind(kb_id).fetch_one(pool).await?)
}

#[derive(Debug, sqlx::FromRow)]
pub struct QueueDepthRow {
    pub kb_id: Option<Uuid>,
    pub lane: i16,
    pub status: String,
    pub count: i64,
    pub oldest: chrono::DateTime<chrono::Utc>,
}

/// The base a job belongs to, from the ids in its payload. A malformed id places nothing.
///
/// Each id is cast to `uuid` only when it is written the way Postgres writes one (lower case, with
/// hyphens), so every join is a primary-key lookup and matches exactly what `id::text = …` matched.
/// Comparing as text hid the index: every finished job scanned all of `documents` (1.8 s at
/// 448,000 documents) and the queue gauge took 44 s on a 30 s tick.
const BASE_OF_JOB: &str = "COALESCE(k.id, d.kb_id, s.kb_id)";
const BASE_OF_JOB_JOINS: &str = concat!(
    "LEFT JOIN knowledge_bases k ON k.id = CASE WHEN j.payload->>'kb_id' ~ ",
    "'^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' ",
    "THEN (j.payload->>'kb_id')::uuid END ",
    "LEFT JOIN documents d ON d.id = CASE WHEN j.payload->>'document_id' ~ ",
    "'^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' ",
    "THEN (j.payload->>'document_id')::uuid END ",
    "LEFT JOIN sources s ON s.id = CASE WHEN j.payload->>'source_id' ~ ",
    "'^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' ",
    "THEN (j.payload->>'source_id')::uuid END"
);

/// Queued and running jobs counted per base, lane and status in one query.
pub async fn queue_depth_by_base(pool: &PgPool) -> AppResult<Vec<QueueDepthRow>> {
    let sql = format!(
        "SELECT {BASE_OF_JOB} AS kb_id,
                job_priority(j.kind) AS lane, j.status, count(*) AS count,
                min(j.run_at) AS oldest
           FROM jobs j
           {BASE_OF_JOB_JOINS}
          WHERE j.status = 'running' OR (j.status = 'queued' AND j.run_at <= now())
          GROUP BY 1, 2, 3"
    );
    Ok(sqlx::query_as(&sql).fetch_all(pool).await?)
}

/// One kind of job a base still has to do.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, sqlx::FromRow)]
pub struct PendingKind {
    pub kind: String,
    /// Queued and due: a worker takes it as soon as one is free
    pub queued: i64,
    /// Queued for later (`run_at` in the future): a retry after a failure, or work put off
    pub scheduled: i64,
    pub running: i64,
    /// The earliest `run_at` among them
    pub oldest: chrono::DateTime<chrono::Utc>,
}

/// The statement [`pending_by_kind`] runs, `$1` = the base.
fn pending_by_kind_sql() -> String {
    format!(
        "SELECT j.kind,
                count(*) FILTER (WHERE j.status = 'queued' AND j.run_at <= now()) AS queued,
                count(*) FILTER (WHERE j.status = 'queued' AND j.run_at > now()) AS scheduled,
                count(*) FILTER (WHERE j.status = 'running') AS running,
                min(j.run_at) AS oldest
           FROM jobs j
           {BASE_OF_JOB_JOINS}
          WHERE j.status IN ('queued', 'running') AND {BASE_OF_JOB} = $1
          GROUP BY j.kind
          ORDER BY j.kind"
    )
}

/// The jobs one base still has queued or running, counted per kind (RC-072). A job is placed in its base by the
/// rule [`queue_depth_by_base`] uses. Unlike that gauge it also counts a queued job whose `run_at` is still ahead
/// (`scheduled`): for "is this base done" a retry that waits is work that is not done.
///
/// It reads only rows that are queued or running, through `jobs_pending_kind_stripped_payload_idx` (9015, partial
/// on those two statuses), and finds each one's base by primary key, as the gauge does every 30 seconds for all
/// bases. Finished rows, which are nearly all of `jobs`, are not read.
pub async fn pending_by_kind(pool: &PgPool, kb_id: Uuid) -> AppResult<Vec<PendingKind>> {
    Ok(sqlx::query_as(&pending_by_kind_sql())
        .bind(kb_id)
        .fetch_all(pool)
        .await?)
}

/// The statement [`base_of`] runs: the payload is `$1`.
fn base_of_sql() -> String {
    format!("SELECT {BASE_OF_JOB} FROM (SELECT $1::jsonb AS payload) j {BASE_OF_JOB_JOINS}")
}

/// The base one finished job belongs to, by the rule `queue_depth_by_base` uses.
pub async fn base_of(pool: &PgPool, job: &Job) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar(&base_of_sql())
        .bind(&job.payload)
        .fetch_one(pool)
        .await?)
}

/// What one task looks like right now, for the question "did the thing I just queued finish?" (0051).
#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow)]
pub struct JobStatus {
    pub id: i64,
    pub kind: String,
    pub status: String,
    pub attempts: i32,
    pub max_attempts: i32,
    pub last_error: Option<String>,
    pub run_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Read a task by id, **and only if it belongs to this library**. Authorization follows the library: whoever can see the library can see
/// its tasks; a task id from another library, even if guessed correctly, returns only None, and answers 404 just like an invisible document.
pub async fn status_in_kb(pool: &PgPool, kb_id: Uuid, id: i64) -> AppResult<Option<JobStatus>> {
    let sql = format!(
        "SELECT j.id, j.kind, j.status, j.attempts, j.max_attempts, j.last_error, j.run_at, j.updated_at
           FROM jobs j WHERE j.id = $1 AND {}",
        KB_SCOPE.replace("$KB", "$2")
    );
    Ok(sqlx::query_as(&sql)
        .bind(id)
        .bind(kb_id)
        .fetch_optional(pool)
        .await?)
}

/// The jobs of a base running or queued right now (task 18: the ontology page's “what runs in the background” note).
/// The same base boundary as [`status_in_kb`]: a job whose payload kb_id does not match the base is not counted.
#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow)]
pub struct ActiveJob {
    pub kind: String,
    pub status: String,
    pub locked_at: Option<chrono::DateTime<chrono::Utc>>,
}

pub async fn active_in_kb(pool: &PgPool, kb_id: Uuid) -> AppResult<Vec<ActiveJob>> {
    let sql = format!(
        "SELECT j.kind, j.status, j.locked_at
           FROM jobs j
          WHERE j.status IN ('queued', 'running') AND {}",
        KB_SCOPE.replace("$KB", "$1")
    );
    Ok(sqlx::query_as(&sql).bind(kb_id).fetch_all(pool).await?)
}

/// Which queued tasks a claim looks at
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaimFrom {
    /// every lane, the lowest `job_priority` first
    Any,
    /// only tasks of this `job_priority` (0, 1 or 2)
    Lane(u8),
    /// only the short tasks of lane 2 ([`QUICK_KINDS`]), for the kept slot long model work may not take (RC-059)
    Quick,
}

/// A claimed task and its lane (`job_priority`), so the worker gives the slot back to the right count
#[derive(Debug, sqlx::FromRow)]
struct Claimed {
    #[sqlx(flatten)]
    job: Job,
    lane: i16,
}

/// The lanes of `job_priority`: 0 intake without the chat model, 1 time resolution and pushed statements, 2 model work and the rest
const LANES: usize = 3;

/// Regular slots kept for each of lanes 1 and 2 (RC-030): one in eight of the target concurrency, rounded down, so a worker with fewer than
/// eight slots keeps the plain priority order. Lane 0 keeps the rest and the [`NO_CHAT_LANE`] on top. Without it a lane-0 flood (lore-tests
/// uploads fill lane 0 all day) left lanes 1 and 2 with no slot at all: on 3 Dec model work had waited about 24.6 hours.
fn kept_for_later_lanes(cap: usize) -> usize {
    cap / 8
}

/// The lane the next regular claim is kept for: of lanes 1 and 2 that run fewer tasks than they keep, the one that runs fewer (lane 1 on a tie),
/// so both move on even when memory or connections allow fewer tasks than the target. `None` claims in priority order.
/// Only while lane 0 runs something: a worker that runs nothing (at start, or one task at a time while memory is short) takes lane 0 first, as before
fn kept_lane(cap: usize, running: &[usize; LANES]) -> Option<u8> {
    if running[0] == 0 {
        return None;
    }
    let kept = kept_for_later_lanes(cap);
    (1..LANES as u8)
        .filter(|&lane| running[lane as usize] < kept)
        .min_by_key(|&lane| running[lane as usize])
}

/// `reattest_facts` tasks one worker runs at the same time (RC-040). Each recomputes the witnesses of a few hundred facts with large `UPDATE`s
/// over `fact_evidence` that read mostly from disk. On 8 Dec 18 of them ran at once (and 14 more left over from the replaced process), every one
/// waiting on `DataFileRead`/`BufferIO`, and the interactive reads behind them took 10 to 30 seconds. Above this count a claim skips them, so other
/// work and the reads keep most of the disk; the backlog drains more slowly in return.
pub const REATTEST_AT_ONCE: usize = 4;

const REATTEST_KIND: &str = "reattest_facts";

/// The narrowing a delete or a restore queues (RC-050). It reads the same evidence a `reattest_facts` task does and locks the same
/// timelines, so it counts toward [`REATTEST_AT_ONCE`] with it: a cleanup that queues one narrowing per deleted document would otherwise
/// fill every regular slot with narrowings waiting on one another's timelines, and work of other kinds could not be claimed.
const NARROW_REATTEST_KIND: &str = "narrow_reattest";

/// Lane-2 kinds that take seconds where the rest of lane 2 (model work: `govern`, `align_types`, `propose_ontology`, `errata_review`, ...)
/// takes minutes (RC-059). Measured on the internal cluster over the 24 hours to 11 Dec 2026 16:00 UTC, 95th percentile of the run time:
/// `reattest_facts` 25 s (12,949 runs), `cleanup_missing` 46 s (955); `govern` 575 s, `align_types` 394 s, `errata_review` 366 s,
/// `propose_ontology` 310 s. `narrow_reattest` does the work of a `reattest_facts` task (RC-050).
const QUICK_KINDS: [&str; 3] = [REATTEST_KIND, NARROW_REATTEST_KIND, "cleanup_missing"];

/// Whether a task of `kind` is one of [`QUICK_KINDS`].
fn is_quick(kind: &str) -> bool {
    QUICK_KINDS.contains(&kind)
}

/// What a regular claim for lane 2 looks at, given how many lane-2 tasks run and how many of them are quick (RC-059). While lane 2 keeps at
/// least two slots and long tasks already hold all but one of them, the last one is for quick tasks only: on 11 Dec 2026 the five slots kept
/// for lane 2 were held for minutes at a time by model work (one `align_types` run for three hours), and `reattest_facts` tasks of a few
/// seconds waited up to 14 minutes behind a lane-0 delivery. With one kept slot there is nothing to split: long work keeps it, as before,
/// so model work cannot be left without a slot again (RC-030).
fn lane_two_claim(kept: usize, running: usize, quick: usize) -> ClaimFrom {
    if kept >= 2 && running.saturating_sub(quick) >= kept - 1 {
        ClaimFrom::Quick
    } else {
        ClaimFrom::Lane(2)
    }
}

/// Whether a regular claim tries quick tasks first (RC-059): while lane 0 runs something, no quick task runs, and long tasks already hold
/// all but one of the slots kept for lane 2, or more. Lane 2 may hold more than it keeps (tasks it took in priority order before a delivery
/// came); without this a quick task would wait for one of them to end, as the next free slot goes to the delivery
fn quick_owed(kept: usize, running: &[usize; LANES], quick: usize) -> bool {
    running[0] > 0 && kept >= 2 && quick == 0 && running[2] >= kept - 1
}

/// What a regular claim for `lane` (1 or 2) looks at
fn kept_claim(lane: u8, kept: usize, running: &[usize; LANES], quick: usize) -> ClaimFrom {
    if lane == 2 {
        lane_two_claim(kept, running[2], quick)
    } else {
        ClaimFrom::Lane(lane)
    }
}

/// Whether a task of `kind` counts toward [`REATTEST_AT_ONCE`].
fn counts_as_reattest(kind: &str) -> bool {
    kind == REATTEST_KIND || kind == NARROW_REATTEST_KIND
}

/// Claim one due task; return None if there is none.
///
/// Tasks that do not call the chat model are queued first (`job_priority`, migration 0116, #1300): synchronous and document-ingest work, a few seconds
/// of work, should not wait behind hundreds of earlier extractions. [`ClaimFrom::Lane`] claims from one lane only: lane 0 for the reserved
/// no-chat lane, lanes 1 and 2 for the slots kept for them (RC-030). `reattest_full`: [`REATTEST_AT_ONCE`] `reattest_facts` tasks already run,
/// so the claim passes over that kind (RC-040)
async fn claim_one(
    pool: &PgPool,
    from: ClaimFrom,
    reattest_full: bool,
) -> AppResult<Option<Claimed>> {
    let job = sqlx::query_as(&claim_sql(from, reattest_full))
        .fetch_optional(pool)
        .await?;
    Ok(job)
}

/// The claim statement of [`claim_one`]
fn claim_sql(from: ClaimFrom, reattest_full: bool) -> String {
    // Written as a literal rather than a bound parameter: this makes it an index condition, so the scan stops at the end of that priority; a bound parameter can only
    // filter row by row, and when model tasks pile up to tens of thousands, after the regular slots fill up it would scan them all every 200ms
    let only = match from {
        ClaimFrom::Any => String::new(),
        ClaimFrom::Lane(lane) => format!("AND job_priority(kind) = {lane}"),
        ClaimFrom::Quick => return quick_claim_sql(reattest_full),
    };
    // A literal too: it matches the predicate of `jobs_priority_claim_other_than_reattest_idx` (9024), so the claim reads only the other kinds.
    // The `id` at the end of the order is in that index and not in `jobs_priority_claim_idx`: the planner cannot tell how many reattest tasks
    // queue ahead, and with the same order both indexes look equally cheap, so without it the choice flips with the statistics
    let (skip, then_id) = if reattest_full {
        // Two conditions, not `NOT IN`: the first is the index predicate word for word, so the planner still proves the partial index applies
        (
            "AND kind <> 'reattest_facts' AND kind <> 'narrow_reattest'",
            ", id",
        )
    } else {
        ("", "")
    };
    format!(
        "UPDATE jobs SET status = 'running', locked_at = now(),
                attempts = attempts + 1, updated_at = now()
         WHERE id = (
             SELECT id FROM jobs
             WHERE status = 'queued' AND run_at <= now() {only} {skip}
             ORDER BY job_priority(kind), run_at{then_id}
             FOR UPDATE SKIP LOCKED
             LIMIT 1
         )
         RETURNING id, kind, payload, attempts, max_attempts, locked_at, job_priority(kind) AS lane"
    )
}

/// The claim statement for [`ClaimFrom::Quick`]: the earliest due task of each quick kind, read through `jobs_quick_claim_idx` (9032) by
/// kind, then the earliest of those. One scan over the kinds together would read every lane-2 task queued ahead of them, and model work
/// and extractions queue per document. While the reattest share is full only `cleanup_missing` is read
fn quick_claim_sql(reattest_full: bool) -> String {
    let branches: Vec<String> = QUICK_KINDS
        .iter()
        .filter(|kind| !(reattest_full && counts_as_reattest(kind)))
        .map(|kind| {
            // Wrapped once more: a UNION input may not lock rows itself, a subquery in its FROM may
            format!(
                "SELECT * FROM (SELECT id, run_at FROM jobs
                   WHERE status = 'queued' AND kind = '{kind}' AND run_at <= now()
                   ORDER BY run_at, id
                   FOR UPDATE SKIP LOCKED
                   LIMIT 1) {}",
                kind.replace(' ', "_")
            )
        })
        .collect();
    format!(
        "UPDATE jobs SET status = 'running', locked_at = now(),
                attempts = attempts + 1, updated_at = now()
         WHERE id = (
             SELECT id FROM ({}) due
             ORDER BY run_at, id
             LIMIT 1
         )
         RETURNING id, kind, payload, attempts, max_attempts, locked_at, job_priority(kind) AS lane",
        branches.join(" UNION ALL ")
    )
}

/// The next task for a regular slot: first for the lane a slot is kept for, if it has a due task, else in priority order. `quick`: the
/// running tasks of [`QUICK_KINDS`]; the last slot kept for lane 2 takes only those while long tasks hold the others (RC-059)
async fn claim_regular(
    pool: &PgPool,
    cap: usize,
    running: &[usize; LANES],
    quick: usize,
    reattest_full: bool,
) -> AppResult<Option<Claimed>> {
    let kept = kept_for_later_lanes(cap);
    if quick_owed(kept, running, quick) {
        // lane 1's kept slot first, as RC-030 keeps it: the quick slot takes its place ahead of lane 0, not ahead of lane 1
        if running[1] < kept {
            if let Some(claimed) = claim_one(pool, ClaimFrom::Lane(1), reattest_full).await? {
                return Ok(Some(claimed));
            }
        }
        if let Some(claimed) = claim_one(pool, ClaimFrom::Quick, reattest_full).await? {
            return Ok(Some(claimed));
        }
    }
    if let Some(lane) = kept_lane(cap, running) {
        let from = kept_claim(lane, kept, running, quick);
        if let Some(claimed) = claim_one(pool, from, reattest_full).await? {
            return Ok(Some(claimed));
        }
        // the kept lane has nothing due; the other later lane may still be short
        let other = 3 - lane;
        if running[other as usize] < kept {
            let from = kept_claim(other, kept, running, quick);
            if let Some(claimed) = claim_one(pool, from, reattest_full).await? {
                return Ok(Some(claimed));
            }
        }
    }
    claim_one(pool, ClaimFrom::Any, reattest_full).await
}

/// How long to wait before the next retry; `None` = stop here.
///
/// Two reasons to stop here: **the attempts are used up**, or **the handler says this will not get better by retrying**
/// (`utopia_core::Terminal`, see issue #195). The latter did not exist before, so a task whose credits ran out
/// still ran through three backoffs: credits do not regrow in seven minutes, so those three retries just repeated the same
/// error three times and delayed the "failed" that operators should see by seven minutes.
///
/// Rate limiting is the opposite: it is exactly what this backoff serves, since quotas recover by themselves. #176 split the two classes precisely so
/// they could take separate paths, but the retry policy had not caught up at the time.
///
/// Made a pure function so it can be tested: the decision is made here, and the database write only records it.
fn retry_delay(attempts: i32, max_attempts: i32, terminal: bool) -> Option<i64> {
    if terminal || attempts >= max_attempts {
        return None;
    }
    Some(30i64 * i64::from(attempts) * i64::from(attempts))
}

/// The wait in seconds before the next retry when a handler returns `Deferred { retry_in }`. **Independent of the failure count**:
/// this is the key difference between `Deferred` and the default backoff: the default `30s × attempts²` grows as "try once more, maybe it will be better",
/// whereas `Deferred` is "the conditions are not met now, try again after `retry_in`", regardless of which attempt this is.
/// The same wait condition requeued twice gets the same `run_at`
/// offset, with no growing 60s, 120s (#526).
///
/// The longest a task may keep waiting in a row (see `mark_failed`). One hour is enough for a large ontology to be backfilled on a remote embedding model;
/// if it is still not done after that, most likely the backfill job itself is failing, and this extraction should be treated as failed so a person sees it
pub const DEFER_WINDOW_SECS: i64 = 60 * 60;

fn deferred_retry_secs(retry_in: std::time::Duration) -> i64 {
    // Truncate to seconds: the underlying `run_at` is timestamptz, which cannot store sub-second precision, and tens of milliseconds are not worth
    // a float conversion. Round up: waiting one second longer is better than running one second early; the former is harmless, the latter would knock the still-running
    // embedding job back into its lock.
    let secs = retry_in.as_secs_f64().ceil();
    if !secs.is_finite() || secs < 1.0 {
        1
    } else {
        secs as i64
    }
}

/// Telemetry label: the outcome the worker will write back, one of "ok" | "retry" | "failed".
pub fn outcome_label(job: &Job, result: &anyhow::Result<()>) -> &'static str {
    match JobOutcome::of(job, result) {
        JobOutcome::Done => "ok",
        JobOutcome::Failed {
            backoff_secs: None,
            deferred_secs: None,
            ..
        } => "failed",
        JobOutcome::Failed { .. } => "retry",
    }
}

enum JobOutcome {
    Done,
    Failed {
        error: String,
        backoff_secs: Option<i64>,
        deferred_secs: Option<i64>,
        /// The deferral waits behind a lock (`Deferred::behind_lock`): no `DEFER_WINDOW_SECS`
        behind_lock: bool,
    },
}

impl JobOutcome {
    fn of(job: &Job, result: &anyhow::Result<()>) -> Self {
        match result {
            Ok(()) => Self::Done,
            Err(err) => Self::failed(job, err),
        }
    }

    fn failed(job: &Job, err: &anyhow::Error) -> Self {
        let terminal = utopia_core::is_terminal(err);
        // Terminal first; result write-back retries use the same classification and the full original error text.
        let deferred_secs = if terminal {
            None
        } else {
            utopia_core::is_deferred(err).map(deferred_retry_secs)
        };
        Self::Failed {
            error: format!("{err:#}"),
            backoff_secs: retry_delay(job.attempts, job.max_attempts, terminal),
            deferred_secs,
            behind_lock: deferred_secs.is_some() && utopia_core::is_deferred_behind_lock(err),
        }
    }
}

/// Some(label) = the result of this write ("ok", "retry", "failed"); None = already finished or the claim went stale, nothing written. Either way, this write-back ends.
async fn persist_outcome(
    pool: &PgPool,
    job: &Job,
    outcome: &JobOutcome,
    completed_at: DateTime<Utc>,
) -> AppResult<Option<&'static str>> {
    let JobOutcome::Failed {
        error,
        backoff_secs,
        deferred_secs,
        behind_lock,
    } = outcome
    else {
        // On success, clear the previous error, so a task showing done does not still carry a failure reason.
        let res = sqlx::query(
            "UPDATE jobs SET status = 'done', last_error = NULL, updated_at = now()
             WHERE id = $1 AND status = 'running' AND locked_at = $2",
        )
        .bind(job.id)
        .bind(job.locked_at)
        .execute(pool)
        .await?;
        return Ok((res.rows_affected() > 0).then_some("ok"));
    };

    if let Some(secs) = deferred_secs {
        // Deferred gives back the attempts consumed by claiming; only once the wait window is exhausted does the normal failure budget apply.
        // The wait window and next run time are fixed when the handler finishes, and do not slide with write-back retries.
        // An extract_document whose attempts go back to 0 would collide with `jobs_one_queued_extraction_per_proposal`
        // if the same one is already queued; extraction is never Deferred, and if it ever is, this has to guard first.
        // A wait behind a lock has no window ($6 NULL): the lock ends with the live transaction that holds it.
        let res = sqlx::query(
            "UPDATE jobs SET status = 'queued', last_error = $2,
                    attempts = GREATEST(0, attempts - 1),
                    run_at = $4::timestamptz + make_interval(secs => $5::float8),
                    payload = payload || jsonb_build_object('deferred_since',
                        COALESCE(payload->>'deferred_since', $4::timestamptz::text)),
                    updated_at = now()
             WHERE id = $1 AND status = 'running' AND locked_at = $3
               AND ($6::float8 IS NULL
                    OR COALESCE((payload->>'deferred_since')::timestamptz, $4)
                       > $4 - make_interval(secs => $6::float8))",
        )
        .bind(job.id)
        .bind(error)
        .bind(job.locked_at)
        .bind(completed_at)
        .bind(*secs as f64)
        .bind((!behind_lock).then_some(DEFER_WINDOW_SECS as f64))
        .execute(pool)
        .await?;
        if res.rows_affected() > 0 {
            return Ok(Some("retry"));
        }
        // Zero rows may also mean a stale claim; the normal failure branch keeps the same guard and must not overwrite a new execution.
    }

    let (status, label) = if backoff_secs.is_some() {
        ("queued", "retry")
    } else {
        ("failed", "failed")
    };
    let mut tx = pool.begin().await?;
    let res = sqlx::query(
        "UPDATE jobs SET status = $3, last_error = $4,
                run_at = CASE WHEN $5::float8 IS NULL THEN run_at
                    ELSE $6::timestamptz + make_interval(secs => $5::float8) END,
                updated_at = now()
         WHERE id = $1 AND status = 'running' AND locked_at = $2",
    )
    .bind(job.id)
    .bind(job.locked_at)
    .bind(status)
    .bind(error)
    .bind(backoff_secs.map(|secs| secs as f64))
    .bind(completed_at)
    .execute(&mut *tx)
    .await?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    // When an extraction fails, the document's status follows the decision made here (#1581): if it will be retried it stays queued with this error,
    // and only when it will not run again is it failed. The handler cannot write it itself: it does not know whether this is the last attempt, and Terminal is
    // attached only after it returns. It used to write failed on any failure, and a client seeing failed could not tell whether another attempt was coming
    if EXTRACTION_KINDS.contains(&job.kind.as_str()) {
        if let Some(document_id) = job
            .payload
            .get("document_id")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<Uuid>().ok())
        {
            sqlx::query(
                "UPDATE documents SET graph_status = $2, graph_error = $3, updated_at = now()
                 WHERE id = $1",
            )
            .bind(document_id)
            .bind(status)
            .bind(error)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(Some(label))
}

/// The single write-back entry point for integration tests; in the worker, persist_with_retry writes back after the result is saved.
#[doc(hidden)]
pub async fn mark_failed(pool: &PgPool, job: &Job, err: &anyhow::Error) -> AppResult<()> {
    persist_outcome(pool, job, &JobOutcome::failed(job, err), Utc::now()).await?;
    Ok(())
}

async fn persist_with_retry(
    pool: &PgPool,
    job: &Job,
    outcome: &JobOutcome,
    completed_at: DateTime<Utc>,
) -> Option<&'static str> {
    let mut delay = Duration::from_secs(1);
    loop {
        if pool.is_closed() {
            tracing::warn!(
                job_id = job.id,
                "数据库连接池已关闭，未确认的任务留待启动回收"
            );
            return None;
        }
        let result = tokio::select! {
            _ = pool.close_event() => {
                tracing::warn!(job_id = job.id, "database connection pool closed, unacknowledged jobs left for startup recovery");
                return None;
            }
            result = persist_outcome(pool, job, outcome, completed_at) => result,
        };
        match result {
            Ok(written) => {
                if written.is_none() {
                    tracing::debug!(
                        job_id = job.id,
                        claimed_at = %job.locked_at,
                        "任务已结束或领取已失效，停止写回旧结果"
                    );
                }
                return written;
            }
            Err(e) => {
                tracing::error!(job_id = job.id, error = %e, retry_in_secs = delay.as_secs(), "failed to write back job status, will retry the same result");
            }
        }
        tokio::select! {
            _ = pool.close_event() => {}
            _ = tokio::time::sleep(delay) => {}
        }
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

/// Retention period for completed tasks. Previously done rows were never deleted: the internal cluster accumulated 2.5 million rows, 924 MB,
/// and every jobs query was paying for them. failed rows are not deleted, because `requeue_failed` reads them.
const DONE_JOB_RETENTION: Duration = Duration::from_secs(14 * 24 * 3600);

/// Interval for cleaning up completed tasks.
const DONE_JOB_PRUNE_EVERY: Duration = Duration::from_secs(3600);

/// Maximum rows deleted per DELETE statement: each batch is its own short statement, no long transaction.
const PRUNE_BATCH: i64 = 5000;

/// Delete done tasks whose `updated_at` is older than the retention period; return the total deleted.
pub async fn prune_done(pool: &PgPool, older_than: Duration) -> AppResult<u64> {
    let cutoff = Utc::now() - older_than;
    let mut total = 0u64;
    loop {
        let deleted = sqlx::query(
            "DELETE FROM jobs WHERE id IN (
                 SELECT id FROM jobs WHERE status = 'done' AND updated_at < $1
                 ORDER BY id LIMIT $2)",
        )
        .bind(cutoff)
        .bind(PRUNE_BATCH)
        .execute(pool)
        .await?
        .rows_affected();
        total += deleted;
        if deleted < PRUNE_BATCH as u64 {
            return Ok(total);
        }
        tokio::task::yield_now().await;
    }
}

/// After the regular slots are fully occupied, how many more tasks that do not call the chat model can still be claimed (#1300).
///
/// Sorting alone is not enough: extraction holds a worker slot even while waiting for model permission. On a local model the slots are often filled by
/// extractions waiting for permission, so the highest-priority synchronous task can only wait until one extraction finishes. These reserved slots are for tasks with `job_priority` 0 only,
/// so `worker_concurrency` governs everything else, plus at most two more running at once
pub const NO_CHAT_LANE: usize = 2;

/// The container's memory, as the orchestrator counts it: the working set against the limit at which it gets killed
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct MemoryUse {
    pub working_set_bytes: u64,
    pub limit_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Headroom {
    pub max_connections: u32,
    pub free_connections: u32,
    pub memory: Option<MemoryUse>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    Connections { free: u32 },
    Memory(MemoryUse),
}

/// Below this many free connections, stop claiming: they are left for the API and jobs already running
const MIN_FREE_CONNECTIONS: u32 = 2;
/// After a pause, resume only when free connections are back to this many: one above the pause line, so a reading hovering at the line does not stop and start
const RESUME_FREE_CONNECTIONS: u32 = 3;
/// Stop claiming when the working set is above this percentage of the limit
const MAX_MEMORY_PERCENT: u128 = 85;
/// After a pause, resume only when the working set is below this percentage of the limit
const RESUME_MEMORY_PERCENT: u128 = 80;

/// Whether the worker may claim one more job. When `paused`, the two resume lines apply (stricter), otherwise the pause lines.
/// The connection listening for notifications always holds one of the pool's, so the free count asked for is at most the pool size minus one:
/// in a pool of two connections one free is enough, or it could never claim. With the memory limit unknown (`None`) there is no memory gate
pub fn may_claim(paused: bool, headroom: Headroom) -> Result<(), PauseReason> {
    let (free_needed, memory_percent) = match paused {
        false => (MIN_FREE_CONNECTIONS, MAX_MEMORY_PERCENT),
        true => (RESUME_FREE_CONNECTIONS, RESUME_MEMORY_PERCENT),
    };
    if headroom.free_connections < free_needed.min(headroom.max_connections.saturating_sub(1)) {
        return Err(PauseReason::Connections {
            free: headroom.free_connections,
        });
    }
    match headroom.memory {
        Some(memory)
            if memory.limit_bytes > 0
                && u128::from(memory.working_set_bytes) * 100
                    > u128::from(memory.limit_bytes) * memory_percent =>
        {
            Err(PauseReason::Memory(memory))
        }
        _ => Ok(()),
    }
}

/// When memory is short, a worker with no job in hand still claims one: the memory is held elsewhere, waiting would never end, and the queue would freeze
fn pause_for(shortage: Option<PauseReason>, jobs_running: usize) -> Option<PauseReason> {
    match shortage {
        Some(PauseReason::Memory(_)) if jobs_running == 0 => None,
        other => other,
    }
}

/// Connections the pool can still give: the idle ones, plus those not opened yet
pub fn free_connections(pool: &PgPool) -> u32 {
    pool.options()
        .get_max_connections()
        .saturating_sub(pool.size())
        .saturating_add(pool.num_idle() as u32)
}

/// The most jobs the worker runs on its regular slots (RC-051): the configured concurrency, but never more than the pool can serve
/// while it keeps [`MIN_FREE_CONNECTIONS`] for the API and the [`NO_CHAT_LANE`] slots run on top. At least one.
///
/// `worker_concurrency` defaults to 64 and the internal cluster's pool has 44 connections: unclamped, the worker could hold more jobs
/// than the pool has connections, and the headroom gate was the only thing between them.
pub fn claim_cap(concurrency: usize, max_connections: u32) -> usize {
    let reserved = MIN_FREE_CONNECTIONS as usize + NO_CHAT_LANE;
    let room = (max_connections as usize).saturating_sub(reserved);
    concurrency.min(room).max(1)
}

/// While claiming stays paused, how often the worker says so again (RC-051). The pause and the resume are logged when they happen; without
/// this line a pause that never ends looks like a quiet worker.
pub const STILL_PAUSED_EVERY: Duration = Duration::from_secs(60);

/// A pause for connections this long is checked against the pool itself, not only its counters (RC-051).
pub const PROBE_AFTER: Duration = Duration::from_secs(30);

/// At most one pool check per this interval while paused.
pub const PROBE_EVERY: Duration = Duration::from_secs(5);

/// How long one pool check waits for a connection.
pub const PROBE_WAIT: Duration = Duration::from_secs(2);

/// How long the worker waits for an aborted handler to be dropped before it gives the slot back anyway.
const ABORT_WAIT: Duration = Duration::from_secs(10);

/// Whether the "still paused" line is due: [`STILL_PAUSED_EVERY`] has passed since the pause, or since that line, was last logged.
pub fn still_paused_report_due(last_report: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_report) >= STILL_PAUSED_EVERY
}

/// Whether a pause for connections should be checked against the pool with a real acquire (RC-051).
///
/// The counters behind [`free_connections`] can stay at zero while the database has few backends for the app: on 2026-12-10 they
/// did for six and a half hours, and the worker claimed nothing. A check is due when nothing of ours is running (then the connections
/// are held elsewhere, and only the pool can say whether one is free) or when the pause has lasted `probe_after` ([`PROBE_AFTER`]),
/// and at most once per [`PROBE_EVERY`].
pub fn should_probe(
    jobs_running: usize,
    paused_for: Duration,
    probe_after: Duration,
    since_last_probe: Option<Duration>,
) -> bool {
    (jobs_running == 0 || paused_for >= probe_after)
        && since_last_probe.is_none_or(|since| since >= PROBE_EVERY)
}

/// Whether the pool hands out a connection within `wait`. The connection goes straight back to the pool.
async fn pool_hands_out_a_connection(pool: &PgPool, wait: Duration) -> bool {
    matches!(tokio::time::timeout(wait, pool.acquire()).await, Ok(Ok(_)))
}

/// How long one job of `kind` may run before the worker stops it (RC-051).
///
/// On the limit the worker aborts the handler's task, if [`aborts_at_time_limit`] allows it for the kind: its future is dropped, so
/// a connection it holds goes back to the pool and a transaction it has open rolls back. The job is recorded as failed with "job
/// exceeded its time limit of N s", and the ordinary backoff and attempt budget apply. The limit is only there to free a future that hangs, which would otherwise hold its slot until
/// the process ends. It is not a speed target: a limit below a job's real run time would stop that job on every attempt, so it would
/// never finish. Every limit is therefore far above the longest run seen:
///
/// - 24 h for `materialize_typed`, and for `align_phrases`, which ends with the same full recompute. On the largest base that
///   recompute currently runs for more than 8 h, most of it in the source cleanup; until that step is faster, nothing shorter is safe.
/// - 12 h for the other work over a whole base or source: inference runs, the vector index build, reattest and its compaction,
///   cleanup and retention, and a source sync, whose first run reads the whole source.
/// - 6 h for everything else: model work (an extraction of a large document makes many model calls and waits for model permits)
///   and per-document intake.
pub fn time_limit_for(kind: &str) -> Duration {
    const HOUR: u64 = 60 * 60;
    match kind {
        "materialize_typed" | "align_phrases" => Duration::from_secs(24 * HOUR),
        "materialize_inferences"
        | "build_vector_index"
        | "reattest_facts"
        | "compact_reattest_facts"
        | "cleanup_missing"
        | "prune_superseded"
        | "sync_source" => Duration::from_secs(12 * HOUR),
        _ => Duration::from_secs(6 * HOUR),
    }
}

/// Whether the worker may abort a job of `kind` at its time limit (RC-051). Otherwise it logs "job over its time limit" once and lets
/// the job run on.
///
/// Dropping a handler's future rolls back its open transaction, but not what it set up outside one, which only its handler undoes: a
/// session advisory lock stays held on the pooled connection (every later run of the base would skip as "already running"), and a
/// status row set before the work stays `running` or in progress until the next start. So only kinds checked to leave neither behind
/// are aborted; every other kind, and any kind added later, is left running:
/// - `materialize_typed`: the recompute is one transaction under a transaction-level try-lock, and the provenance copy commits batch by
///   batch, which a later run takes up again (RC-019);
/// - `materialize_inferences`: a run whose caller is gone writes nothing (RC-041), and what it sets before (`last_inference_at`) is a
///   timestamp, not a status;
/// - `reattest_facts`: one transaction under transaction-level timeline locks, then one atomic enqueue, which a second attempt always
///   repeats (RC-033).
pub fn aborts_at_time_limit(kind: &str) -> bool {
    ABORTED_AT_LIMIT.contains(&kind)
}

/// The kinds [`aborts_at_time_limit`] aborts.
const ABORTED_AT_LIMIT: [&str; 3] = [
    "materialize_typed",
    "materialize_inferences",
    "reattest_facts",
];

/// What the claim loop sees, shared with telemetry (RC-051): the jobs running on the regular slots and on the reserved lane, and
/// since when claiming has been paused.
#[derive(Debug, Clone, Default)]
pub struct WorkerGauges {
    /// Jobs running on the regular slots
    pub running: Arc<AtomicUsize>,
    /// Jobs running on the [`NO_CHAT_LANE`] slots
    pub in_lane: Arc<AtomicUsize>,
    /// When claiming paused, in Unix milliseconds; 0 while the worker claims
    pub paused_since_ms: Arc<AtomicI64>,
    /// Jobs that ran past their time limit and were left running, since the worker started
    pub over_limit: Arc<AtomicUsize>,
}

impl WorkerGauges {
    /// How long claiming has been paused at `now`; `None` while the worker claims.
    pub fn paused_for(&self, now: DateTime<Utc>) -> Option<Duration> {
        let since = self.paused_since_ms.load(Ordering::Relaxed);
        if since == 0 {
            return None;
        }
        let millis = now.timestamp_millis().saturating_sub(since).max(0);
        Some(Duration::from_millis(millis as u64))
    }

    fn set_paused(&self, paused: bool) {
        let since = if paused {
            Utc::now().timestamp_millis().max(1)
        } else {
            0
        };
        self.paused_since_ms.store(since, Ordering::Relaxed);
    }
}

/// The seams and shared state of [`run_worker_with`]. [`Default`] is what production runs.
#[derive(Clone)]
pub struct WorkerOptions {
    /// The time limit of one job by its kind ([`time_limit_for`]); tests inject a short one
    pub time_limit: fn(&str) -> Duration,
    /// How long a pause for connections lasts, while jobs run, before the pool is checked ([`PROBE_AFTER`]); tests inject a short one
    pub probe_after: Duration,
    /// The free connections the headroom gate reads ([`free_connections`]); tests inject counters that are wrong
    pub free_connections: fn(&PgPool) -> u32,
    /// What the claim loop sees, for metrics
    pub gauges: WorkerGauges,
}

impl Default for WorkerOptions {
    fn default() -> Self {
        Self {
            time_limit: time_limit_for,
            probe_after: PROBE_AFTER,
            free_connections,
            gauges: WorkerGauges::default(),
        }
    }
}

/// A pause of claiming that is still going on: when it began and when it was last logged.
#[derive(Debug, Clone, Copy)]
struct Paused {
    since: Instant,
    reported: Instant,
}

/// Put the jobs still marked running at start back in the queue, or fail the ones that have used their attempts (RC-025).
///
/// The claim counts an attempt, but a job that kills the process never reaches the failure branch that compares attempts with
/// the budget. Requeued without that check, such a job is claimed again on every start: on 2026-12-02 seven inference runs of
/// one base reached 18 attempts with a budget of 3 and killed the pod 10 times. Returns (requeued, failed).
///
/// What the handler of a job given up here would have closed on its own error, the reclaim closes instead:
/// - a source sync: its open sync runs, and, unless another sync of the source is queued, the source's status, as a failed
///   sync at this time (so the scheduler, which skips a running source, takes it up again after its interval, not at once);
///   the checkpoint is left as it was;
/// - an extraction: its document's graph status, unless another extraction of the document is queued;
/// - a processing (`process_document`): its document's status, unless another processing of it is queued.
///
/// A payload whose id is not a UUID only skips that closing; the job itself is still failed or queued.
pub(crate) async fn reclaim_orphans(pool: &PgPool) -> AppResult<(i64, i64)> {
    Ok(sqlx::query_as(
        "WITH reclaimed AS (
             UPDATE jobs
                SET status = CASE WHEN attempts >= max_attempts THEN 'failed' ELSE 'queued' END,
                    last_error = CASE WHEN attempts >= max_attempts
                        THEN format('the process stopped while this job ran, on attempt %s of %s; not taken up again',
                                    attempts, max_attempts)
                        ELSE last_error END,
                    locked_at = NULL, updated_at = now()
              WHERE status = 'running'
          RETURNING id, kind, payload, status, last_error),
         -- a sync job given up here, per source
         failed_syncs AS (
             SELECT DISTINCT ON (r.payload->>'source_id') (r.payload->>'source_id')::uuid AS source_id, r.last_error
               FROM reclaimed r
              WHERE r.kind = 'sync_source' AND r.status = 'failed' AND r.payload->>'source_id' ~ '^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$'
              ORDER BY r.payload->>'source_id', r.id
         ),
         -- of those, the sources no other sync is queued for (queued before, or requeued here): a queued sync sets their status itself
         stopped_syncs AS (
             SELECT f.* FROM failed_syncs f
              WHERE NOT EXISTS (SELECT 1 FROM jobs j
                                 WHERE j.kind = 'sync_source' AND j.status = 'queued'
                                   AND j.payload->>'source_id' = f.source_id::text)
                AND NOT EXISTS (SELECT 1 FROM reclaimed q
                                 WHERE q.kind = 'sync_source' AND q.status = 'queued'
                                   AND q.payload->>'source_id' = f.source_id::text)
         ),
         -- recorded as a failed sync now, as `finish_sync` records one, so the source is due again after its interval
         -- rather than at once; the checkpoint is left as it was
         released AS (
             UPDATE sources s SET last_sync_status = 'failed', last_sync_error = st.last_error, last_sync_at = now()
               FROM stopped_syncs st
              WHERE s.id = st.source_id AND s.last_sync_status IN ('queued', 'running')
          RETURNING s.id),
         -- every run still open for such a source belonged to a process that is gone; a queued sync opens a run of its own
         closed_runs AS (
             UPDATE source_sync_runs ru SET finished_at = now(), status = 'failed', error = f.last_error
               FROM failed_syncs f
              WHERE ru.source_id = f.source_id AND ru.status = 'running'
          RETURNING ru.id),
         -- an extraction given up here, per document, unless another extraction of it is queued
         stopped_extractions AS (
             SELECT DISTINCT ON (r.payload->>'document_id') (r.payload->>'document_id')::uuid AS document_id, r.last_error
               FROM reclaimed r
              WHERE r.kind IN ('extract_document', 'extract_statements') AND r.status = 'failed'
                AND r.payload->>'document_id' ~ '^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$'
                AND NOT EXISTS (SELECT 1 FROM jobs j
                                 WHERE j.kind IN ('extract_document', 'extract_statements') AND j.status = 'queued'
                                   AND j.payload->>'document_id' = r.payload->>'document_id')
                AND NOT EXISTS (SELECT 1 FROM reclaimed q
                                 WHERE q.kind IN ('extract_document', 'extract_statements') AND q.status = 'queued'
                                   AND q.payload->>'document_id' = r.payload->>'document_id')
              ORDER BY r.payload->>'document_id', r.id
         ),
         -- a processing (parse, index, embed) given up here, per document, unless another processing of it is queued
         stopped_processing AS (
             SELECT DISTINCT ON (r.payload->>'document_id') (r.payload->>'document_id')::uuid AS document_id, r.last_error
               FROM reclaimed r
              WHERE r.kind = 'process_document' AND r.status = 'failed'
                AND r.payload->>'document_id' ~ '^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$'
                AND NOT EXISTS (SELECT 1 FROM jobs j
                                 WHERE j.kind = 'process_document' AND j.status = 'queued'
                                   AND j.payload->>'document_id' = r.payload->>'document_id')
                AND NOT EXISTS (SELECT 1 FROM reclaimed q
                                 WHERE q.kind = 'process_document' AND q.status = 'queued'
                                   AND q.payload->>'document_id' = r.payload->>'document_id')
              ORDER BY r.payload->>'document_id', r.id
         ),
         -- one update per document: an extraction and a processing of one document can both be given up here, and two
         -- updates of one row in one statement would keep only one of them
         failed_documents AS (
             UPDATE documents d
                SET graph_status = CASE WHEN se.document_id IS NOT NULL AND d.graph_status IN ('queued', 'extracting')
                                        THEN 'failed' ELSE d.graph_status END,
                    graph_error = CASE WHEN se.document_id IS NOT NULL AND d.graph_status IN ('queued', 'extracting')
                                       THEN se.last_error ELSE d.graph_error END,
                    status = CASE WHEN sp.document_id IS NOT NULL
                                       AND d.status IN ('pending', 'parsing', 'indexing', 'embedding')
                                  THEN 'failed' ELSE d.status END,
                    error = CASE WHEN sp.document_id IS NOT NULL
                                      AND d.status IN ('pending', 'parsing', 'indexing', 'embedding')
                                 THEN sp.last_error ELSE d.error END,
                    updated_at = now()
               FROM stopped_extractions se
               FULL JOIN stopped_processing sp ON sp.document_id = se.document_id
              WHERE d.id = coalesce(se.document_id, sp.document_id)
          RETURNING d.id)
         SELECT count(*) FILTER (WHERE status = 'queued'), count(*) FILTER (WHERE status = 'failed')
           FROM reclaimed",
    )
    .fetch_one(pool)
    .await?)
}

/// Worker scheduling loop: while the running task count is below the target concurrency, keep claiming (if work exists, dispatch again immediately),
/// when idle wait for a queue notification, with a 2s poll as backup (#517); each task runs in its own tokio task, so long extractions no longer block synchronous work.
/// When the regular slots are full, [`NO_CHAT_LANE`] further slots claim only tasks that do not call the chat model. Of the regular slots, lanes 1 and 2
/// each keep [`kept_for_later_lanes`] (RC-030), so a steady stream of lane-0 work cannot leave them without a slot.
/// Before every claim [`may_claim`] checks free connections and memory; while either is short the worker pauses, for the regular slots and the reserved lane alike.
/// `concurrency` is hot-read every round: changing the concurrency count in system settings takes effect immediately.
/// Task dispatch logic is injected by the caller as a handler (the store does not depend on upper-layer crates).
/// `on_outcome` receives the result label each job actually wrote back ("ok", "retry", "failed", as written to the database,
/// a handler panic included) and how long the handler ran; it is not called when the claim went stale or the job had already ended and nothing was written.
///
/// The same as [`run_worker_with`] with [`WorkerOptions::default`].
pub async fn run_worker<M, F, Fut, O>(
    pool: PgPool,
    concurrency: Arc<AtomicUsize>,
    memory_use: M,
    handler: F,
    on_outcome: O,
) where
    M: Fn() -> Option<MemoryUse> + Send + 'static,
    F: Fn(Job) -> Fut + Clone + Send + Sync + 'static,
    Fut: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
    O: Fn(&Job, &'static str, Duration) + Clone + Send + Sync + 'static,
{
    run_worker_with(
        pool,
        concurrency,
        memory_use,
        handler,
        on_outcome,
        WorkerOptions::default(),
    )
    .await
}

/// [`run_worker`], with its seams and gauges given (RC-051):
///
/// - `concurrency` is clamped by [`claim_cap`] every round, so a live settings change is clamped too; a clamp is logged once per value.
/// - While claiming is paused, "job claiming still paused" is logged every [`STILL_PAUSED_EVERY`] with the reason, how long, and the
///   pool's and the worker's counts. A pause for connections is checked against the pool itself when [`should_probe`] says so: if a
///   connection comes within [`PROBE_WAIT`], one job is claimed.
/// - Each job runs within its [`WorkerOptions::time_limit`]; past it the handler's task is aborted and the job fails with the time-limit
///   error, so a handler that never finishes gives its slot back.
pub async fn run_worker_with<M, F, Fut, O>(
    pool: PgPool,
    concurrency: Arc<AtomicUsize>,
    memory_use: M,
    handler: F,
    on_outcome: O,
    options: WorkerOptions,
) where
    M: Fn() -> Option<MemoryUse> + Send + 'static,
    F: Fn(Job) -> Fut + Clone + Send + Sync + 'static,
    Fut: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
    O: Fn(&Job, &'static str, Duration) + Clone + Send + Sync + 'static,
{
    let WorkerOptions {
        time_limit,
        probe_after,
        free_connections: counted_free,
        gauges,
    } = options;
    let running = gauges.running.clone();
    let in_lane = gauges.in_lane.clone();
    // running tasks per `job_priority`, over the regular slots and the reserved lane together
    let per_lane: Arc<[AtomicUsize; LANES]> =
        Arc::new(std::array::from_fn(|_| AtomicUsize::new(0)));
    // running `reattest_facts` and `narrow_reattest` tasks, held at [`REATTEST_AT_ONCE`] together (RC-040, RC-050)
    let reattest = Arc::new(AtomicUsize::new(0));
    // running tasks of [`QUICK_KINDS`] (RC-059)
    let quick = Arc::new(AtomicUsize::new(0));
    // Orphan reclaim: when the process is killed, running tasks have no one to clean up, so documents stay stuck in extracting forever.
    // In a single-process deployment, any task still marked running at startup must be an orphan (RC-025: within its attempts).
    match reclaim_orphans(&pool).await {
        Ok((requeued, failed)) => {
            if requeued > 0 {
                tracing::warn!(count = requeued, "回收孤儿任务（上次进程退出时正在运行）");
            }
            if failed > 0 {
                tracing::error!(
                    count = failed,
                    "orphaned jobs that had used their attempts were failed instead of queued again"
                );
            }
        }
        Err(e) => tracing::error!(error = %e, "failed to reclaim orphaned jobs"),
    }
    let max_connections = pool.options().get_max_connections();
    tracing::info!(
        concurrency = concurrency.load(Ordering::Relaxed),
        max_connections,
        "jobs worker 已启动"
    );
    let mut listener = listen_for_jobs(&pool).await;
    let mut last_prune: Option<std::time::Instant> = None;
    // Whether the headroom gate stopped the last claim: while it did, the stricter resume lines apply
    let mut gate_closed = false;
    let mut paused: Option<Paused> = None;
    let mut last_probe: Option<Instant> = None;
    let mut clamp_logged: Option<(usize, usize)> = None;
    loop {
        if pool.is_closed() {
            return;
        }
        if last_prune.is_none_or(|at| at.elapsed() >= DONE_JOB_PRUNE_EVERY) {
            last_prune = Some(std::time::Instant::now());
            let pool = pool.clone();
            tokio::spawn(async move {
                match prune_done(&pool, DONE_JOB_RETENTION).await {
                    Ok(0) => {}
                    Ok(count) => tracing::info!(count, "cleaning up old completed jobs"),
                    Err(e) => tracing::error!(error = %e, "failed to clean up old completed jobs"),
                }
            });
        }
        let requested = concurrency.load(Ordering::Relaxed);
        let cap = claim_cap(requested, max_connections);
        if cap < requested && clamp_logged != Some((requested, cap)) {
            clamp_logged = Some((requested, cap));
            tracing::warn!(
                requested,
                cap,
                max_connections,
                min_free = MIN_FREE_CONNECTIONS,
                no_chat_lane = NO_CHAT_LANE,
                "worker concurrency clamped to what the connection pool can serve"
            );
        }
        let jobs_running = running.load(Ordering::Relaxed) + in_lane.load(Ordering::Relaxed);
        let gate = may_claim(
            gate_closed,
            Headroom {
                max_connections,
                free_connections: counted_free(&pool),
                memory: memory_use(),
            },
        )
        .err();
        gate_closed = gate.is_some();
        let shortage = pause_for(gate, jobs_running);
        let now = Instant::now();
        if let Some(reason) = shortage {
            if let Some(pause) = paused.as_mut() {
                if still_paused_report_due(pause.reported, now) {
                    pause.reported = now;
                    tracing::warn!(
                        ?reason,
                        paused_secs = now.duration_since(pause.since).as_secs(),
                        pool_size = pool.size(),
                        pool_idle = pool.num_idle(),
                        max_connections,
                        running = running.load(Ordering::Relaxed),
                        in_lane = in_lane.load(Ordering::Relaxed),
                        "job claiming still paused"
                    );
                }
            } else {
                match reason {
                    PauseReason::Connections { free } => {
                        tracing::warn!(
                            free,
                            "job claiming paused: too few free database connections"
                        );
                    }
                    PauseReason::Memory(memory) => {
                        tracing::warn!(
                            working_set_bytes = memory.working_set_bytes,
                            limit_bytes = memory.limit_bytes,
                            "job claiming paused: memory use is close to the limit (an idle worker still claims one)"
                        );
                    }
                }
                paused = Some(Paused {
                    since: now,
                    reported: now,
                });
                gauges.set_paused(true);
            }
            let paused_for = match paused {
                Some(pause) => now.duration_since(pause.since),
                None => Duration::ZERO,
            };
            let since_last_probe = last_probe.map(|at| now.duration_since(at));
            let probe = matches!(reason, PauseReason::Connections { .. })
                && should_probe(jobs_running, paused_for, probe_after, since_last_probe);
            if !probe {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            last_probe = Some(now);
            if !pool_hands_out_a_connection(&pool, PROBE_WAIT).await {
                continue;
            }
            // The gate stopped at connections and never read memory: read it now, with the same exception for a worker running nothing
            let memory = may_claim(
                true,
                Headroom {
                    max_connections,
                    free_connections: u32::MAX,
                    memory: memory_use(),
                },
            )
            .err();
            if pause_for(memory, jobs_running).is_some() {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            tracing::info!(
                pool_size = pool.size(),
                pool_idle = pool.num_idle(),
                max_connections,
                jobs_running,
                "the pool handed out a connection although its counters showed too few free; claiming one job"
            );
        } else if let Some(pause) = paused.take() {
            tracing::info!(
                paused_secs = now.duration_since(pause.since).as_secs(),
                "job claiming resumed"
            );
            gauges.set_paused(false);
        }
        // When the regular slots are full, claim only from the reserved lane, and stop only when that lane is full too
        // `Acquire`, then the lane counts: a finished task leaves its lane count before its slot, so a free slot seen here is never still counted
        let lane = running.load(Ordering::Acquire) >= cap;
        if lane && in_lane.load(Ordering::Relaxed) >= NO_CHAT_LANE {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }
        let reattest_full = reattest.load(Ordering::Acquire) >= REATTEST_AT_ONCE;
        let claim = if lane {
            claim_one(&pool, ClaimFrom::Lane(0), reattest_full).await
        } else {
            let now: [usize; LANES] = std::array::from_fn(|l| per_lane[l].load(Ordering::Acquire));
            claim_regular(
                &pool,
                cap,
                &now,
                quick.load(Ordering::Acquire),
                reattest_full,
            )
            .await
        };
        match claim {
            Ok(Some(Claimed {
                job,
                lane: claimed_lane,
            })) => {
                // Claimed from whichever side's slot; give it back to that same side when done.
                let running = if lane { &in_lane } else { &running }.clone();
                running.fetch_add(1, Ordering::Relaxed);
                let claimed_lane = usize::try_from(claimed_lane)
                    .unwrap_or(LANES - 1)
                    .min(LANES - 1);
                per_lane[claimed_lane].fetch_add(1, Ordering::Relaxed);
                let is_reattest = counts_as_reattest(&job.kind);
                if is_reattest {
                    reattest.fetch_add(1, Ordering::Relaxed);
                }
                let is_quick = is_quick(&job.kind);
                if is_quick {
                    quick.fetch_add(1, Ordering::Relaxed);
                }
                let reattest = reattest.clone();
                let quick = quick.clone();
                let per_lane = per_lane.clone();
                let pool = pool.clone();
                let handler = handler.clone();
                let limit = time_limit(&job.kind);
                let abort_at_limit = aborts_at_time_limit(&job.kind);
                let over_limit = gauges.over_limit.clone();
                let on_outcome = on_outcome.clone();
                tokio::spawn(async move {
                    // **Handler panics must also be cleaned up.** If we call `handler(job).await` directly,
                    // a panic would take down this spawned future with it: `mark_failed`
                    // would not run (the task row stays running forever, no error and no retry), and `running`
                    // would not decrement either (each panic permanently costs one concurrency slot, and after enough of them the cap is reached and
                    // the whole queue no longer claims any task). Wrapping it in a spawn turns a panic into a
                    // JoinError that comes back, so both of those are still handled.
                    let mut inner = {
                        let (handler, job) = (handler.clone(), job.clone());
                        tokio::spawn(async move { handler(job).await })
                    };
                    let dispatch_started = std::time::Instant::now();
                    let joined = match tokio::time::timeout(limit, &mut inner).await {
                        Ok(joined) => Some(joined),
                        // Dropping a JoinHandle does not stop its task: abort it, and wait until the runtime has dropped the
                        // handler's future, so its connection is back in the pool and its transaction rolled back (RC-051)
                        Err(_) if abort_at_limit => {
                            inner.abort();
                            let dropped = tokio::time::timeout(ABORT_WAIT, &mut inner).await;
                            if dropped.is_err() {
                                tracing::error!(
                                    job_id = job.id,
                                    kind = %job.kind,
                                    "job handler was not dropped within 10 s of its abort"
                                );
                            }
                            None
                        }
                        // Any other kind runs on, since its abort could leave a lock or a status behind; the line makes a hung one visible
                        Err(_) => {
                            tracing::warn!(
                                job_id = job.id,
                                kind = %job.kind,
                                limit_secs = limit.as_secs_f64(),
                                "job over its time limit; left running, since stopping it would leave a lock or a status behind"
                            );
                            over_limit.fetch_add(1, Ordering::Relaxed);
                            Some((&mut inner).await)
                        }
                    };
                    let result = match joined {
                        Some(Ok(r)) => r,
                        Some(Err(join)) => Err(anyhow::anyhow!(
                            "job handler panicked (see stderr for details): {join}"
                        )),
                        None => {
                            let secs = limit.as_secs_f64();
                            Err(anyhow::anyhow!("job exceeded its time limit of {secs} s"))
                        }
                    };
                    let completed_at = Utc::now();
                    if let Err(e) = &result {
                        tracing::warn!(job_id = job.id, kind = %job.kind, error = %e, "job execution failed");
                    }
                    let outcome = JobOutcome::of(&job, &result);
                    let elapsed = dispatch_started.elapsed();
                    if let Some(label) =
                        persist_with_retry(&pool, &job, &outcome, completed_at).await
                    {
                        on_outcome(&job, label, elapsed);
                    }
                    if is_reattest {
                        reattest.fetch_sub(1, Ordering::Release);
                    }
                    if is_quick {
                        quick.fetch_sub(1, Ordering::Release);
                    }
                    per_lane[claimed_lane].fetch_sub(1, Ordering::Release);
                    running.fetch_sub(1, Ordering::Release);
                });
            }
            // Regular slots are full: one may free up at any moment, so check again in 200ms as before
            Ok(None) if lane => tokio::time::sleep(Duration::from_millis(200)).await,
            Ok(None) => {
                wait_for_work(listener.as_mut(), IDLE_POLL).await;
            }
            Err(e) => {
                tracing::error!(error = %e, "failed to claim job, retrying in 5s");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

#[cfg(test)]
#[path = "jobs_writeback_tests.rs"]
mod writeback_tests;

#[cfg(test)]
#[path = "jobs_claim_tests.rs"]
mod claim_tests;

#[cfg(test)]
#[path = "jobs_plan_tests.rs"]
mod plan_tests;

#[cfg(test)]
#[path = "jobs_headroom_tests.rs"]
mod headroom_tests;

#[cfg(test)]
#[path = "jobs_stall_tests.rs"]
mod stall_tests;

#[cfg(test)]
#[path = "jobs_orphan_tests.rs"]
mod orphan_tests;

#[cfg(test)]
#[path = "jobs_typed_wait_tests.rs"]
mod typed_wait_tests;

#[cfg(test)]
#[path = "jobs_copy_wait_tests.rs"]
mod copy_wait_tests;

#[cfg(test)]
mod tests {
    use super::{deferred_retry_secs, outcome_label, retry_delay, Job};
    use std::time::Duration;

    fn job_on_attempt(attempts: i32) -> Job {
        Job {
            id: 1,
            kind: "extract".to_string(),
            payload: serde_json::Value::Null,
            attempts,
            max_attempts: 3,
            locked_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn a_job_result_names_the_outcome_the_worker_persists() {
        let labels = [
            outcome_label(&job_on_attempt(1), &Ok(())),
            outcome_label(&job_on_attempt(1), &Err(anyhow::anyhow!("blip"))),
            outcome_label(&job_on_attempt(3), &Err(anyhow::anyhow!("blip"))),
            outcome_label(
                &job_on_attempt(1),
                &Err(anyhow::anyhow!("no balance").context(utopia_core::Terminal)),
            ),
        ];
        assert_eq!(labels, ["ok", "retry", "failed", "failed"]);
    }

    /// Backoff unchanged: 30s, 120s, 270s, give up after the third.
    #[test]
    fn an_ordinary_failure_backs_off_and_then_gives_up() {
        assert_eq!(retry_delay(1, 3, false), Some(30));
        assert_eq!(retry_delay(2, 3, false), Some(120));
        assert_eq!(retry_delay(3, 3, false), None);
    }

    /// Marked as hopeless: **stop after the first attempt**; those three backoffs add up to seven minutes,
    /// and credits do not regrow by themselves in seven minutes (#195).
    #[test]
    fn a_terminal_failure_does_not_spend_the_budget() {
        assert_eq!(retry_delay(1, 3, true), None);
    }

    /// `Deferred` does not grow with the failure count: the same wait condition queued twice gets the same `run_at`
    /// offset, with no 60s, 120s growth (#526).
    #[test]
    fn deferred_retry_is_independent_of_attempts() {
        assert_eq!(
            deferred_retry_secs(Duration::from_secs(30)),
            deferred_retry_secs(Duration::from_secs(30))
        );
        // Truncate to seconds, rounding up: 29.5s becomes 30s
        assert_eq!(deferred_retry_secs(Duration::from_millis(29_500)), 30);
        // 0, negative, and NaN all get a 1s floor: wait at least one second; anything shorter than the poll interval for an immediate retry is wasteful
        assert_eq!(deferred_retry_secs(Duration::ZERO), 1);
        assert_eq!(deferred_retry_secs(Duration::from_nanos(500)), 1);
    }
}
