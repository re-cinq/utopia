//! RC-033: the `reattest_facts` task queues a derivation run only when its recompute wrote something.
//!
//! - A recompute that leaves every witness as it was queues no run;
//! - one that moves a witness queues one run for the base, and a second one beside a queued run queues no other;
//! - a base that does not derive gets none;
//! - a task that owes a run queues it though nothing was written; a restore that revives a fact marks its task so, and a compaction keeps a marked task.
//!
//! Without `UTOPIA_DATABASE_URL` it skips rather than fails. It sets up and tears down its own data and never touches an existing database.

use chrono::{DateTime, TimeZone, Utc};
use sqlx::PgPool;
use utopia_store::documents::{self, reattest_facts_task};
use utopia_store::graph::{self, FactObject};
use uuid::Uuid;

const ORG: &str = "a-recompute-that-changes-nothing-queues-no-derivation-test";

fn day(y: i32, m: u32, d: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap()
}

/// Derivation runs waiting for this base
async fn runs(pool: &PgPool, kb: Uuid) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM jobs
          WHERE kind = 'materialize_inferences' AND status = 'queued' AND payload->>'kb_id' = $1",
    )
    .bind(kb.to_string())
    .fetch_one(pool)
    .await?)
}

async fn clear(pool: &PgPool, kb: Uuid) -> anyhow::Result<()> {
    sqlx::query(
        "DELETE FROM jobs WHERE kind IN ('materialize_inferences', 'reattest_facts', 'narrow_reattest', 'process_document')
            AND (payload->>'kb_id' = $1
                 OR payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id = $2))",
    )
    .bind(kb.to_string())
    .bind(kb)
    .execute(pool)
    .await?;
    Ok(())
}

/// The `derive` mark of each recompute task waiting for this base
async fn marks(pool: &PgPool, kb: Uuid) -> anyhow::Result<Vec<Option<bool>>> {
    Ok(sqlx::query_scalar(
        "SELECT (payload->>'derive')::boolean FROM jobs
          WHERE kind = 'reattest_facts' AND status = 'queued' AND payload->>'kb_id' = $1",
    )
    .bind(kb.to_string())
    .fetch_all(pool)
    .await?)
}

/// A stale witness, so the next recompute has something to write
async fn stale(pool: &PgPool, fact: Uuid) -> anyhow::Result<()> {
    sqlx::query("UPDATE facts SET attested_from = $2 WHERE id = $1")
        .bind(fact)
        .bind(day(2019, 1, 1))
        .execute(pool)
        .await?;
    Ok(())
}

/// A document carrying its own date, with one chunk of its body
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
    .bind("the watch is sold worldwide")
    .execute(pool)
    .await?;
    Ok((doc, chunk))
}

#[tokio::test]
async fn only_a_recompute_that_wrote_something_queues_a_derivation() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    sqlx::query("DELETE FROM organizations WHERE name = $1")
        .bind(ORG)
        .execute(&pool)
        .await?;
    let (org, ws, kb, watch, world) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','{ORG}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','{ORG}');
         INSERT INTO knowledge_bases(id,workspace_id,name,materialize_inferences) VALUES ('{kb}','{ws}','{ORG}',TRUE);
         INSERT INTO entities(id,kb_id,canonical_name) VALUES ('{watch}','{kb}','watch'), ('{world}','{kb}','world');"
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
            "is sold in",
            FactObject::Entity(world),
            None,
            0.9,
        )
        .await?;
        for chunk in [early_chunk, late_chunk] {
            graph::add_evidence(&pool, fact, chunk, Some("sold worldwide"), None).await?;
        }
        documents::reattest_facts(&pool, kb, &[fact]).await?;
        clear(&pool, kb).await?;

        let unchanged = (
            reattest_facts_task(&pool, kb, &[fact], false).await?,
            runs(&pool, kb).await?,
        );
        stale(&pool, fact).await?;
        let moved = (
            reattest_facts_task(&pool, kb, &[fact], false).await?,
            runs(&pool, kb).await?,
        );
        stale(&pool, fact).await?;
        let beside_a_queued_run = (
            reattest_facts_task(&pool, kb, &[fact], false).await?,
            runs(&pool, kb).await?,
        );

        clear(&pool, kb).await?;
        sqlx::query("UPDATE knowledge_bases SET materialize_inferences = FALSE WHERE id = $1")
            .bind(kb)
            .execute(&pool)
            .await?;
        stale(&pool, fact).await?;
        let not_deriving = (
            reattest_facts_task(&pool, kb, &[fact], false).await?,
            runs(&pool, kb).await?,
        );
        sqlx::query("UPDATE knowledge_bases SET materialize_inferences = TRUE WHERE id = $1")
            .bind(kb)
            .execute(&pool)
            .await?;

        clear(&pool, kb).await?;
        let owed = (
            reattest_facts_task(&pool, kb, &[fact], true).await?,
            runs(&pool, kb).await?,
        );

        // A premise only the early document holds: the delete voids it, the push restore revives it
        let (premise, _) = graph::insert_open_statement(
            &pool,
            kb,
            world,
            "is home to",
            FactObject::Entity(watch),
            None,
            0.9,
        )
        .await?;
        graph::add_evidence(&pool, premise, early_chunk, Some("sold worldwide"), None).await?;
        documents::delete(&pool, kb, early, None).await?;
        clear(&pool, kb).await?;
        documents::restore_queueing_reattest(&pool, kb, early, true).await?;
        crate::a_delete_narrows_after_its_source::run_queued_narrowings(&pool, kb).await?;
        let restore_marks = marks(&pool, kb).await?;

        // The compaction of RC-031 hands the marked task's fact to an older waiting task and keeps the mark
        clear(&pool, kb).await?;
        for (derive, at) in [(false, "now() - interval '1 minute'"), (true, "now()")] {
            sqlx::query(&format!(
                "INSERT INTO jobs (kind, payload, max_attempts, run_at)
                 VALUES ('reattest_facts', jsonb_build_object('kb_id', $1::text, 'fact_ids', jsonb_build_array($2::text))
                                           || CASE WHEN $3 THEN '{{\"derive\": true}}'::jsonb ELSE '{{}}'::jsonb END, 3, {at})"
            ))
            .bind(kb.to_string())
            .bind(fact.to_string())
            .bind(derive)
            .execute(&pool)
            .await?;
        }
        documents::compact_waiting_reattests_of(&pool, kb).await?;
        let compacted: Vec<(Option<bool>, i32)> = sqlx::query_as(
            "SELECT (payload->>'derive')::boolean, jsonb_array_length(payload->'fact_ids') FROM jobs
              WHERE kind = 'reattest_facts' AND status = 'queued' AND payload->>'kb_id' = $1 ORDER BY run_at",
        )
        .bind(kb.to_string())
        .fetch_all(&pool)
        .await?;

        anyhow::Ok((
            unchanged,
            moved,
            beside_a_queued_run,
            not_deriving,
            owed,
            restore_marks,
            compacted,
        ))
    }
    .await;

    clear(&pool, kb).await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    assert_eq!(
        run?,
        (
            (false, 0),
            (true, 1),
            (false, 1),
            (false, 0),
            (true, 1),
            vec![Some(true)],
            vec![(None, 1), (Some(true), 0)],
        ),
        "unchanged, moved, beside a queued run, base not deriving, owed, the restore's task, after a compaction"
    );
    Ok(())
}
