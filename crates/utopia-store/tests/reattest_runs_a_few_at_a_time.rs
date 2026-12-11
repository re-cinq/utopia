//! RC-040: a worker runs at most `REATTEST_AT_ONCE` `reattest_facts` tasks at the same time; other work still takes the free slots, and
//! when one of them ends, whether it succeeds or fails, the next one starts. RC-050: a `narrow_reattest` task counts toward the same limit.
//!
//! Starts the real `run_worker`, which claims any queued task in the database, so it is its own binary (see
//! `tests/store/main.rs`). The handler only accepts tasks carrying this test's marker; others' tasks all error out, so it does no one else's work.

use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::Duration;
use utopia_store::jobs;

#[tokio::test]
async fn reattest_runs_a_few_at_a_time_and_other_work_takes_the_free_slots() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    // the limit decided in RC-040
    assert_eq!(jobs::REATTEST_AT_ONCE, 4);
    // A pool with room for sixteen regular slots, the no-chat lane and the connections kept free: the worker clamps its slots to the pool (RC-051)
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(24)
        .connect(&url)
        .await?;
    let mark = uuid::Uuid::now_v7().to_string();
    let queue = |kind: &'static str, count: i32, years: i32| {
        sqlx::query(
            "INSERT INTO jobs (kind, payload, run_at)
             SELECT $1, $2, now() - make_interval(years => $3) FROM generate_series(1, $4)",
        )
        .bind(kind)
        .bind(serde_json::json!({ "cap_test": mark }))
        .bind(years)
        .bind(count)
        .execute(&pool)
    };
    // narrowings are due first, then reattest tasks, together more than the cap; two other lane-2 tasks are due after them. With the
    // narrowings first, the cap is full of them, so a reattest task claimed beside them would show that they did not count
    queue("narrow_reattest", 5, 102).await?;
    queue("reattest_facts", 5, 101).await?;
    queue("align_phrases", 2, 100).await?;

    let (started, mut claimed) = tokio::sync::mpsc::unbounded_channel();
    // a reattest task ends only when the test hands out a permit; everything else holds its slot
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let ours = mark.clone();
    let gate = release.clone();
    // the first reattest task to end succeeds, every later one fails
    let ended = Arc::new(AtomicUsize::new(0));
    // sixteen regular slots: room for every task of this test, so only the cap can hold reattest back
    let worker = tokio::spawn(jobs::run_worker(
        pool.clone(),
        Arc::new(AtomicUsize::new(16)),
        || None,
        move |job| {
            let (ours, started, gate, ended) =
                (ours.clone(), started.clone(), gate.clone(), ended.clone());
            async move {
                anyhow::ensure!(
                    job.payload["cap_test"] == ours.as_str(),
                    "not this test's job"
                );
                started.send(job.kind.clone())?;
                if job.kind == "reattest_facts" || job.kind == "narrow_reattest" {
                    gate.acquire().await?.forget();
                    anyhow::ensure!(
                        ended.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0,
                        "this reattest task fails"
                    );
                } else {
                    std::future::pending::<()>().await;
                }
                Ok(())
            }
        },
        |_, _, _| {},
    ));
    let result = async {
        let first = take(&mut claimed).await;
        let count =
            |kinds: &[String], kind: &str| kinds.iter().filter(|k| k.as_str() == kind).count();
        anyhow::ensure!(
            (
                count(&first, "narrow_reattest"),
                count(&first, "reattest_facts"),
                count(&first, "align_phrases")
            ) == (jobs::REATTEST_AT_ONCE, 0, 2),
            "claimed at first: {first:?}"
        );
        // one narrowing ends: exactly one more starts in its place, the last narrowing
        release.add_permits(1);
        let next = take(&mut claimed).await;
        anyhow::ensure!(
            next == ["narrow_reattest"],
            "claimed after one ended: {next:?}"
        );
        // one fails: its place is free too (the failed task waits for its retry, so it is not the one claimed), and a reattest task takes it
        release.add_permits(1);
        let after_failure = take(&mut claimed).await;
        anyhow::ensure!(
            after_failure == ["reattest_facts"],
            "claimed after one failed: {after_failure:?}"
        );
        anyhow::Ok(())
    }
    .await;
    worker.abort();
    let _ = worker.await;
    sqlx::query("DELETE FROM jobs WHERE payload->>'cap_test' = $1")
        .bind(&mark)
        .execute(&pool)
        .await?;
    result
}

/// The kinds claimed until the worker has claimed nothing for a few seconds: an idle worker looks again every two seconds
/// (`IDLE_POLL`), and a task that ends does not wake it
async fn take(claimed: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> Vec<String> {
    let mut kinds = Vec::new();
    while let Ok(Some(kind)) = tokio::time::timeout(Duration::from_secs(5), claimed.recv()).await {
        kinds.push(kind);
    }
    kinds
}
