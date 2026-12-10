//! The outcome the worker reports to `on_outcome` must match what it writes to the database: a handler panic written as failed is reported as failed,
//! and a deferred job past its deferral window with no retries left is also written as failed, and must not be reported as a retry.
//!
//! Starts the real `run_worker`, which claims any queued job in the database, so it is its own binary (see
//! `tests/store/main.rs`). Both cases are in one test, since separate tests would run in parallel and steal each other's jobs. The handler only accepts jobs carrying
//! this test's marker; other jobs all error out, it does no one else's work.

use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::Duration;
use utopia_store::jobs;

#[tokio::test]
async fn the_worker_reports_the_outcome_it_persists() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::PgPool::connect(&url).await?;
    let mark = uuid::Uuid::now_v7().to_string();
    let (reported, mut outcomes) = tokio::sync::mpsc::unbounded_channel();
    let ours = mark.clone();
    let reporting_mark = mark.clone();
    let worker = tokio::spawn(jobs::run_worker(
        pool.clone(),
        Arc::new(AtomicUsize::new(1)),
        || None,
        move |job| {
            let ours = ours.clone();
            async move {
                anyhow::ensure!(
                    job.payload["outcome_test"] == ours.as_str(),
                    "not this test's job"
                );
                if job.payload["case"] == "deferred" {
                    return Err(anyhow::anyhow!("index busy")
                        .context(utopia_core::Deferred::new(Duration::from_secs(17))));
                }
                panic!("handler blew up");
            }
        },
        move |job: &jobs::Job, outcome, _| {
            if job.payload["outcome_test"] == reporting_mark.as_str() {
                let case = job.payload["case"].as_str().unwrap_or_default().to_string();
                reported.send((case, outcome)).unwrap();
            }
        },
    ));
    let result = async {
        let deferred_since = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
        // A priority 0 kind put a hundred years in the past, ahead of other tests' leftover jobs: those jobs are requeued right after erroring,
        // and behind them it would never come up
        sqlx::query(
            "INSERT INTO jobs (kind, payload, max_attempts, run_at)
             SELECT 'noop', payload, 1, now() - interval '100 years' FROM unnest($1::jsonb[]) payload",
        )
        .bind(vec![
            serde_json::json!({ "outcome_test": mark, "case": "panic" }),
            serde_json::json!({ "outcome_test": mark, "case": "deferred", "deferred_since": deferred_since }),
        ])
        .execute(&pool)
        .await?;
        let mut reports = Vec::new();
        for _ in 0..2 {
            reports.push(tokio::time::timeout(Duration::from_secs(10), outcomes.recv()).await?);
        }
        reports.sort();
        anyhow::Ok(reports)
    }
    .await;
    worker.abort();
    let _ = worker.await;
    sqlx::query("DELETE FROM jobs WHERE payload->>'outcome_test' = $1")
        .bind(&mark)
        .execute(&pool)
        .await?;
    assert_eq!(
        result?,
        vec![
            Some(("deferred".to_string(), "failed")),
            Some(("panic".to_string(), "failed")),
        ]
    );
    Ok(())
}
