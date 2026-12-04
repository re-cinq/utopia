//! RC-032: a recompute reads each fact's evidence in the step for its kind only, and every kind still gets the witness it got before.
//!
//! In one batch of every kind:
//!
//! - an open statement takes the earliest of its live evidence;
//! - a typed row of its own (no source statement, not implied) takes the earliest date of its live documents;
//! - a typed row that follows a statement takes the statement's witness, even when its own evidence is dated earlier;
//! - a voided fact keeps the date it had.
//!
//! Without `UTOPIA_DATABASE_URL` it skips rather than fails. It sets up and tears down its own data and never touches an existing database.

use chrono::{DateTime, TimeZone, Utc};
use sqlx::PgPool;
use utopia_store::graph::{self, FactObject};
use uuid::Uuid;

const ORG: &str = "each-recompute-step-reads-its-own-kind-test";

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

/// A document carrying its own date, with one chunk of its body
async fn document(pool: &PgPool, kb: Uuid, own: DateTime<Utc>) -> anyhow::Result<Uuid> {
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
    Ok(chunk)
}

/// A typed row with a stale witness
async fn typed_row(
    pool: &PgPool,
    kb: Uuid,
    (subject, object, predicate): (Uuid, Uuid, Uuid),
    from_statement: Option<Uuid>,
) -> anyhow::Result<Uuid> {
    let row = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, predicate_id, layer, from_statement_id, attested_from)
         VALUES ($1, $2, $3, $4, $5, 'typed', $6, $7)",
    )
    .bind(row)
    .bind(kb)
    .bind(subject)
    .bind(object)
    .bind(predicate)
    .bind(from_statement)
    .bind(day(2019, 1, 1))
    .execute(pool)
    .await?;
    if let Some(statement) = from_statement {
        sqlx::query("INSERT INTO typed_fact_sources (fact_id, statement_id) VALUES ($1, $2)")
            .bind(row)
            .bind(statement)
            .execute(pool)
            .await?;
    }
    Ok(row)
}

#[tokio::test]
async fn every_kind_in_one_batch_gets_its_own_witness() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    sqlx::query("DELETE FROM organizations WHERE name = $1")
        .bind(ORG)
        .execute(&pool)
        .await?;
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (watch, world, europe, sold_in, made_in) = (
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
             ('{watch}','{kb}','watch'), ('{world}','{kb}','world'), ('{europe}','{kb}','europe');
         INSERT INTO relation_types(id,kb_id,key,label,kind,temporal,description) VALUES
             ('{sold_in}','{kb}','sold_in','sold in','relation','state',''),
             ('{made_in}','{kb}','made_in','made in','relation','state','');"
    ))
    .execute(&pool)
    .await?;

    let run = async {
        let early = document(&pool, kb, day(2020, 1, 1)).await?;
        let late = document(&pool, kb, day(2021, 1, 1)).await?;
        let (statement, _) = graph::insert_open_statement(
            &pool,
            kb,
            watch,
            "is sold in",
            FactObject::Entity(world),
            None,
            0.9,
        )
        .await?;
        let (voided, _) = graph::insert_open_statement(
            &pool,
            kb,
            watch,
            "is made in",
            FactObject::Entity(europe),
            None,
            0.9,
        )
        .await?;
        let following = typed_row(&pool, kb, (watch, world, sold_in), Some(statement)).await?;
        let own = typed_row(&pool, kb, (watch, europe, made_in), None).await?;
        graph::add_evidence(&pool, statement, late, Some("sold worldwide"), None).await?;
        for chunk in [early, late] {
            graph::add_evidence(&pool, following, chunk, Some("sold worldwide"), None).await?;
            graph::add_evidence(&pool, own, chunk, Some("made in europe"), None).await?;
            graph::add_evidence(&pool, voided, chunk, Some("made in europe"), None).await?;
        }
        sqlx::query("UPDATE facts SET attested_from = $2, invalidated_at = now() WHERE id = $1")
            .bind(voided)
            .bind(day(2019, 1, 1))
            .execute(&pool)
            .await?;

        utopia_store::documents::reattest_facts(&pool, kb, &[voided, following, own, statement])
            .await?;
        anyhow::Ok([
            attested(&pool, statement).await?,
            attested(&pool, own).await?,
            attested(&pool, following).await?,
            attested(&pool, voided).await?,
        ])
    }
    .await;

    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    assert_eq!(
        run?,
        [
            Some(day(2021, 1, 1)),
            Some(day(2020, 1, 1)),
            Some(day(2021, 1, 1)),
            Some(day(2019, 1, 1)),
        ],
        "statement, own typed row, following typed row, voided fact"
    );
    Ok(())
}
