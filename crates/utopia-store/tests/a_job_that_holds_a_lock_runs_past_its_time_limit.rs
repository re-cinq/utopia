//! RC-051: a job of a kind whose abort would leave a session lock or a status row behind (here `align_types`) is not stopped at its
//! time limit. The worker says once that it is over its limit and lets it run; the job finishes and is recorded as done.
//!
//! Starts the real `run_worker_with`, which claims any queued task in the database, so it is its own binary (see `tests/store/main.rs`).
//! The handler only accepts tasks carrying this test's marker.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use utopia_store::jobs::{self, WorkerGauges, WorkerOptions};

#[tokio::test]
async fn a_job_that_holds_a_lock_runs_past_its_time_limit() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::PgPool::connect(&url).await?;
    let mark = uuid::Uuid::now_v7().to_string();
    let job_id: i64 = sqlx::query_scalar(
        "INSERT INTO jobs (kind, payload, max_attempts, run_at)
         VALUES ('align_types', $1, 1, now() - interval '100 years') RETURNING id",
    )
    .bind(serde_json::json!({ "warn_test": mark }))
    .fetch_one(&pool)
    .await?;
    let gauges = WorkerGauges::default();
    let (finished, mut ran) = tokio::sync::mpsc::unbounded_channel();
    let ours = mark.clone();
    let worker = tokio::spawn(jobs::run_worker_with(
        pool.clone(),
        Arc::new(AtomicUsize::new(1)),
        || None,
        move |job| {
            let (ours, finished) = (ours.clone(), finished.clone());
            async move {
                anyhow::ensure!(
                    job.payload["warn_test"] == ours.as_str(),
                    "not this test's job"
                );
                // Well past the limit of 300 ms
                tokio::time::sleep(Duration::from_millis(1500)).await;
                finished.send(job.id)?;
                Ok(())
            }
        },
        |_, _, _| {},
        WorkerOptions {
            time_limit: |_| Duration::from_millis(300),
            gauges: gauges.clone(),
            ..WorkerOptions::default()
        },
    ));
    let body = async {
        let done = tokio::time::timeout(Duration::from_secs(10), ran.recv()).await;
        anyhow::ensure!(
            matches!(&done, Ok(Some(id)) if *id == job_id),
            "the job did not run to its end: {done:?}"
        );
        let mut status = String::new();
        for _ in 0..50 {
            status = sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1")
                .bind(job_id)
                .fetch_one(&pool)
                .await?;
            if status != "running" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        anyhow::ensure!(status == "done", "the job ended {status}, not done");
        let warned = gauges.over_limit.load(Ordering::Relaxed);
        anyhow::ensure!(warned == 1, "over-limit warnings: {warned}");
        anyhow::Ok(())
    };
    let result = match tokio::time::timeout(Duration::from_secs(30), body).await {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!("the test ran past 30 s")),
    };
    worker.abort();
    let _ = worker.await;
    sqlx::query("DELETE FROM jobs WHERE payload->>'warn_test' = $1")
        .bind(&mark)
        .execute(&pool)
        .await?;
    result
}
