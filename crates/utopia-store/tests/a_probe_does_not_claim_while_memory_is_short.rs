//! RC-051: when the pool's counters say no connection is free and the pool still hands one out, the worker reads memory before it
//! claims. The connection gate stops before memory, so without that reading a probe would claim past the memory limit while a job
//! runs.
//!
//! The counters are injected as always showing no free connection, and the pause is checked against the pool without the usual
//! 30 s wait. Starts the real `run_worker_with`, which claims any queued task in the database, so it is its own binary (see
//! `tests/store/main.rs`). The handler only accepts tasks carrying this test's marker.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use utopia_store::jobs::{self, MemoryUse, WorkerOptions};

const LIMIT_BYTES: u64 = 1000;
const SHORT_WORKING_SET: u64 = 900;
const ROOMY_WORKING_SET: u64 = 500;

#[tokio::test]
async fn a_probe_does_not_claim_while_memory_is_short() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::PgPool::connect(&url).await?;
    let mark = uuid::Uuid::now_v7().to_string();
    let queue = |kind: &'static str| {
        sqlx::query_scalar::<_, i64>(
            "INSERT INTO jobs (kind, payload, run_at) VALUES ($1, $2, now() - interval '100 years') RETURNING id",
        )
        .bind(kind)
        .bind(serde_json::json!({ "memory_test": mark }))
        .fetch_one(&pool)
    };
    // Queued before the worker starts, so its first claim is this job
    queue("noop").await?;
    let working_set = Arc::new(AtomicU64::new(ROOMY_WORKING_SET));
    let reading = working_set.clone();
    let (started, mut entered) = tokio::sync::mpsc::unbounded_channel();
    let ours = mark.clone();
    let worker = tokio::spawn(jobs::run_worker_with(
        pool.clone(),
        Arc::new(AtomicUsize::new(2)),
        move || {
            Some(MemoryUse {
                working_set_bytes: reading.load(Ordering::Relaxed),
                limit_bytes: LIMIT_BYTES,
            })
        },
        move |job| {
            let (ours, started) = (ours.clone(), started.clone());
            async move {
                anyhow::ensure!(
                    job.payload["memory_test"] == ours.as_str(),
                    "not this test's job"
                );
                started.send(job.kind.clone())?;
                if job.kind == "noop" {
                    std::future::pending::<()>().await;
                }
                Ok(())
            }
        },
        |_, _, _| {},
        WorkerOptions {
            free_connections: |_| 0,
            probe_after: Duration::ZERO,
            ..WorkerOptions::default()
        },
    ));
    let body = async {
        let first = tokio::time::timeout(Duration::from_secs(10), entered.recv()).await;
        anyhow::ensure!(
            matches!(&first, Ok(Some(kind)) if kind == "noop"),
            "the first job was not claimed: {first:?}"
        );
        working_set.store(SHORT_WORKING_SET, Ordering::Relaxed);
        let second = queue("embed_names").await?;
        // Probes come every 5 s: at least one passes while memory is short and a job runs
        tokio::time::sleep(Duration::from_secs(8)).await;
        let (status, attempts): (String, i32) =
            sqlx::query_as("SELECT status, attempts FROM jobs WHERE id = $1")
                .bind(second)
                .fetch_one(&pool)
                .await?;
        anyhow::ensure!(
            (status.as_str(), attempts) == ("queued", 0),
            "claimed after a probe while memory was short: {status} {attempts}"
        );
        working_set.store(ROOMY_WORKING_SET, Ordering::Relaxed);
        let claimed = tokio::time::timeout(Duration::from_secs(10), entered.recv()).await;
        anyhow::ensure!(
            matches!(&claimed, Ok(Some(kind)) if kind == "embed_names"),
            "not claimed after memory dropped: {claimed:?}"
        );
        anyhow::Ok(())
    };
    let result = match tokio::time::timeout(Duration::from_secs(30), body).await {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!("the test ran past 30 s")),
    };
    worker.abort();
    let _ = worker.await;
    sqlx::query("DELETE FROM jobs WHERE payload->>'memory_test' = $1")
        .bind(&mark)
        .execute(&pool)
        .await?;
    result
}
