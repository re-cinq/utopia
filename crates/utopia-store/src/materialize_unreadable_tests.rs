//! A value bound but unreadable under its datatype is recorded as an `attr_datatype` drop row, not silently skipped;
//! once the attribute becomes readable, that row is retracted and the typed row is written. Skipped when `UTOPIA_DATABASE_URL` is not set.

use super::{materialize_in_tx, materialize_in_tx_within, Run};
use crate::{extraction_drops, phrase_bindings};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

struct Fx {
    org: Uuid,
    kb: Uuid,
    document: Uuid,
    property: Uuid,
}

async fn seed(pool: &PgPool) -> anyhow::Result<Fx> {
    let (org, ws, kb, document, chunk, company, property, statement) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::query("INSERT INTO organizations(id,name) VALUES($1,'unreadable')")
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces(id,org_id,name) VALUES($1,$2,'unreadable')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO knowledge_bases(id,workspace_id,name) VALUES($1,$2,'unreadable')")
        .bind(kb)
        .bind(ws)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO documents(id,kb_id,filename,sha256,status,graph_status) VALUES($1,$2,'启明.txt','x','ready','done')",
    )
    .bind(document)
    .bind(kb)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO chunks(id,kb_id,document_id,seq,text) VALUES($1,$2,$3,0,'员工人数超过2000人')",
    )
    .bind(chunk)
    .bind(kb)
    .bind(document)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO entities(id,kb_id,canonical_name) VALUES($1,$2,'启明半导体')")
        .bind(company)
        .bind(kb)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO relation_types(id,kb_id,key,label,temporal,kind,datatype) VALUES($1,$2,'employee_count','员工人数','state','attribute','number')",
    )
    .bind(property)
    .bind(kb)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO facts(id,kb_id,subject_id,object_value,layer,phrase) VALUES($1,$2,$3,$4,'open','员工人数')",
    )
    .bind(statement)
    .bind(kb)
    .bind(company)
    .bind(json!({ "value": "超过2000人" }))
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO fact_evidence(fact_id,chunk_id,document_id,quote) VALUES($1,$2,$3,'员工人数超过2000人')",
    )
    .bind(statement)
    .bind(chunk)
    .bind(document)
    .execute(pool)
    .await?;
    let sig = phrase_bindings::signatures(pool, kb).await?.remove(0);
    let mut tx = pool.begin().await?;
    phrase_bindings::decide_on(
        &mut tx,
        kb,
        &sig,
        phrase_bindings::Decision {
            relation_type_id: Some(property),
            direction: Some("forward"),
            status: "bound",
            votes: &serde_json::Value::Null,
            decided_by: "person",
            basis: None,
            marks: None,
            marks_asked: false,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Fx {
        org,
        kb,
        document,
        property,
    })
}

async fn recompute(pool: &PgPool, kb: Uuid) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    materialize_in_tx(&mut tx, kb).await?;
    tx.commit().await?;
    Ok(())
}

async fn typed_rows(pool: &PgPool, kb: Uuid) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM facts WHERE kb_id=$1 AND layer='typed' AND invalidated_at IS NULL",
    )
    .bind(kb)
    .fetch_one(pool)
    .await?)
}

#[tokio::test]
async fn a_value_the_datatype_cannot_read_is_a_drop_row_until_it_can() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    crate::db::migrate(&pool).await?;
    let f = seed(&pool).await?;
    let run = async {
        recompute(&pool, f.kb).await?;
        assert_eq!(typed_rows(&pool, f.kb).await?, 0);
        let drops = extraction_drops::for_kb(&pool, f.kb).await?;
        assert_eq!(drops.len(), 1, "{drops:?}");
        assert_eq!(drops[0].reason, extraction_drops::reason::ATTR_DATATYPE);
        assert_eq!(drops[0].document_id, f.document);
        assert_eq!(drops[0].detail, "employee_count");
        assert_eq!(drops[0].count, 1);
        assert_eq!(drops[0].example.as_deref(), Some("启明半导体 → 超过2000人"));
        // Recomputing does not double: rewrite as a set
        recompute(&pool, f.kb).await?;
        let drops = extraction_drops::for_kb(&pool, f.kb).await?;
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].count, 1);
        // Attribute changed to text: the value is now readable, the row is written, the drop is retracted
        sqlx::query("UPDATE relation_types SET datatype='text' WHERE id=$1")
            .bind(f.property)
            .execute(&pool)
            .await?;
        recompute(&pool, f.kb).await?;
        assert_eq!(typed_rows(&pool, f.kb).await?, 1);
        assert!(extraction_drops::for_kb(&pool, f.kb).await?.is_empty());
        anyhow::Ok(())
    }
    .await;
    sqlx::query("DELETE FROM organizations WHERE id=$1")
        .bind(f.org)
        .execute(&pool)
        .await?;
    run
}

