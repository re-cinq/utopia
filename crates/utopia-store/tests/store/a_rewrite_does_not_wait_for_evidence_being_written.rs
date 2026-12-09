//! Closing a statement does not wait for a transaction that only links or writes evidence onto it
//! (RC-018).
//!
//! A foreign key check takes `FOR KEY SHARE` on the referenced row. A `materialize` run links its
//! typed rows to their statements inside one transaction (RC-015), so on a large base it holds that
//! lock on statements for hours. A close that locked its row `FOR UPDATE` waited for all of it: on
//! the internal cluster on 2026-12-01, 27 connections closing statements waited up to 55 minutes
//! behind one recompute, and the worker pool ran out of connections. A statement is now locked
//! `FOR NO KEY UPDATE`; a typed row keeps `FOR UPDATE`, because a recompute writes typed rows after
//! it took `FOR KEY SHARE` on them.
//!
//! What the stronger lock also did still holds: `graph::add_evidence` locks `FOR SHARE` and waits
//! for a close in progress; `pushed_memo::carry_over` waits for it too and then does not reuse the
//! statement. Neither leaves evidence on the voided row.

use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

fn day(s: &str) -> chrono::DateTime<chrono::Utc> {
    format!("{s}T00:00:00Z").parse().expect("fixed day")
}

