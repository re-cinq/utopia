use super::{enqueue_extraction_tx, mark_failed, DeferredExtraction, Job};
use serde_json::json;
use sqlx::PgPool;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;
use uuid::Uuid;

async fn running_extraction(pool: &PgPool, doc: Uuid, expired: bool) -> anyhow::Result<Job> {
    let mut tx = pool.begin().await?;
    let mut payload = json!({ "document_id": doc });
    if expired {
        payload["deferred_since"] = json!("2000-01-01T00:00:00Z");
    }
    let id = enqueue_extraction_tx(&mut tx, payload, 1).await?.unwrap();
    let job = sqlx::query_as(
        "UPDATE jobs SET status='running', attempts=1, locked_at=now()
         WHERE id=$1 RETURNING id, kind, payload, attempts, max_attempts, locked_at",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(job)
}

#[tokio::test]
async fn when_both_extractions_defer_the_newer_claim_retains_the_retry() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, ws, kb, doc) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','replacement-{org}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','replacement');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','replacement');
         INSERT INTO documents(id,kb_id,filename,sha256,graph_status)
         VALUES ('{doc}','{kb}','test.txt','x','extracting');
         INSERT INTO document_versions(id,document_id,version,sha256)
         VALUES (gen_random_uuid(),'{doc}',1,'x');"
    ))
    .execute(&pool)
    .await?;
    let failure_emitted = Arc::new(AtomicBool::new(false));
    let err = anyhow::anyhow!("graph rebuild in progress")
        .context(utopia_core::Deferred::new(Duration::from_secs(10)))
        .context(DeferredExtraction {
            document_id: doc,
            version: 1,
            epoch: crate::documents::extract_epoch(&pool, doc).await?,
            on_failure_committed: Arc::new({
                let emitted = Arc::clone(&failure_emitted);
                move || emitted.store(true, Ordering::SeqCst)
            }),
        });
    let result: anyhow::Result<()> = async {
        for (expired, older_first) in [(true, true), (false, true), (false, false)] {
            let older = running_extraction(&pool, doc, expired).await?;
            let newer = running_extraction(&pool, doc, false).await?;
            let order = if older_first {
                [&older, &newer]
            } else {
                [&newer, &older]
            };
            for job in order {
                mark_failed(&pool, job, &err).await?;
            }
            let state: (String, String, String) = sqlx::query_as(
                "SELECT older.status, newer.status, d.graph_status
                 FROM jobs older, jobs newer, documents d
                 WHERE older.id=$1 AND newer.id=$2 AND d.id=$3",
            )
            .bind(older.id)
            .bind(newer.id)
            .bind(doc)
            .fetch_one(&pool)
            .await?;
            anyhow::ensure!(
                state == ("done".into(), "queued".into(), "extracting".into())
                    && !failure_emitted.load(Ordering::SeqCst),
                "expired={expired}, older_first={older_first}: {state:?}"
            );
            sqlx::query("DELETE FROM jobs WHERE id IN ($1,$2)")
                .bind(older.id)
                .bind(newer.id)
                .execute(&pool)
                .await?;
        }
        Ok(())
    }
    .await;
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM jobs WHERE payload->>'document_id'=$1")
        .bind(doc.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id=$1")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    result
}
