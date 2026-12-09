//! RC-010, second step: the narrowing of a delete or a restore (RC-026) does not run in the transaction that holds the source row.
//!
//! - A delete or a narrowing restore queues one `narrow_reattest` task carrying the two lists the narrowing reads, and no `reattest_facts`;
//! - `narrow_reattest_task` runs the narrowing in a transaction of its own and queues the `reattest_facts` the single transaction used to queue,
//!   also while another connection holds the source row, and also after the document was purged in between;
//! - A person's delete and undo still return with attestations current and no task of either kind left behind.
//!
//! Skipped rather than failed when `UTOPIA_DATABASE_URL` is not set. It builds and tears down its own data and never touches an existing DB.

use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Value};
use sqlx::PgPool;
use utopia_store::documents::{self, narrow_reattest_task};
use utopia_store::graph::{self, FactObject};
use uuid::Uuid;

fn day(y: i32, m: u32, d: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap()
}

/// What the test needs to name: an early document of a source, marked missing, and the one fact it dates
struct Scene {
    org: Uuid,
    kb: Uuid,
    source: Uuid,
    early: Uuid,
    fact: Uuid,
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

/// A source whose early document (2020) is marked missing and dates one fact, with its witness computed; `also_in_late`: a document of 2021
/// says the fact too, so the delete leaves it live
async fn scene(pool: &PgPool, name: &str, also_in_late: bool) -> anyhow::Result<Scene> {
    sqlx::query("DELETE FROM organizations WHERE name = $1")
        .bind(name)
        .execute(pool)
        .await?;
    let (org, ws, kb, watch, market, source) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','{name}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','{name}');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','{name}');
         INSERT INTO sources(id,kb_id,kind,name) VALUES ('{source}','{kb}','folder','mirror');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES
             ('{watch}','{kb}','码表'), ('{market}','{kb}','全球');"
    ))
    .execute(pool)
    .await?;
    let (early, early_chunk) = document(pool, kb, day(2020, 1, 1)).await?;
    sqlx::query("UPDATE documents SET source_id = $2, missing_since = now() WHERE id = $1")
        .bind(early)
        .bind(source)
        .execute(pool)
        .await?;
    let (fact, _) = graph::insert_open_statement(
        pool,
        kb,
        watch,
        "所属市场为",
        FactObject::Entity(market),
        None,
        0.9,
    )
    .await?;
    graph::add_evidence(pool, fact, early_chunk, Some("码表所属市场为全球"), None).await?;
    if also_in_late {
        let (_, late_chunk) = document(pool, kb, day(2021, 1, 1)).await?;
        graph::add_evidence(pool, fact, late_chunk, Some("码表所属市场为全球"), None).await?;
    }
    documents::reattest_facts(pool, kb, &[fact]).await?;
    Ok(Scene {
        org,
        kb,
        source,
        early,
        fact,
    })
}

async fn tear_down(pool: &PgPool, scene: &Scene) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM jobs WHERE kind IN ('reattest_facts', 'narrow_reattest', 'process_document') AND (payload->>'kb_id' = $1 OR payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id = $2))")
        .bind(scene.kb.to_string())
        .bind(scene.kb)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(scene.org)
        .execute(pool)
        .await?;
    Ok(())
}

async fn attested(pool: &PgPool, fact: Uuid) -> anyhow::Result<Option<DateTime<Utc>>> {
    Ok(
        sqlx::query_scalar("SELECT attested_from FROM facts WHERE id = $1")
            .bind(fact)
            .fetch_one(pool)
            .await?,
    )
}

/// The payloads of the tasks of one kind that wait for a worker, for this base
async fn queued(pool: &PgPool, kb: Uuid, kind: &str) -> anyhow::Result<Vec<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT payload FROM jobs
          WHERE kind = $1 AND status = 'queued' AND payload->>'kb_id' = $2 ORDER BY id",
    )
    .bind(kind)
    .bind(kb.to_string())
    .fetch_all(pool)
    .await?)
}

