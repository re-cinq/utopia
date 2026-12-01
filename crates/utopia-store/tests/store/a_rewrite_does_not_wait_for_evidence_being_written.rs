//! Closing a row does not wait for a transaction that is only writing evidence onto it (RC-017).
//!
//! Writing a `fact_evidence` row takes `FOR KEY SHARE` on its fact through the foreign key. A
//! `materialize` run copies evidence onto every live typed row of a base inside its recompute
//! (RC-015), so on a large base it holds that lock on every typed row for hours. A rewrite that
//! locked its row `FOR UPDATE` waited for all of it: on the internal cluster on 2026-12-01 27
//! connections waited up to 55 minutes behind one recompute, and the worker pool ran out of
//! connections. A rewrite now locks `FOR NO KEY UPDATE`, which a foreign key check does not block.
//!
//! What the stronger lock also did still holds: evidence written through `graph::add_evidence`
//! takes `FOR SHARE`, waits for a rewrite in progress, and lands on the row it was rewritten into.

use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

fn day(s: &str) -> chrono::DateTime<chrono::Utc> {
    format!("{s}T00:00:00Z").parse().expect("fixed day")
}

#[tokio::test]
async fn a_close_does_not_wait_for_evidence_being_copied_and_evidence_waits_for_a_close(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    utopia_store::db::migrate(&pool).await?;
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (doc, chunk, other_chunk, ent) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let (copied, added) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations (id, name) VALUES ('{org}', 'rewrite-lock');
         INSERT INTO workspaces (id, org_id, name) VALUES ('{ws}', '{org}', 'rewrite-lock');
         INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ('{kb}', '{ws}', 'rewrite-lock');
         INSERT INTO documents (id, kb_id, filename, sha256, status, external_key)
           VALUES ('{doc}', '{kb}', 'a.md', '{doc}', 'ready', 'file:///a.md');
         INSERT INTO chunks (id, kb_id, document_id, seq, text)
           VALUES ('{chunk}', '{kb}', '{doc}', 0, 'x'), ('{other_chunk}', '{kb}', '{doc}', 1, 'y');
         INSERT INTO entities (id, kb_id, canonical_name) VALUES ('{ent}', '{kb}', 'e');
         INSERT INTO facts (id, kb_id, subject_id, object_id, confidence, valid_from, valid_from_precision)
           VALUES ('{copied}', '{kb}', '{ent}', '{ent}', 0.9, '2023-01-01', 'day'),
                  ('{added}', '{kb}', '{ent}', '{ent}', 0.9, '2023-01-01', 'day');"
    ))
    .execute(&pool)
    .await?;

    let result = async {
        // 1. A transaction that only writes evidence onto the row, as `copy_provenance` does,
        //    holds `FOR KEY SHARE` on it until it ends; the close goes through meanwhile.
        let mut copying = pool.begin().await?;
        sqlx::query(
            "INSERT INTO fact_evidence (fact_id, chunk_id, quote, document_id, doc_version)
             VALUES ($1, $2, 'copied', $3, 1)",
        )
        .bind(copied)
        .bind(chunk)
        .bind(doc)
        .execute(&mut *copying)
        .await?;
        let closed = tokio::time::timeout(
            Duration::from_secs(5),
            utopia_store::temporal::close_superseded(&pool, copied, day("2024-01-01"), "day"),
        )
        .await;
        copying.rollback().await?;
        let closed = closed
            .map_err(|_| anyhow::anyhow!("the close waited for the evidence being copied"))??;
        assert!(closed.is_some(), "the live row was closed");

        // 2. A close in progress still holds off `add_evidence` (`FOR SHARE`), which then lands
        //    on the row the close wrote.
        let mut closing = pool.begin().await?;
        let correction = utopia_store::temporal::close_superseded(
            &mut *closing,
            added,
            day("2024-01-01"),
            "day",
        )
        .await?
        .expect("the live row was closed");
        let adding = tokio::spawn({
            let pool = pool.clone();
            async move {
                utopia_store::graph::add_evidence(&pool, added, other_chunk, Some("added"), None)
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            !adding.is_finished(),
            "evidence did not wait for the close in progress"
        );
        closing.commit().await?;
        tokio::time::timeout(Duration::from_secs(5), adding).await???;
        let on: Vec<Uuid> = sqlx::query_scalar(
            "SELECT fact_id FROM fact_evidence WHERE chunk_id = $1 ORDER BY fact_id",
        )
        .bind(other_chunk)
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            on,
            vec![correction],
            "the evidence landed on the row the close wrote"
        );
        anyhow::Ok(())
    }
    .await;

    sqlx::query("DELETE FROM knowledge_bases WHERE id = $1")
        .bind(kb)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    result
}
