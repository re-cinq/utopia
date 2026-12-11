//! A `materialize_typed` job whose recompute committed, but whose copy for the rest of the base found the base busy
//! (re.97, 10 Dec 2026, job 6056553).
//!
//! The job had waited behind the base's lock since 21:12 (`deferred_since`), so its one-hour wait window was long over when
//! its recompute committed at 22:27. The copy after it met the lock of the `rest_only` job it had just queued, and the
//! job deferred with an ordinary `Deferred`: outside the window that spends an attempt, and each retry would run the
//! whole recompute again only for the copy. After three the job ended `failed` with
//! `deferred; retry in 10s: provenance copy waits for the base`.

use super::{persist_outcome, Job, JobOutcome, DEFER_WINDOW_SECS};
use crate::materialize::{self, JobRun, ProvenanceCopy};
use crate::phrase_bindings;
use chrono::{DateTime, Duration as Elapsed, Utc};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

async fn claim(pool: &PgPool, id: i64) -> anyhow::Result<Job> {
    Ok(sqlx::query_as(
        "UPDATE jobs SET status = 'running', attempts = attempts + 1,
                         locked_at = clock_timestamp(), updated_at = now()
         WHERE id = $1 AND status = 'queued'
         RETURNING id, kind, payload, attempts, max_attempts, locked_at",
    )
    .bind(id)
    .fetch_one(pool)
    .await?)
}

async fn state(pool: &PgPool, id: i64) -> anyhow::Result<(String, i32, Option<String>)> {
    Ok(
        sqlx::query_as("SELECT status, attempts, last_error FROM jobs WHERE id = $1")
            .bind(id)
            .fetch_one(pool)
            .await?,
    )
}

async fn copy_only_jobs(pool: &PgPool, kb_id: Uuid) -> anyhow::Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM jobs WHERE kind = $1 AND status = 'queued'
            AND payload->>'kb_id' = $2 AND (payload->>'provenance_only')::boolean",
    )
    .bind(phrase_bindings::MATERIALIZE_KIND)
    .bind(kb_id.to_string())
    .fetch_all(pool)
    .await?)
}

/// A queued `materialize_typed` job with this payload that has waited since `since`.
async fn job_waiting_since(
    pool: &PgPool,
    mut payload: Value,
    since: DateTime<Utc>,
) -> anyhow::Result<i64> {
    payload["deferred_since"] = json!(since.to_rfc3339());
    Ok(sqlx::query_scalar(
        "INSERT INTO jobs (kind, payload, max_attempts) VALUES ($1, $2, 3) RETURNING id",
    )
    .bind(phrase_bindings::MATERIALIZE_KIND)
    .bind(payload)
    .fetch_one(pool)
    .await?)
}

/// Claims the job three times, each time ending with the copy found busy, and writes back what the job returns the way
/// the worker does. Stops early once the job is no longer queued.
async fn three_busy_copies(
    pool: &PgPool,
    id: i64,
    kb_id: Uuid,
    run: JobRun,
    now: DateTime<Utc>,
) -> anyhow::Result<(String, i32, Option<String>)> {
    for round in 0..3 {
        let job = claim(pool, id).await?;
        let result = materialize::follow_up_job(pool, kb_id, ProvenanceCopy::Busy, run).await;
        persist_outcome(
            pool,
            &job,
            &JobOutcome::of(&job, &result),
            now + Elapsed::minutes(5 * round),
        )
        .await?;
        let row = state(pool, id).await?;
        if row.0 != "queued" {
            return Ok(row);
        }
    }
    state(pool, id).await
}

async fn remove(pool: &PgPool, kb_id: Uuid) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM jobs WHERE kind = $1 AND payload->>'kb_id' = $2")
        .bind(phrase_bindings::MATERIALIZE_KIND)
        .bind(kb_id.to_string())
        .execute(pool)
        .await?;
    Ok(())
}

/// After its recompute committed, a job whose copy found the base busy ends done and leaves the copy to a copy-only job:
/// it neither fails nor runs the recompute again.
#[tokio::test]
async fn a_committed_recompute_ends_done_when_its_copy_finds_the_base_busy() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let kb_id = Uuid::now_v7();
    let now = Utc::now();
    // As job 6056553: waiting since 75 minutes, past the window
    let since = now - Elapsed::seconds(DEFER_WINDOW_SECS) - Elapsed::minutes(15);
    let result: anyhow::Result<()> = async {
        let id = job_waiting_since(&pool, json!({ "kb_id": kb_id }), since).await?;
        let (status, attempts, last_error) =
            three_busy_copies(&pool, id, kb_id, JobRun::Recompute, now).await?;
        anyhow::ensure!(
            status == "done",
            "the recompute committed, yet the job is {status} with {attempts} attempts spent ({last_error:?})"
        );
        anyhow::ensure!(
            copy_only_jobs(&pool, kb_id).await?.len() == 1,
            "the copy is left to one queued copy-only job"
        );
        Ok(())
    }
    .await;
    remove(&pool, kb_id).await?;
    pool.close().await;
    result
}

/// A copy-only job that finds the base busy waits behind the lock as a recompute does (#210): it stays queued without
/// spending attempts, past the window too, and queues no twin of itself.
#[tokio::test]
async fn a_copy_only_job_waits_behind_the_lock_without_failing() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let kb_id = Uuid::now_v7();
    let now = Utc::now();
    let since = now - Elapsed::seconds(DEFER_WINDOW_SECS) - Elapsed::minutes(15);
    let result: anyhow::Result<()> = async {
        let id = job_waiting_since(
            &pool,
            json!({ "kb_id": kb_id, materialize::PROVENANCE_ONLY: true }),
            since,
        )
        .await?;
        let (status, attempts, last_error) =
            three_busy_copies(&pool, id, kb_id, JobRun::CopyOnly, now).await?;
        anyhow::ensure!(
            status == "queued" && attempts == 0,
            "the copy-only job is {status} with {attempts} attempts spent ({last_error:?})"
        );
        anyhow::ensure!(
            copy_only_jobs(&pool, kb_id).await? == vec![id],
            "no second copy-only job"
        );
        Ok(())
    }
    .await;
    remove(&pool, kb_id).await?;
    pool.close().await;
    result
}
