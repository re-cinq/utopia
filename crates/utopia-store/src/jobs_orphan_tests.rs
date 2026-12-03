//! A job that kills the process is not taken up again forever, and one job is queued once however many callers queue it at the
//! same moment (RC-025).
//!
//! On the internal cluster on 2026-12-02 seven identical inference jobs for one base existed at once: five were inserted within
//! four milliseconds by `reattest_facts` workers finishing together. On every start the orphan reclaim put all seven back to
//! `queued`, the worker claimed them together, and the pod was killed at its memory limit about a minute later, 10 times; the jobs
//! reached 18 attempts with a budget of 3.

use super::{enqueue_unless_queued, reclaim_orphans, running_twin_before, Job};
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
    sqlx::raw_sql(
        "CREATE TEMP TABLE jobs (LIKE public.jobs INCLUDING ALL);
         CREATE TEMP TABLE sources (LIKE public.sources INCLUDING ALL);
         CREATE TEMP TABLE source_sync_runs (LIKE public.source_sync_runs INCLUDING ALL);
         CREATE TEMP TABLE documents (LIKE public.documents INCLUDING ALL)",
    )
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
async fn a_whole_base_job_waits_for_a_twin_of_its_base_claimed_before_it() -> anyhow::Result<()> {
    let Some(pool) = isolated_jobs().await? else {
        return Ok(());
    };
    let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
    // (base, status, claimed this many seconds ago). The older job of base `a` (lower id) was claimed last: it had waited out
    // a backoff while the newer one started, so it is the one that waits.
    let rows = [
        (a, "running", 5),
        (a, "running", 60),
        (b, "running", 1),
        (a, "queued", 0),
    ];
    let mut jobs = Vec::new();
    for (kb, status, ago) in rows {
        jobs.push(
            sqlx::query_as::<_, Job>(
                "INSERT INTO jobs (kind, payload, status, locked_at)
                 VALUES ('materialize_inferences', jsonb_build_object('kb_id', $1::text), $2,
                         now() - make_interval(secs => $3))
                 RETURNING id, kind, payload, attempts, max_attempts, locked_at",
            )
            .bind(kb.to_string())
            .bind(status)
            .bind(ago as f64)
            .fetch_one(&pool)
            .await?,
        );
    }
    let waits = |kind: &'static str, kb: Uuid, job: Job| {
        let pool = pool.clone();
        async move { running_twin_before(&pool, kind, kb, &job).await }
    };
    let inference = "materialize_inferences";
    assert!(
        waits(inference, a, jobs[0].clone()).await?,
        "the lower id claimed later waits"
    );
    assert!(
        !waits(inference, a, jobs[1].clone()).await?,
        "the one claimed first runs"
    );
    assert!(
        !waits(inference, b, jobs[2].clone()).await?,
        "another base does not wait"
    );
    assert!(
        !waits("align_phrases", a, jobs[0].clone()).await?,
        "another kind does not count"
    );
    sqlx::query("UPDATE jobs SET status = 'done' WHERE id = $1")
        .bind(jobs[1].id)
        .execute(&pool)
        .await?;
    assert!(
        !waits(inference, a, jobs[0].clone()).await?,
        "once the earlier one is done, it runs"
    );
    Ok(())
}