/// Runs the work of every `narrow_reattest` task waiting for this base, in the order queued, and removes the task as a worker would
pub(crate) async fn run_queued_narrowings(pool: &PgPool, kb: Uuid) -> anyhow::Result<()> {
    let tasks: Vec<(i64, Value)> = sqlx::query_as(
        "SELECT id, payload FROM jobs
          WHERE kind = 'narrow_reattest' AND status = 'queued' AND payload->>'kb_id' = $1 ORDER BY id",
    )
    .bind(kb.to_string())
    .fetch_all(pool)
    .await?;
    for (id, payload) in tasks {
        narrow_reattest_task(
            pool,
            kb,
            serde_json::from_value(payload["document_id"].clone())?,
            &serde_json::from_value::<Vec<Uuid>>(payload["cited"].clone())?,
            &serde_json::from_value::<Vec<Uuid>>(payload["always"].clone())?,
            payload["derive"].as_bool().unwrap_or(false),
        )
        .await?;
        sqlx::query("DELETE FROM jobs WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_cleanup_delete_queues_one_narrowing_and_no_recompute() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let scene = scene(&pool, "cleanup-delete-queues-one-narrowing-test", true).await?;

    let run = async {
        let deleted =
            documents::delete_marked_missing(&pool, scene.kb, scene.source, scene.early, None)
                .await?;
        anyhow::Ok((
            deleted,
            queued(&pool, scene.kb, "narrow_reattest").await?,
            queued(&pool, scene.kb, "reattest_facts").await?,
        ))
    }
    .await;

    tear_down(&pool, &scene).await?;
    pool.close().await;
    assert_eq!(
        run?,
        (
            true,
            vec![json!({
                "kb_id": scene.kb,
                "document_id": scene.early,
                "cited": [scene.fact],
                "always": Vec::<Uuid>::new(),
                "derive": false,
            })],
            Vec::<Value>::new(),
        )
    );
    Ok(())
}

#[tokio::test]
async fn a_cleanup_delete_that_voids_a_fact_queues_it_as_always_and_owes_a_derivation(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let scene = scene(&pool, "cleanup-delete-voids-a-fact-test", false).await?;

    let run = async {
        documents::delete_marked_missing(&pool, scene.kb, scene.source, scene.early, None).await?;
        anyhow::Ok((
            queued(&pool, scene.kb, "narrow_reattest").await?,
            queued(&pool, scene.kb, "reattest_facts").await?,
        ))
    }
    .await;

    tear_down(&pool, &scene).await?;
    pool.close().await;
    assert_eq!(
        run?,
        (
            vec![json!({
                "kb_id": scene.kb,
                "document_id": scene.early,
                "cited": [scene.fact],
                "always": [scene.fact],
                "derive": true,
            })],
            Vec::<Value>::new(),
        )
    );
    Ok(())
}

#[tokio::test]
async fn a_push_restore_queues_one_narrowing_and_no_recompute() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let scene = scene(&pool, "push-restore-queues-one-narrowing-test", true).await?;

    let run = async {
        documents::delete(&pool, scene.kb, scene.early, None).await?;
        documents::restore_queueing_reattest(&pool, scene.kb, scene.early, true).await?;
        anyhow::Ok((
            queued(&pool, scene.kb, "narrow_reattest").await?,
            queued(&pool, scene.kb, "reattest_facts").await?,
        ))
    }
    .await;

    tear_down(&pool, &scene).await?;
    pool.close().await;
    assert_eq!(
        run?,
        (
            vec![json!({
                "kb_id": scene.kb,
                "document_id": scene.early,
                "cited": [scene.fact],
                "always": Vec::<Uuid>::new(),
                "derive": false,
            })],
            Vec::<Value>::new(),
        )
    );
    Ok(())
}

/// Guards what must not change: a restore that does not narrow queues the recompute of every touched fact itself
#[tokio::test]
async fn a_push_restore_with_new_content_queues_the_recompute_and_no_narrowing(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let scene = scene(&pool, "push-restore-new-content-test", true).await?;

    let run = async {
        documents::delete(&pool, scene.kb, scene.early, None).await?;
        documents::restore_queueing_reattest(&pool, scene.kb, scene.early, false).await?;
        anyhow::Ok((
            queued(&pool, scene.kb, "narrow_reattest").await?,
            queued(&pool, scene.kb, "reattest_facts").await?,
        ))
    }
    .await;

    tear_down(&pool, &scene).await?;
    pool.close().await;
    assert_eq!(
        run?,
        (
            Vec::<Value>::new(),
            vec![json!({ "kb_id": scene.kb, "fact_ids": [scene.fact] })],
        )
    );
    Ok(())
}

#[tokio::test]
async fn the_narrowing_queues_the_recompute_the_single_transaction_queued() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let scene = scene(&pool, "narrowing-queues-the-recompute-test", true).await?;

    let run = async {
        documents::delete_marked_missing(&pool, scene.kb, scene.source, scene.early, None).await?;
        run_queued_narrowings(&pool, scene.kb).await?;
        anyhow::Ok(queued(&pool, scene.kb, "reattest_facts").await?)
    }
    .await;

    tear_down(&pool, &scene).await?;
    pool.close().await;
    assert_eq!(
        run?,
        vec![json!({ "kb_id": scene.kb, "fact_ids": [scene.fact] })]
    );
    Ok(())
}

