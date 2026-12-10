//! A `materialize_typed` job that only waits for another run of its base (10 Dec 2026, jobs 6001778, 6035311, 6044819).
//!
//! One typed recompute of a large base held the base's `typed_materialize` lock for about two hours. Every queued
//! `materialize_typed` job of that base found the lock taken and deferred. Within the first hour a deferral gave its attempt
//! back; after `DEFER_WINDOW_SECS` each deferral counted as an attempt, and after three the job ended `failed` with
//! `deferred; retry in 10s: typed projection busy`. Nothing was wrong: the job was only waiting.
//!
//! The test holds the real lock in a transaction, lets the job meet it through the real `try_materialize`, and writes back
//! the job's real error the way the worker does, with the clock moved forward by `completed_at`.

use super::{persist_outcome, Job, JobOutcome, DEFER_WINDOW_SECS};
use crate::{materialize, phrase_bindings};
use chrono::{DateTime, Duration as Elapsed, Utc};
use serde_json::json;
use sqlx::PgPool;
use std::time::Duration;
use utopia_core::Deferred;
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

/// Claims the job every 20 minutes for two and a half hours, well past the one-hour wait window, as on 10 Dec. Each claim meets the
/// held lock through the real `try_materialize` and writes back `error()` the way the worker does. Returns the job's last
/// (status, attempts, last_error) and the minutes it waited.
async fn wait_behind_a_held_lock(
    pool: &PgPool,
    error: fn() -> anyhow::Error,
) -> anyhow::Result<(String, i32, Option<String>, i64)> {
    let kb_id = Uuid::now_v7();
    // The other run: a live transaction that holds the base's lock, as a recompute does while it writes
    let mut holder = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('typed_materialize'), hashtext($1))")
        .bind(kb_id.to_string())
        .execute(&mut *holder)
        .await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO jobs (kind, payload, max_attempts) VALUES ($1, $2, 3) RETURNING id",
    )
    .bind(phrase_bindings::MATERIALIZE_KIND)
    .bind(json!({ "kb_id": kb_id }))
    .fetch_one(pool)
    .await?;

    let result: anyhow::Result<_> = async {
        let started: DateTime<Utc> = Utc::now();
        let mut at = started;
        loop {
            let job = claim(pool, id).await?;
            anyhow::ensure!(
                materialize::try_materialize(pool, kb_id).await?.is_none(),
                "the base's lock is held, so the job must not run"
            );
            persist_outcome(pool, &job, &JobOutcome::failed(&job, &error()), at).await?;
            let (status, attempts, last_error): (String, i32, Option<String>) =
                sqlx::query_as("SELECT status, attempts, last_error FROM jobs WHERE id = $1")
                    .bind(id)
                    .fetch_one(pool)
                    .await?;
            let waited = (at - started).num_minutes();
            at += Elapsed::minutes(20);
            if status != "queued" || at - started > Elapsed::seconds(DEFER_WINDOW_SECS) * 5 / 2 {
                return Ok((status, attempts, last_error, waited));
            }
        }
    }
    .await;

    holder.rollback().await?;
    sqlx::query("DELETE FROM jobs WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    result
}

#[tokio::test]
async fn a_job_waiting_for_its_base_does_not_fail_while_the_run_lasts() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let waited = wait_behind_a_held_lock(&pool, materialize::busy_error).await;
    pool.close().await;
    let (status, attempts, last_error, minutes) = waited?;
    anyhow::ensure!(
        status == "queued" && attempts == 0,
        "after {minutes} min of waiting the job is {status} with {attempts} attempts spent ({last_error:?})"
    );
    Ok(())
}

/// The counterpart: an ordinary `Deferred` (a condition that may never be met, such as an index that is never filled) keeps its
/// one-hour window, and after it spends attempts and fails as before.
#[tokio::test]
async fn an_ordinary_deferral_still_fails_after_its_window() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let waited = wait_behind_a_held_lock(&pool, || {
        anyhow::anyhow!("index not filled").context(Deferred::new(Duration::from_secs(10)))
    })
    .await;
    pool.close().await;
    let (status, attempts, _, minutes) = waited?;
    anyhow::ensure!(
        status == "failed" && attempts == 3 && minutes > DEFER_WINDOW_SECS / 60,
        "expected failed after the window with 3 attempts, got {status} with {attempts} after {minutes} min"
    );
    Ok(())
}