#[tokio::test]
async fn a_sync_that_used_its_attempts_releases_its_source() -> anyhow::Result<()> {
    let Some(pool) = isolated_jobs().await? else {
        return Ok(());
    };
    let kb = Uuid::now_v7();
    let checkpoint: chrono::DateTime<chrono::Utc> = "2026-11-30T10:00:00Z".parse()?;
    // `stopped`: its last attempt died, nothing else queued. `replaced`: same, but a sync is queued for it.
    // `retried`: attempts left, its job goes back to the queue.
    let mut sources = Vec::new();
    for name in ["stopped", "replaced", "retried"] {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO sources (id, kb_id, name, last_sync_status, sync_checkpoint)
             VALUES ($1, $2, $3, 'running', $4)",
        )
        .bind(id)
        .bind(kb)
        .bind(name)
        .bind(checkpoint)
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO source_sync_runs (id, source_id) VALUES ($1, $2)")
            .bind(Uuid::now_v7())
            .bind(id)
            .execute(&pool)
            .await?;
        sources.push(id);
    }
    let sync = |source: Uuid, status: &'static str, attempts: i32| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO jobs (kind, payload, status, attempts, max_attempts, locked_at)
                 VALUES ('sync_source', jsonb_build_object('source_id', $1::text), $2, $3, 3,
                         CASE WHEN $2 = 'running' THEN now() END)",
            )
            .bind(source.to_string())
            .bind(status)
            .bind(attempts)
            .execute(&pool)
            .await
        }
    };
    sync(sources[0], "running", 3).await?;
    sync(sources[1], "running", 3).await?;
    sync(sources[1], "queued", 0).await?;
    sync(sources[2], "running", 1).await?;

    reclaim_orphans(&pool).await?;

    type SyncState = (
        String,
        Option<String>,
        Option<chrono::DateTime<chrono::Utc>>,
        String,
        bool,
    );
    let state = |id: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, SyncState>(
                "SELECT s.last_sync_status, s.last_sync_error, s.sync_checkpoint, r.status,
                        coalesce(s.last_sync_at > now() - interval '1 minute', false)
                   FROM sources s JOIN source_sync_runs r ON r.source_id = s.id WHERE s.id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
        }
    };
    let (status, error, kept, run, synced_now) = state(sources[0]).await?;
    assert_eq!((status.as_str(), run.as_str()), ("failed", "failed"));
    assert!(error.unwrap_or_default().contains("process stopped"));
    assert_eq!(kept, Some(checkpoint), "the checkpoint does not move");
    assert!(
        synced_now,
        "recorded as a sync at this time, so it is not due again at once"
    );
    let (status, _, _, run, synced_now) = state(sources[1]).await?;
    assert_eq!(
        (status.as_str(), run.as_str(), synced_now),
        ("running", "failed", false),
        "a queued sync sets the source's status itself, but the dead run is closed"
    );
    let (status, _, _, run, _) = state(sources[2]).await?;
    assert_eq!(
        (status.as_str(), run.as_str()),
        ("running", "running"),
        "a sync with attempts left is queued again and keeps its run"
    );
    Ok(())
}

#[tokio::test]
async fn an_extraction_that_used_its_attempts_fails_its_document() -> anyhow::Result<()> {
    let Some(pool) = isolated_jobs().await? else {
        return Ok(());
    };
    let kb = Uuid::now_v7();
    // `stopped`: its last attempt died. `replaced`: same, but another extraction of it is queued. `retried`: attempts left.
    let mut documents = Vec::new();
    for name in ["stopped", "replaced", "retried"] {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO documents (id, kb_id, filename, sha256, graph_status)
             VALUES ($1, $2, $3, $3, 'extracting')",
        )
        .bind(id)
        .bind(kb)
        .bind(name)
        .execute(&pool)
        .await?;
        documents.push(id);
    }
    let extraction = |document: Uuid, kind: &'static str, status: &'static str, attempts: i32| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO jobs (kind, payload, status, attempts, max_attempts, locked_at)
                 VALUES ($1, jsonb_build_object('document_id', $2::text), $3, $4, 3,
                         CASE WHEN $3 = 'running' THEN now() END)",
            )
            .bind(kind)
            .bind(document.to_string())
            .bind(status)
            .bind(attempts)
            .execute(&pool)
            .await
        }
    };
    extraction(documents[0], "extract_statements", "running", 3).await?;
    extraction(documents[1], "extract_document", "running", 3).await?;
    extraction(documents[1], "extract_statements", "queued", 0).await?;
    extraction(documents[2], "extract_document", "running", 1).await?;

    reclaim_orphans(&pool).await?;

    let graph = |id: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (String, Option<String>)>(
                "SELECT graph_status, graph_error FROM documents WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
        }
    };
    let (status, error) = graph(documents[0]).await?;
    assert_eq!(status, "failed");
    assert!(error.unwrap_or_default().contains("process stopped"));
    assert_eq!(
        graph(documents[1]).await?.0,
        "extracting",
        "the queued extraction takes it"
    );
    assert_eq!(
        graph(documents[2]).await?.0,
        "extracting",
        "its own job is queued again"
    );
    Ok(())
}