#[tokio::test]
async fn a_narrowing_finishes_while_another_connection_holds_the_source_row() -> anyhow::Result<()>
{
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let scene = scene(&pool, "narrowing-ignores-the-source-row-test", true).await?;

    let run = async {
        documents::delete_marked_missing(&pool, scene.kb, scene.source, scene.early, None).await?;
        let mut holder = pool.begin().await?;
        sqlx::query("SELECT id FROM sources WHERE id = $1 FOR UPDATE")
            .bind(scene.source)
            .execute(&mut *holder)
            .await?;
        let finished = tokio::time::timeout(
            Duration::from_secs(5),
            run_queued_narrowings(&pool, scene.kb),
        )
        .await
        .is_ok();
        holder.rollback().await?;
        anyhow::Ok((finished, queued(&pool, scene.kb, "reattest_facts").await?))
    }
    .await;

    tear_down(&pool, &scene).await?;
    pool.close().await;
    assert_eq!(
        run?,
        (
            true,
            vec![json!({ "kb_id": scene.kb, "fact_ids": [scene.fact] })]
        )
    );
    Ok(())
}

#[tokio::test]
async fn a_purge_between_the_delete_and_the_narrowing_still_queues_the_recompute(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let scene = scene(&pool, "purge-before-the-narrowing-test", true).await?;

    let run = async {
        documents::delete_marked_missing(&pool, scene.kb, scene.source, scene.early, None).await?;
        documents::purge(&pool, scene.kb, scene.early).await?;
        run_queued_narrowings(&pool, scene.kb).await?;
        anyhow::Ok(queued(&pool, scene.kb, "reattest_facts").await?)
    }
    .await;

    tear_down(&pool, &scene).await?;
    pool.close().await;
    assert_eq!(
        run?,
        vec![json!({ "kb_id": scene.kb, "fact_ids": [scene.fact] })]
    );
    Ok(())
}

#[tokio::test]
async fn a_person_s_delete_and_undo_return_attested_with_no_task_left() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let scene = scene(&pool, "person-delete-and-undo-leave-no-task-test", true).await?;

    let run = async {
        let tasks = || async {
            anyhow::Ok(
                queued(&pool, scene.kb, "narrow_reattest").await?.len()
                    + queued(&pool, scene.kb, "reattest_facts").await?.len(),
            )
        };
        documents::delete(&pool, scene.kb, scene.early, None).await?;
        let deleted = (attested(&pool, scene.fact).await?, tasks().await?);
        documents::restore(&pool, scene.kb, scene.early).await?;
        let undone = (attested(&pool, scene.fact).await?, tasks().await?);
        anyhow::Ok((deleted, undone))
    }
    .await;

    tear_down(&pool, &scene).await?;
    pool.close().await;
    assert_eq!(
        run?,
        ((Some(day(2021, 1, 1)), 0), (Some(day(2020, 1, 1)), 0))
    );
    Ok(())
}
