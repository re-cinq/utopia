//! RC-030: while lane-0 work fills the worker, lanes 1 and 2 each still get the regular slots kept for them, and lane 0 keeps the rest.
//!
//! Starts the real `run_worker`, which claims any queued task in the database, so it is its own binary (see
//! `tests/store/main.rs`). The handler only accepts tasks carrying this test's marker; others' tasks all error out, so it does no one else's work.

use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::Duration;
use utopia_store::jobs;

#[tokio::test]
async fn later_lanes_get_a_slot_while_intake_fills_the_rest() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    // A pool with room for eight regular slots, the no-chat lane and the connections kept free: the worker clamps its slots to the pool (RC-051)
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(16)
        .connect(&url)
        .await?;
    // lanes 1 and 2 each take the slot kept for them, and lane 0 the rest. Only this test's tasks are claimed: they are the oldest in every
    // lane they are in, and every claim holds its slot, so the worker stops before it reaches anyone else's (the case of an empty lane 1,
    // which would reach them, is in `jobs_claim_tests`)
    assert_eq!(slots_taken(&pool, 5).await?, (8, 1, 1));
    Ok(())
}

/// Starts a worker of eight regular slots on 40 lane-0 tasks, `time` lane-1 tasks and 5 lane-2 tasks, every task holding its slot, and counts
/// the tasks of each lane it claims: (lane 0, lane 1, lane 2)
async fn slots_taken(pool: &sqlx::PgPool, time: i32) -> anyhow::Result<(usize, usize, usize)> {
    let pool = pool.clone();
    let mark = uuid::Uuid::now_v7().to_string();
    let queue = |kind: &'static str, count: i32| {
        // A hundred years in the past, ahead of everything else in the database at the same priority
        sqlx::query(
            "INSERT INTO jobs (kind, payload, run_at)
             SELECT $1, $2, now() - interval '100 years' FROM generate_series(1, $3)",
        )
        .bind(kind)
        .bind(serde_json::json!({ "lane_test": mark }))
        .bind(count)
        .execute(&pool)
    };
    // Lane 0 has far more due work than the worker has slots, and every task holds its slot; lanes 1 and 2 have some too, queued at the same moment
    queue("sync_source", 40).await?;
    queue("resolve_time", time).await?;
    queue("align_phrases", 5).await?;

    let (started, mut claimed) = tokio::sync::mpsc::unbounded_channel();
    let ours = mark.clone();
    // eight regular slots: one kept for each of lanes 1 and 2
    let worker = tokio::spawn(jobs::run_worker(
        pool.clone(),
        Arc::new(AtomicUsize::new(8)),
        || None,
        move |job| {
            let (ours, started) = (ours.clone(), started.clone());
            async move {
                anyhow::ensure!(
                    job.payload["lane_test"] == ours.as_str(),
                    "not this test's job"
                );
                started.send(job.kind)?;
                std::future::pending::<()>().await;
                Ok(())
            }
        },
        |_, _, _| {},
    ));
    let result = async {
        // 8 regular slots and the 2 of the no-chat lane
        let mut kinds = Vec::new();
        while kinds.len() < 10 {
            match tokio::time::timeout(Duration::from_secs(10), claimed.recv()).await {
                Ok(Some(kind)) => kinds.push(kind),
                _ => break,
            }
        }
        // nothing more is claimed while every slot is held
        anyhow::ensure!(
            tokio::time::timeout(Duration::from_millis(500), claimed.recv())
                .await
                .is_err(),
            "a task was claimed beyond the slots"
        );
        let count = |kind: &str| kinds.iter().filter(|k| k.as_str() == kind).count();
        anyhow::Ok((
            count("sync_source"),
            count("resolve_time"),
            count("align_phrases"),
        ))
    }
    .await;
    worker.abort();
    let _ = worker.await;
    sqlx::query("DELETE FROM jobs WHERE payload->>'lane_test' = $1")
        .bind(&mark)
        .execute(&pool)
        .await?;
    result
}
