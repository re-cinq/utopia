//! RC-021: a push that finds its document in the trash waits for the restore, not for the recompute of the attestations.
//!
//! - `restore_queueing_reattest` returns with the document live and the facts revived, one `narrow_reattest` task queued (once it has run, one `reattest_facts`), and the attestation not yet moved;
//! - `restore` (a person's undo) still recomputes before it returns and leaves no task behind;
//! - running the queued task moves the attestation, so nothing is lost.
//!
//! Skipped rather than failed when `UTOPIA_DATABASE_URL` is not set. It builds and tears down its own data and never touches an existing DB.

use chrono::{DateTime, TimeZone, Utc};
use sqlx::PgPool;
use utopia_store::graph::{self, FactObject};
use uuid::Uuid;

const ORG: &str = "push-restore-leaves-the-recompute-to-a-worker-test";

fn day(y: i32, m: u32, d: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap()
}

async fn attested(pool: &PgPool, fact: Uuid) -> anyhow::Result<Option<DateTime<Utc>>> {
    Ok(
        sqlx::query_scalar("SELECT attested_from FROM facts WHERE id = $1")
            .bind(fact)
            .fetch_one(pool)
            .await?,
    )
}

async fn queued_reattests(pool: &PgPool, kb: Uuid) -> anyhow::Result<Vec<serde_json::Value>> {
    Ok(sqlx::query_scalar(
        "SELECT payload FROM jobs
          WHERE kind = 'reattest_facts' AND status = 'queued' AND payload->>'kb_id' = $1",
    )
    .bind(kb.to_string())
    .fetch_all(pool)
    .await?)
}

async fn document(pool: &PgPool, kb: Uuid, own: DateTime<Utc>) -> anyhow::Result<(Uuid, Uuid)> {
    let (doc, chunk) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO documents (id, kb_id, filename, sha256, doc_time, doc_time_source)
         VALUES ($1, $2, $3, $3, $4, 'content')",
    )
    .bind(doc)
    .bind(kb)
    .bind(format!("doc-{doc}.md"))
    .bind(own)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES ($1, $2, $3, 0, $4)",
    )
    .bind(chunk)
    .bind(kb)
    .bind(doc)
    .bind("码表所属市场为全球。")
    .execute(pool)
    .await?;
    Ok((doc, chunk))
}

#[tokio::test]
async fn a_push_restore_returns_before_the_recompute_and_a_person_s_undo_does_not(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    sqlx::query("DELETE FROM organizations WHERE name = $1")
        .bind(ORG)
        .execute(&pool)
        .await?;
    let (org, ws, kb, watch, market) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','{ORG}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','{ORG}');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','{ORG}');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES
             ('{watch}','{kb}','码表'), ('{market}','{kb}','全球');"
    ))
    .execute(&pool)
    .await?;

    let run = async {
        let (early, early_chunk) = document(&pool, kb, day(2020, 1, 1)).await?;
        let (_late, late_chunk) = document(&pool, kb, day(2021, 1, 1)).await?;
        let (fact, _) = graph::insert_open_statement(
            &pool,
            kb,
            watch,
            "所属市场为",
            FactObject::Entity(market),
            None,
            0.9,
        )
        .await?;
        for chunk in [early_chunk, late_chunk] {
            graph::add_evidence(&pool, fact, chunk, Some("码表所属市场为全球"), None).await?;
        }
        utopia_store::documents::reattest_facts(&pool, kb, &[fact]).await?;
        utopia_store::documents::delete(&pool, kb, early, None).await?;
        let deleted = attested(&pool, fact).await?;

        // a push finds the document in the trash; the mark a tombstone left on it goes with the restore
        sqlx::query("UPDATE documents SET missing_since = now() WHERE id = $1")
            .bind(early)
            .execute(&pool)
            .await?;
        let doc =
            utopia_store::documents::restore_queueing_reattest(&pool, kb, early, true).await?;
        let still_marked: bool =
            sqlx::query_scalar("SELECT missing_since IS NOT NULL FROM documents WHERE id = $1")
                .bind(early)
                .fetch_one(&pool)
                .await?;
        anyhow::ensure!(
            !still_marked,
            "a restored document must not stay marked missing"
        );
        crate::a_delete_narrows_after_its_source::run_queued_narrowings(&pool, kb).await?;
        let queued = queued_reattests(&pool, kb).await?;
        let waiting = attested(&pool, fact).await?;
        let fact_ids: Vec<Uuid> = serde_json::from_value(queued[0]["fact_ids"].clone())?;
        utopia_store::documents::reattest_facts(&pool, kb, &fact_ids).await?;
        let after_job = attested(&pool, fact).await?;

        // a person's undo recomputes before it returns
        utopia_store::documents::delete(&pool, kb, early, None).await?;
        sqlx::query("DELETE FROM jobs WHERE kind = 'reattest_facts' AND payload->>'kb_id' = $1")
            .bind(kb.to_string())
            .execute(&pool)
            .await?;
        utopia_store::documents::restore(&pool, kb, early).await?;
        let undone = (
            attested(&pool, fact).await?,
            queued_reattests(&pool, kb).await?.len(),
        );

        anyhow::Ok((
            deleted,
            doc.deleted_at.is_none(),
            queued.len(),
            waiting,
            after_job,
            undone,
        ))
    }
    .await;

    sqlx::query("DELETE FROM jobs WHERE kind IN ('reattest_facts', 'narrow_reattest', 'process_document') AND (payload->>'kb_id' = $1 OR payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id = $2))")
        .bind(kb.to_string())
        .bind(kb)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    let (deleted, live, queued, waiting, after_job, undone) = run?;
    assert_eq!(
        (deleted, live, queued, waiting, after_job, undone),
        (
            Some(day(2021, 1, 1)),
            true,
            1,
            Some(day(2021, 1, 1)),
            Some(day(2020, 1, 1)),
            (Some(day(2020, 1, 1)), 0),
        )
    );
    Ok(())
}
