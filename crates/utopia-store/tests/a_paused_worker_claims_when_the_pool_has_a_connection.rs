//! RC-051: when the pool's counters say no connection is free but the pool still hands one out, the worker does not stay paused:
//! it checks the pool with a real acquire and claims. On 2026-12-10 the counters stayed at zero free for six and a half hours while
//! the database had few backends for the app, and the worker claimed nothing.
//!
//! The counters are injected as always showing no free connection; the pool itself is an ordinary one with room.
//!
//! Starts the real `run_worker_with`, which claims any queued task in the database, so it is its own binary (see `tests/store/main.rs`).
//! The handler only accepts tasks carrying this test's marker.

use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::Duration;
use utopia_store::jobs::{self, WorkerOptions};

#[tokio::test]
async fn a_paused_worker_claims_when_the_pool_has_a_connection() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::PgPool::connect(&url).await?;
    let mark = uuid::Uuid::now_v7().to_string();
    let (finished, mut ran) = tokio::sync::mpsc::unbounded_channel();
    let ours = mark.clone();
    let worker = tokio::spawn(jobs::run_worker_with(
        pool.clone(),
        Arc::new(AtomicUsize::new(2)),
        || None,
        move |job| {
            let (ours, finished) = (ours.clone(), finished.clone());
            async move {
                anyhow::ensure!(
                    job.payload["stall_test"] == ours.as_str(),
                    "not this test's job"
                );
                finished.send(job.id)?;
                Ok(())
            }
        },
        |_, _, _| {},
        WorkerOptions {
            free_connections: |_| 0,
            ..WorkerOptions::default()
        },
    ));
    let body = async {
        // Lane 0 and a hundred years in the past, ahead of everything else in the database
        let job_id: i64 = sqlx::query_scalar(
            "INSERT INTO jobs (kind, payload, run_at) VALUES ('noop', $1, now() - interval '100 years') RETURNING id",
        )
        .bind(serde_json::json!({ "stall_test": mark }))
        .fetch_one(&pool)
        .await?;
        let claimed = tokio::time::timeout(Duration::from_secs(10), ran.recv()).await;
        anyhow::ensure!(
            matches!(&claimed, Ok(Some(id)) if *id == job_id),
            "the worker stayed paused although the pool had a connection: {claimed:?}"
        );
        anyhow::Ok(())
    };
    let result = match tokio::time::timeout(Duration::from_secs(30), body).await {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!("the test ran past 30 s")),
    };
    worker.abort();
    let _ = worker.await;
    sqlx::query("DELETE FROM jobs WHERE payload->>'stall_test' = $1")
        .bind(&mark)
        .execute(&pool)
        .await?;
    result
}
