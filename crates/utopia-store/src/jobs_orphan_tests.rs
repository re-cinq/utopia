//! A job that kills the process is not taken up again forever, and one job is queued once however many callers queue it at the
//! same moment (RC-025).
//!
//! On the internal cluster on 2026-12-02 seven identical inference jobs for one base existed at once: five were inserted within
//! four milliseconds by `reattest_facts` workers finishing together. On every start the orphan reclaim put all seven back to
//! `queued`, the worker claimed them together, and the pod was killed at its memory limit about a minute later, 10 times; the jobs
//! reached 18 attempts with a budget of 3.

use super::{enqueue_unless_queued, reclaim_orphans, running_twin_before};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use uuid::Uuid;

/// A pool of one connection: the temp table only shadows public.jobs on this connection, so the reclaim, which touches every
/// running job, cannot reach the jobs of other tests or of anything else in the database.
async fn isolated_jobs() -> anyhow::Result<Option<PgPool>> {
    let Some(url) = crate::test_db::url() else {
        return Ok(None);
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    crate::db::migrate(&pool).await?;
    sqlx::raw_sql("CREATE TEMP TABLE jobs (LIKE public.jobs INCLUDING ALL)")
        .execute(&pool)
        .await?;
    Ok(Some(pool))
}

async fn insert(
    pool: &PgPool,
    label: &str,
    status: &str,
    attempts: i32,
    max_attempts: i32,
) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "INSERT INTO jobs (kind, payload, status, attempts, max_attempts, locked_at)
         VALUES ('materialize_inferences', jsonb_build_object('label', $1::text), $2, $3, $4,
                 CASE WHEN $2 = 'running' THEN now() END)
         RETURNING id",
    )
    .bind(label)
    .bind(status)
    .bind(attempts)
    .bind(max_attempts)
    .fetch_one(pool)
    .await?)
}

#[tokio::test]
async fn a_job_that_used_its_attempts_is_not_taken_up_again_after_a_restart() -> anyhow::Result<()>
{
    let Some(pool) = isolated_jobs().await? else {
        return Ok(());
    };
    let first = insert(&pool, "first try", "running", 1, 3).await?;
    let last = insert(&pool, "last try", "running", 3, 3).await?;
    let over = insert(&pool, "over budget", "running", 18, 3).await?;
    let queued = insert(&pool, "queued", "queued", 0, 3).await?;
    let done = insert(&pool, "done", "done", 1, 3).await?;

    let (requeued, failed) = reclaim_orphans(&pool).await?;

    let rows: Vec<(i64, String, Option<String>, bool)> =
        sqlx::query_as("SELECT id, status, last_error, locked_at IS NULL FROM jobs ORDER BY id")
            .fetch_all(&pool)
            .await?;
    let of = |id: i64| rows.iter().find(|r| r.0 == id).cloned().unwrap();
    assert_eq!((requeued, failed), (1, 2), "{rows:#?}");
    assert_eq!(of(first).1, "queued", "an attempt left: queued again");
    assert!(of(first).3, "and no longer claimed");
    for id in [last, over] {
        let (_, status, error, unlocked) = of(id);
        assert_eq!(status, "failed", "{rows:#?}");
        assert!(unlocked);
        let error = error.unwrap_or_default();
        assert!(
            error.contains("process stopped") && error.contains("of 3"),
            "the reason names the stop and the budget: {error}"
        );
    }
    assert_eq!(of(queued).1, "queued");
    assert_eq!(of(done).1, "done");
    Ok(())
}

#[tokio::test]
async fn one_job_queued_by_many_callers_at_once_is_queued_once() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(32)
        .connect(&url)
        .await?;
    crate::db::migrate(&pool).await?;
    // A kind of its own, so no worker or other test sees these rows.
    let kind = format!("test_enqueue_once_{}", Uuid::now_v7().simple());
    let payload = serde_json::json!({ "kb_id": Uuid::now_v7() });
    let calls = (0..48).map(|_| {
        let (pool, kind, payload) = (pool.clone(), kind.clone(), payload.clone());
        tokio::spawn(async move { enqueue_unless_queued(&pool, &kind, payload).await })
    });
    let mut inserted = 0;
    for call in futures_util::future::join_all(calls).await {
        if call??.is_some() {
            inserted += 1;
        }
    }
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE kind = $1")
        .bind(&kind)
        .fetch_one(&pool)
        .await?;
    sqlx::query("DELETE FROM jobs WHERE kind = $1")
        .bind(&kind)
        .execute(&pool)
        .await?;
    assert_eq!(
        (queued, inserted),
        (1, 1),
        "48 callers at once queue it once"
    );
    Ok(())
}

#[tokio::test]
async fn a_whole_base_job_waits_for_an_earlier_running_twin_of_its_base() -> anyhow::Result<()> {
    let Some(pool) = isolated_jobs().await? else {
        return Ok(());
    };
    let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
    let mut ids = Vec::new();
    for (kb, status) in [
        (a, "running"),
        (a, "running"),
        (b, "running"),
        (a, "queued"),
    ] {
        ids.push(
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO jobs (kind, payload, status, locked_at)
                 VALUES ('materialize_inferences', jsonb_build_object('kb_id', $1::text), $2,
                         CASE WHEN $2 = 'running' THEN now() END)
                 RETURNING id",
            )
            .bind(kb.to_string())
            .bind(status)
            .fetch_one(&pool)
            .await?,
        );
    }
    let twin = |kb: Uuid, id: i64| {
        let pool = pool.clone();
        async move { running_twin_before(&pool, "materialize_inferences", kb, id).await }
    };
    assert!(!twin(a, ids[0]).await?, "the earliest runs");
    assert!(twin(a, ids[1]).await?, "a later one of the same base waits");
    assert!(!twin(b, ids[2]).await?, "another base does not wait");
    assert!(
        !running_twin_before(&pool, "align_phrases", a, ids[1]).await?,
        "another kind does not count"
    );
    sqlx::query("UPDATE jobs SET status = 'done' WHERE id = $1")
        .bind(ids[0])
        .execute(&pool)
        .await?;
    assert!(
        !twin(a, ids[1]).await?,
        "once the earlier one is done, it runs"
    );
    Ok(())
}
