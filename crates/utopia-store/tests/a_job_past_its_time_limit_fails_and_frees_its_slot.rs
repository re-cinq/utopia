//! RC-051: a job of a kind that may be aborted, whose handler never finishes, is stopped at its time limit. Its future is dropped, the job is recorded as failed
//! with the time-limit error, and its slot is free again, so the next job is claimed and runs.
//!
//! Starts the real `run_worker_with`, which claims any queued task in the database, so it is its own binary (see `tests/store/main.rs`).
//! The handler only accepts tasks carrying this test's marker.

use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use utopia_store::jobs::{self, WorkerOptions};

/// Says when the handler's future is dropped.
struct Dropped(UnboundedSender<()>);

impl Drop for Dropped {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

#[tokio::test]
async fn a_job_past_its_time_limit_fails_and_frees_its_slot() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::PgPool::connect(&url).await?;
    let mark = uuid::Uuid::now_v7().to_string();
    let (finished, mut ran) = tokio::sync::mpsc::unbounded_channel();
    let (dropped, mut gone) = tokio::sync::mpsc::unbounded_channel();
    let ours = mark.clone();
    // One regular slot. Both jobs are lane 2, which the no-chat lane does not take, so the second runs only once the first frees the slot
    let worker = tokio::spawn(jobs::run_worker_with(
        pool.clone(),
        Arc::new(AtomicUsize::new(1)),
        || None,
        move |job| {
            let (ours, finished, dropped) = (ours.clone(), finished.clone(), dropped.clone());
            async move {
                anyhow::ensure!(
                    job.payload["limit_test"] == ours.as_str(),
                    "not this test's job"
                );
                if job.kind == "reattest_facts" {
                    let _guard = Dropped(dropped);
                    std::future::pending::<()>().await;
                }
                finished.send(job.kind)?;
                Ok(())
            }
        },
        |_, _, _| {},
        WorkerOptions {
            time_limit: |_| Duration::from_millis(300),
            ..WorkerOptions::default()
        },
    ));
    let body = async {
        // The one that never finishes is due first; one attempt, so the time limit fails it for good
        let stuck: i64 = sqlx::query_scalar(
            "INSERT INTO jobs (kind, payload, max_attempts, run_at)
             VALUES ('reattest_facts', $1, 1, now() - interval '101 years') RETURNING id",
        )
        .bind(serde_json::json!({ "limit_test": mark }))
        .fetch_one(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO jobs (kind, payload, run_at)
             VALUES ('errata_review', $1, now() - interval '100 years')",
        )
        .bind(serde_json::json!({ "limit_test": mark }))
        .execute(&pool)
        .await?;
        let next = tokio::time::timeout(Duration::from_secs(10), ran.recv()).await;
        anyhow::ensure!(
            matches!(&next, Ok(Some(kind)) if kind == "errata_review"),
            "the next job did not run, so the stuck one kept its slot: {next:?}"
        );
        let dropped = tokio::time::timeout(Duration::from_secs(5), gone.recv()).await;
        anyhow::ensure!(
            matches!(dropped, Ok(Some(()))),
            "the stuck handler's future was not dropped: {dropped:?}"
        );
        let (status, last_error): (String, Option<String>) =
            sqlx::query_as("SELECT status, last_error FROM jobs WHERE id = $1")
                .bind(stuck)
                .fetch_one(&pool)
                .await?;
        let timed_out = last_error
            .as_deref()
            .is_some_and(|e| e.contains("job exceeded its time limit of 0.3 s"));
        anyhow::ensure!(
            status == "failed" && timed_out,
            "the stuck job did not fail on its time limit: {status} {last_error:?}"
        );
        anyhow::Ok(())
    };
    let result = match tokio::time::timeout(Duration::from_secs(30), body).await {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!("the test ran past 30 s")),
    };
    worker.abort();
    let _ = worker.await;
    sqlx::query("DELETE FROM jobs WHERE payload->>'limit_test' = $1")
        .bind(&mark)
        .execute(&pool)
        .await?;
    result
}