#[tokio::test]
async fn recompute_processes_multiple_candidate_pages_and_can_repeat_in_one_transaction(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    crate::db::migrate(&pool).await?;
    let f = seed(&pool).await?;
    let result = async {
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO facts(id,kb_id,subject_id,object_value,layer,phrase)
            SELECT gen_random_uuid(),f.kb_id,f.subject_id,jsonb_build_object('value', n),'open',f.phrase
              FROM facts f CROSS JOIN generate_series(1,513) n WHERE f.kb_id=$1 AND f.layer='open'")
            .bind(f.kb).execute(&mut *tx).await?;
        let (first, _) = materialize_in_tx(&mut tx, f.kb).await?;
        assert_eq!(first.added, 513);
        let (second, _) = materialize_in_tx(&mut tx, f.kb).await?;
        assert_eq!(second.added, 0);
        let sources: i64 = sqlx::query_scalar("SELECT count(*) FROM typed_fact_sources src JOIN facts f ON f.id=src.fact_id WHERE f.kb_id=$1")
            .bind(f.kb).fetch_one(&mut *tx).await?;
        assert_eq!(sources, 513);
        tx.rollback().await?;
        anyhow::Ok(())
    }.await;
    sqlx::query("DELETE FROM organizations WHERE id=$1")
        .bind(f.org)
        .execute(&pool)
        .await?;
    result
}

/// A recompute writes at most its limit of rows, commits, and queues the run that takes the rest (RC-054). The limit
/// counts rows written: the fixture's unreadable statement is due on every run and never stops one. The run after a
/// stopped one does not repeat the cleanup.
#[tokio::test]
async fn a_recompute_stops_at_its_limit_and_queues_the_run_that_takes_the_rest(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    crate::db::migrate(&pool).await?;
    let f = seed(&pool).await?;
    let result = async {
        sqlx::query("INSERT INTO facts(id,kb_id,subject_id,object_value,layer,phrase)
            SELECT gen_random_uuid(),f.kb_id,f.subject_id,jsonb_build_object('value', n),'open',f.phrase
              FROM facts f CROSS JOIN generate_series(1,25) n WHERE f.kb_id=$1 AND f.layer='open'")
            .bind(f.kb).execute(&pool).await?;
        // One run in its own transaction, as a job runs it: (rows added, rows retired, the jobs it queued as
        // "rest only" and as a whole recompute)
        let run = |part: Run| {
            let pool = &pool;
            async move {
                let mut tx = pool.begin().await?;
                let (outcome, _) = materialize_in_tx_within(&mut tx, f.kb, part, 10).await?;
                tx.commit().await?;
                let queued: Vec<bool> = sqlx::query_scalar(
                    "DELETE FROM jobs WHERE kind=$1 AND status='queued' AND payload->>'kb_id'=$2
                     RETURNING COALESCE((payload->>'rest_only')::boolean, false)",
                )
                .bind(phrase_bindings::MATERIALIZE_KIND)
                .bind(f.kb.to_string())
                .fetch_all(pool)
                .await?;
                let rest = queued.iter().filter(|rest| **rest).count();
                anyhow::Ok((outcome.added, outcome.retired, rest, queued.len() - rest))
            }
        };
        assert_eq!(run(Run::Whole).await?, (10, 0, 1, 0));
        assert_eq!(typed_rows(&pool, f.kb).await?, 10, "the stopped run's rows are committed");

        // A statement dies between the runs: its row is the cleanup's to retire
        sqlx::query(
            "UPDATE facts SET invalidated_at = now()
              WHERE id = (SELECT src.statement_id FROM typed_fact_sources src
                            JOIN facts t ON t.id = src.fact_id WHERE t.kb_id = $1 LIMIT 1)",
        )
        .bind(f.kb)
        .execute(&pool)
        .await?;
        assert_eq!(run(Run::Rest).await?, (10, 0, 1, 0), "the next run takes the rest and cleans nothing");
        assert_eq!(run(Run::Rest).await?, (5, 0, 0, 0), "the last run reads to the end and queues nothing");
        assert_eq!(typed_rows(&pool, f.kb).await?, 25);
        assert_eq!(run(Run::Rest).await?, (0, 0, 0, 0));
        // The unreadable statement is reported once the due statements were read to the end
        assert_eq!(extraction_drops::for_kb(&pool, f.kb).await?.len(), 1);
        // A whole recompute still cleans up
        assert_eq!(run(Run::Whole).await?, (0, 1, 0, 0));
        assert_eq!(typed_rows(&pool, f.kb).await?, 24);
        anyhow::Ok(())
    }.await;
    sqlx::query("DELETE FROM jobs WHERE payload->>'kb_id'=$1")
        .bind(f.kb.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id=$1")
        .bind(f.org)
        .execute(&pool)
        .await?;
    result
}
