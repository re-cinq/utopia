//! RC-041: an inference run reads and works through the whole base in memory. On the internal cluster on 8 Dec, while one
//! read and processed 2.5 million facts, Utopia answered no request for about 40 s, its health check included: the run held the
//! async runtime's worker threads, which serve every request. The run now works on a thread of its own, so the runtime keeps
//! serving while it computes.
//!
//! The test gives the runtime a single worker thread, the case where any task that does not yield stops every other one.
//! A ticker on that runtime wakes every 10 ms; it must never wait long while a run over a large base computes.

use sqlx::PgPool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use utopia_store::reasoning;
use uuid::Uuid;

/// Facts in the test base: enough for a run that takes far longer than the gap the ticker may see
const FACTS: i32 = 300_000;
/// The longest the ticker may wait for its turn
const LONGEST_GAP: Duration = Duration::from_millis(500);

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn an_inference_run_leaves_the_runtime_free_to_serve() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let kb = seed(&pool).await?;

    // the longest the ticker waited, in milliseconds
    let gap = Arc::new(AtomicU64::new(0));
    let ticker = tokio::spawn({
        let gap = gap.clone();
        async move {
            loop {
                let asked = Instant::now();
                tokio::time::sleep(Duration::from_millis(10)).await;
                gap.fetch_max(asked.elapsed().as_millis() as u64, Ordering::Relaxed);
            }
        }
    });
    let started = Instant::now();
    let run = tokio::spawn({
        let pool = pool.clone();
        async move { reasoning::materialize(&pool, kb).await }
    })
    .await?;
    let took = started.elapsed();
    ticker.abort();
    let _ = ticker.await;
    let gap = Duration::from_millis(gap.load(Ordering::Relaxed));
    let result = run.map(|r| r.edges);
    cleanup(&pool, kb).await?;

    assert_eq!(result?, FACTS as usize);
    // the run must be long enough to show a stall at all
    assert!(took > LONGEST_GAP * 3, "the run took only {took:?}");
    assert!(
        gap < LONGEST_GAP,
        "the ticker waited {gap:?} while the run took {took:?}"
    );
    Ok(())
}

/// A base of `FACTS` asserted facts over 2,000 entities, on one relation type that implies nothing, so the run reads and checks
/// them all and derives nothing
async fn seed(pool: &PgPool) -> anyhow::Result<Uuid> {
    let (org, ws, kb, etype, rel) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'runtime-test')")
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'runtime-test')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'runtime-test')",
    )
    .bind(kb)
    .bind(ws)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO entity_types (id, kb_id, key, label) VALUES ($1, $2, 'thing', 'Thing')",
    )
    .bind(etype)
    .bind(kb)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO relation_types (id, kb_id, key, label) VALUES ($1, $2, 'knows', 'knows')",
    )
    .bind(rel)
    .bind(kb)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO entities (id, kb_id, type_id, canonical_name)
         SELECT gen_random_uuid(), $1, $2, 'thing ' || n FROM generate_series(1, 2000) n",
    )
    .bind(kb)
    .bind(etype)
    .execute(pool)
    .await?;
    sqlx::query(
        "WITH e AS (SELECT array_agg(id) ids FROM entities WHERE kb_id = $1)
         INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_id, attested_from)
         SELECT gen_random_uuid(), $1, e.ids[1 + n % 2000], $2, e.ids[1 + (n / 2000 + n) % 2000],
                '2026-01-01T00:00:00Z'::timestamptz
           FROM e, generate_series(1, $3) n",
    )
    .bind(kb)
    .bind(rel)
    .bind(FACTS)
    .execute(pool)
    .await?;
    Ok(kb)
}

/// Removes the base's facts and entities. Nothing else refers to them, so the foreign-key checks are skipped where the test role may
/// (a superuser, as in CI): with them, deleting this many facts of one base takes minutes, because a check reads the base's facts
/// through its `kb_id` index for every deleted row
async fn cleanup(pool: &PgPool, kb: Uuid) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    let quick = sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *tx)
        .await
        .is_ok();
    if !quick {
        tx.rollback().await?;
        tx = pool.begin().await?;
    }
    for sql in [
        "DELETE FROM facts WHERE kb_id = $1",
        "DELETE FROM entities WHERE kb_id = $1",
    ] {
        sqlx::query(sql).bind(kb).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}