/// Waits until some connection is waiting for a lock that `holder` holds.
async fn until_blocked_by(pool: &PgPool, holder: i32) -> anyhow::Result<()> {
    for _ in 0..500 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
              WHERE wait_event_type = 'Lock' AND $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(holder)
        .fetch_one(pool)
        .await?;
        if waiting {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    anyhow::bail!("nothing waited for the lock")
}

#[tokio::test]
async fn closing_a_statement_does_not_wait_for_its_foreign_key_checks() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    utopia_store::db::migrate(&pool).await?;
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let later_chunk = Uuid::now_v7();
    let (doc, old_chunk, new_chunk, other_chunk, ent) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let (statement, typed, added, reused) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations (id, name) VALUES ('{org}', 'rewrite-lock');
         INSERT INTO workspaces (id, org_id, name) VALUES ('{ws}', '{org}', 'rewrite-lock');
         INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ('{kb}', '{ws}', 'rewrite-lock');
         INSERT INTO documents (id, kb_id, filename, sha256, status, external_key)
           VALUES ('{doc}', '{kb}', 'a.md', '{doc}', 'ready', 'file:///a.md');
         INSERT INTO chunks (id, kb_id, document_id, seq, text, superseded_at, extracted_at)
           VALUES ('{old_chunk}', '{kb}', '{doc}', 0, 'old', now(), now());
         INSERT INTO chunks (id, kb_id, document_id, seq, text)
           VALUES ('{new_chunk}', '{kb}', '{doc}', 0, 'new'), ('{other_chunk}', '{kb}', '{doc}', 1, 'y'),
                  ('{later_chunk}', '{kb}', '{doc}', 0, 'later');
         INSERT INTO entities (id, kb_id, canonical_name) VALUES ('{ent}', '{kb}', 'e');
         INSERT INTO facts (id, kb_id, subject_id, object_id, confidence, valid_from, valid_from_precision, layer, phrase)
           VALUES ('{statement}', '{kb}', '{ent}', '{ent}', 0.9, '2023-01-01', 'day', 'open', 'meets'),
                  ('{typed}', '{kb}', '{ent}', '{ent}', 0.9, '2023-01-01', 'day', 'typed', NULL),
                  ('{added}', '{kb}', '{ent}', '{ent}', 0.9, '2023-01-01', 'day', 'open', 'meets'),
                  ('{reused}', '{kb}', '{ent}', '{ent}', 0.9, '2023-01-01', 'day', 'open', 'meets');
         INSERT INTO fact_evidence (fact_id, chunk_id, quote, document_id, doc_version)
           VALUES ('{reused}', '{old_chunk}', 'old', '{doc}', 1);
         INSERT INTO pushed_statement_writes (chunk_id, ord, key, fact_id)
           VALUES ('{old_chunk}', 0, 'k', '{reused}');"
    ))
    .execute(&pool)
    .await?;

    let result = async {
        // 1. A transaction that only wrote evidence onto a statement holds `FOR KEY SHARE` on it
        //    until it ends, as a recompute does on the statements it links; the close goes through.
        let mut copying = pool.begin().await?;
        sqlx::query(
            "INSERT INTO fact_evidence (fact_id, chunk_id, quote, document_id, doc_version)
             VALUES ($1, $2, 'copied', $3, 1), ($4, $2, 'copied', $3, 1)",
        )
        .bind(statement)
        .bind(other_chunk)
        .bind(doc)
        .bind(typed)
        .execute(&mut *copying)
        .await?;
        let copying_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *copying)
            .await?;
        let closed = tokio::time::timeout(
            Duration::from_secs(5),
            utopia_store::temporal::close_superseded(&pool, statement, day("2024-01-01"), "day"),
        )
        .await;

        // 2. A typed row still waits: a recompute writes typed rows after it linked them.
        let closing_typed = tokio::spawn({
            let pool = pool.clone();
            async move {
                utopia_store::temporal::close_superseded(&pool, typed, day("2024-01-01"), "day")
                    .await
            }
        });
        let typed_waited = until_blocked_by(&pool, copying_pid).await;
        copying.rollback().await?;
        let closed = closed
            .map_err(|_| anyhow::anyhow!("closing the statement waited for the evidence"))??;
        assert!(closed.is_some(), "the live statement was closed");
        typed_waited?;
        assert!(
            tokio::time::timeout(Duration::from_secs(5), closing_typed)
                .await???
                .is_some(),
            "the typed row was closed once the evidence was gone"
        );

        // 3. A close in progress still holds off `add_evidence`, which lands on the row it wrote.
        let mut closing = pool.begin().await?;
        let closing_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *closing)
            .await?;
        let correction = utopia_store::temporal::close_superseded(
            &mut *closing,
            added,
            day("2024-01-01"),
            "day",
        )
        .await?
        .expect("the live statement was closed");
        let adding = tokio::spawn({
            let pool = pool.clone();
            async move {
                utopia_store::graph::add_evidence(&pool, added, other_chunk, Some("added"), None)
                    .await
            }
        });
        until_blocked_by(&pool, closing_pid).await?;
        closing.commit().await?;
        tokio::time::timeout(Duration::from_secs(5), adding).await???;
        let on: Vec<Uuid> = sqlx::query_scalar(
            "SELECT fact_id FROM fact_evidence WHERE chunk_id = $1 AND quote = 'added'",
        )
        .bind(other_chunk)
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            on,
            vec![correction],
            "the evidence landed on the row the close wrote"
        );

        // 4. A re-push waits for a statement locked only briefly and then reuses it.
        let mut holding = pool.begin().await?;
        let holding_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *holding)
            .await?;
        sqlx::query("SELECT 1 FROM facts WHERE id = $1 FOR NO KEY UPDATE")
            .bind(reused)
            .execute(&mut *holding)
            .await?;
        let carrying = tokio::spawn({
            let pool = pool.clone();
            async move {
                utopia_store::pushed_memo::carry_over(&pool, doc, new_chunk, &["k".to_string()])
                    .await
            }
        });
        until_blocked_by(&pool, holding_pid).await?;
        holding.rollback().await?;
        let carried = tokio::time::timeout(Duration::from_secs(5), carrying).await???;
        assert_eq!(
            carried.get(&0),
            Some(&reused),
            "the live statement was reused"
        );

        // 5. A re-push waits for a close in progress and then does not reuse the statement: no
        //    evidence and no memo row lands on it.
        let mut closing = pool.begin().await?;
        let closing_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *closing)
            .await?;
        utopia_store::temporal::close_superseded(&mut *closing, reused, day("2024-01-01"), "day")
            .await?
            .expect("the live statement was closed");
        let carrying = tokio::spawn({
            let pool = pool.clone();
            async move {
                utopia_store::pushed_memo::carry_over(&pool, doc, later_chunk, &["k".to_string()])
                    .await
            }
        });
        until_blocked_by(&pool, closing_pid).await?;
        closing.commit().await?;
        let carried = tokio::time::timeout(Duration::from_secs(5), carrying).await???;
        assert!(carried.is_empty(), "the voided statement was not reused");
        let landed: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM fact_evidence WHERE chunk_id = $1)
                  + (SELECT count(*) FROM pushed_statement_writes WHERE chunk_id = $1)",
        )
        .bind(later_chunk)
        .fetch_one(&pool)
        .await?;
        assert_eq!(landed, 0, "nothing was copied onto the voided statement");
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
