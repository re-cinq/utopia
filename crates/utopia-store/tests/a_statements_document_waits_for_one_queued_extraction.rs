//! Migration 9027 deletes duplicate untouched `extract_statements` jobs queued for the same document and the same proposer,
//! keeping the earliest, as 0128 does for `extract_document`. A retried, a running and another proposer's job stay.
//!
//! This DELETE does not filter by kb and looks at extractions queued across the whole DB, so it is its own binary (for why, see `store/main.rs`).

use sqlx::PgPool;
use uuid::Uuid;

const MIGRATION: &str = include_str!(
    "../../../migrations/9027_a_statements_document_waits_for_one_queued_extraction.sql"
);

async fn queue(
    pool: &PgPool,
    document: Uuid,
    proposer: Option<Uuid>,
    status: &str,
    attempts: i32,
) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "INSERT INTO jobs (kind, payload, status, attempts)
         VALUES ('extract_statements', $1, $2, $3) RETURNING id",
    )
    .bind(serde_json::json!({ "document_id": document, "proposed_by": proposer }))
    .bind(status)
    .bind(attempts)
    .fetch_one(pool)
    .await?)
}

#[tokio::test]
async fn the_repeated_statements_extractions_of_one_proposal_are_removed_keeping_the_oldest(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (document, alice, bob) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("DROP INDEX IF EXISTS jobs_one_queued_statements_extraction")
        .execute(&pool)
        .await?;
    let oldest = queue(&pool, document, Some(alice), "queued", 0).await?;
    let failed_before = queue(&pool, document, Some(alice), "queued", 1).await?;
    let running = queue(&pool, document, Some(alice), "running", 0).await?;
    queue(&pool, document, Some(alice), "queued", 0).await?;
    queue(&pool, document, Some(alice), "queued", 0).await?;
    let by_bob = queue(&pool, document, Some(bob), "queued", 0).await?;
    let by_nobody = queue(&pool, document, None, "queued", 0).await?;

    sqlx::raw_sql(MIGRATION).execute(&pool).await?;
    sqlx::raw_sql(MIGRATION).execute(&pool).await?;
    let kept: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM jobs
          WHERE kind = 'extract_statements' AND payload->>'document_id' = $1 ORDER BY id",
    )
    .bind(document.to_string())
    .fetch_all(&pool)
    .await?;
    let second = queue(&pool, document, Some(alice), "queued", 0).await;

    sqlx::query(
        "DELETE FROM jobs WHERE kind = 'extract_statements' AND payload->>'document_id' = $1",
    )
    .bind(document.to_string())
    .execute(&pool)
    .await?;
    pool.close().await;
    assert_eq!(
        kept,
        vec![oldest, failed_before, running, by_bob, by_nobody]
    );
    assert!(
        second.is_err(),
        "the index refuses a second untouched queued extraction"
    );
    Ok(())
}
