//! What one base still has queued or running, per kind of job (RC-072). A job finds its base as the queue gauge
//! places it; a queued job that is not due yet counts as scheduled; finished and failed jobs and other bases' jobs
//! are left out. The test builds and removes its own base, and is skipped without `UTOPIA_DATABASE_URL`.

use serde_json::json;
use sqlx::PgPool;
use utopia_store::jobs::{self, PendingKind};
use uuid::Uuid;

#[tokio::test]
async fn a_base_counts_its_due_scheduled_and_running_jobs_per_kind() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let [org, ws, kb, other_kb, doc, source] = [(); 6].map(|_| Uuid::now_v7());
    sqlx::query(
        "WITH o AS (INSERT INTO organizations (id, name) VALUES ($1, 'pending-test')),
              w AS (INSERT INTO workspaces (id, org_id, name) VALUES ($2, $1, 'pending-test')),
              k AS (INSERT INTO knowledge_bases (id, workspace_id, name)
                    VALUES ($3, $2, 'pending-test'), ($6, $2, 'pending-test-other')),
              s AS (INSERT INTO sources (id, kb_id, name) VALUES ($4, $3, 'pending-test'))
         INSERT INTO documents (id, kb_id, filename, sha256) VALUES ($5, $3, 'q.txt', 'q')",
    )
    .bind(org)
    .bind(ws)
    .bind(kb)
    .bind(source)
    .bind(doc)
    .bind(other_kb)
    .execute(&pool)
    .await?;
    // Kinds of this test only, so that the rows are its own
    let (first, second) = (format!("a-{kb}"), format!("b-{kb}"));
    let run = async {
        anyhow::ensure!(jobs::pending_by_kind(&pool, kb).await?.is_empty());
        // Each time names UTC: a bare date would be midnight in the session's time zone
        for (kind, status, payload, run_at) in [
            (&first, "queued", json!({ "kb_id": kb }), "2020-01-01T00:00:00Z"),
            (&first, "queued", json!({ "document_id": doc }), "2021-01-01T00:00:00Z"),
            (&first, "queued", json!({ "kb_id": kb }), "2999-01-01T00:00:00Z"),
            (&first, "running", json!({ "source_id": source }), "2022-01-01T00:00:00Z"),
            (&second, "queued", json!({ "kb_id": kb }), "2999-06-01T00:00:00Z"),
            (&second, "done", json!({ "kb_id": kb }), "2020-01-01T00:00:00Z"),
            (&second, "failed", json!({ "kb_id": kb }), "2020-01-01T00:00:00Z"),
            (&second, "running", json!({ "kb_id": other_kb }), "2020-01-01T00:00:00Z"),
            (&second, "queued", json!({ "kb_id": "not-a-uuid" }), "2020-01-01T00:00:00Z"),
        ] {
            sqlx::query(
                "INSERT INTO jobs (kind, payload, status, run_at) VALUES ($1, $2, $3, $4::timestamptz)",
            )
            .bind(kind)
            .bind(payload)
            .bind(status)
            .bind(run_at)
            .execute(&pool)
            .await?;
        }
        Ok::<_, anyhow::Error>((
            jobs::pending_by_kind(&pool, kb).await?,
            jobs::pending_by_kind(&pool, other_kb).await?,
        ))
    }
    .await;
    let _ = sqlx::query("DELETE FROM jobs WHERE kind = ANY($1)")
        .bind([&first, &second])
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await;
    let (own, other) = run?;
    let at = |date: &str| format!("{date}T00:00:00Z").parse().unwrap();
    let row = |kind: &String, queued, scheduled, running, oldest| PendingKind {
        kind: kind.clone(),
        queued,
        scheduled,
        running,
        oldest: at(oldest),
    };
    assert_eq!(
        own,
        vec![
            row(&first, 2, 1, 1, "2020-01-01"),
            row(&second, 0, 1, 0, "2999-06-01"),
        ]
    );
    assert_eq!(other, vec![row(&second, 0, 0, 1, "2020-01-01")]);
    Ok(())
}