#[tokio::test]
async fn a_processing_that_used_its_attempts_fails_its_document() -> anyhow::Result<()> {
    let Some(pool) = isolated_jobs().await? else {
        return Ok(());
    };
    let (stopped, replaced) = (Uuid::now_v7(), Uuid::now_v7());
    for id in [stopped, replaced] {
        sqlx::query(
            "INSERT INTO documents (id, kb_id, filename, sha256, status)
             VALUES ($1, $2, $1::text, $1::text, 'embedding')",
        )
        .bind(id)
        .bind(Uuid::now_v7())
        .execute(&pool)
        .await?;
    }
    for (document, status, attempts) in [
        (stopped, "running", 3),
        (replaced, "running", 3),
        (replaced, "queued", 0),
    ] {
        sqlx::query(
            "INSERT INTO jobs (kind, payload, status, attempts, max_attempts, locked_at)
             VALUES ('process_document', jsonb_build_object('document_id', $1::text), $2, $3, 3,
                     CASE WHEN $2 = 'running' THEN now() END)",
        )
        .bind(document.to_string())
        .bind(status)
        .bind(attempts)
        .execute(&pool)
        .await?;
    }

    reclaim_orphans(&pool).await?;

    let of = |id: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (String, Option<String>)>(
                "SELECT status, error FROM documents WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
        }
    };
    let (status, error) = of(stopped).await?;
    assert_eq!(
        status, "failed",
        "\"process again\" is offered for a failed document"
    );
    assert!(error.unwrap_or_default().contains("process stopped"));
    assert_eq!(
        of(replaced).await?.0,
        "embedding",
        "the queued processing takes it"
    );
    Ok(())
}

#[tokio::test]
async fn a_payload_without_a_valid_id_does_not_stop_the_reclaim() -> anyhow::Result<()> {
    let Some(pool) = isolated_jobs().await? else {
        return Ok(());
    };
    let mut ids = Vec::new();
    for (kind, payload, attempts) in [
        (
            "sync_source",
            serde_json::json!({ "source_id": "not-a-uuid" }),
            3,
        ),
        (
            "extract_document",
            serde_json::json!({ "document_id": "" }),
            3,
        ),
        (
            "process_document",
            serde_json::json!({ "document_id": 7 }),
            3,
        ),
        (
            "embed_names",
            serde_json::json!({ "kb_id": Uuid::now_v7() }),
            1,
        ),
    ] {
        ids.push(
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO jobs (kind, payload, status, attempts, max_attempts, locked_at)
                 VALUES ($1, $2, 'running', $3, 3, now()) RETURNING id",
            )
            .bind(kind)
            .bind(payload)
            .bind(attempts)
            .fetch_one(&pool)
            .await?,
        );
    }

    let (requeued, failed) = reclaim_orphans(&pool).await?;

    assert_eq!((requeued, failed), (1, 3));
    let running: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE status = 'running'")
        .fetch_one(&pool)
        .await?;
    assert_eq!(running, 0, "no job is left running");
    Ok(())
}

#[tokio::test]
async fn a_document_whose_processing_and_extraction_both_stopped_gets_both_failed(
) -> anyhow::Result<()> {
    let Some(pool) = isolated_jobs().await? else {
        return Ok(());
    };
    let document = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO documents (id, kb_id, filename, sha256, status, graph_status)
         VALUES ($1, $2, $1::text, $1::text, 'embedding', 'extracting')",
    )
    .bind(document)
    .bind(Uuid::now_v7())
    .execute(&pool)
    .await?;
    for kind in ["process_document", "extract_statements"] {
        sqlx::query(
            "INSERT INTO jobs (kind, payload, status, attempts, max_attempts, locked_at)
             VALUES ($1, jsonb_build_object('document_id', $2::text), 'running', 3, 3, now())",
        )
        .bind(kind)
        .bind(document.to_string())
        .execute(&pool)
        .await?;
    }

    reclaim_orphans(&pool).await?;

    let (status, graph_status): (String, String) =
        sqlx::query_as("SELECT status, graph_status FROM documents WHERE id = $1")
            .bind(document)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        (status.as_str(), graph_status.as_str()),
        ("failed", "failed"),
        "two closings of one document in one statement both land"
    );
    Ok(())
}
