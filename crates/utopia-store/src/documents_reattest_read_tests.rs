//! RC-032: a recompute reads the evidence of each fact once, and none of a typed row that follows statements.
//!
//! Counted by this transaction's own table statistics (`pg_stat_xact_user_tables`), so writers beside the test do not count, with
//! sequential scans off, so the size of the shared table does not count either.
use super::reattest_tx;
use sqlx::PgPool;
use uuid::Uuid;

const ORG: &str = "a-recompute-reads-each-kind-once-test";

/// Rows of `fact_evidence` this transaction has read so far
async fn evidence_read(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(seq_tup_read, 0) + COALESCE(idx_tup_fetch, 0)
           FROM pg_stat_xact_user_tables WHERE relname = 'fact_evidence'",
    )
    .fetch_one(&mut **tx)
    .await?)
}

#[tokio::test]
async fn a_recompute_reads_each_evidence_row_once_and_none_of_a_following_row() -> anyhow::Result<()>
{
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    sqlx::query("DELETE FROM organizations WHERE name = $1")
        .bind(ORG)
        .execute(&pool)
        .await?;
    let (org, ws, kb, watch, world, europe, rel) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let (statement, following, own) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','{ORG}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','{ORG}');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','{ORG}');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES
             ('{watch}','{kb}','watch'), ('{world}','{kb}','world'), ('{europe}','{kb}','europe');
         INSERT INTO relation_types(id,kb_id,key,label,kind,temporal,description)
             VALUES ('{rel}','{kb}','sold_in','sold in','relation','state','');
         INSERT INTO facts (id, kb_id, subject_id, object_id, layer, phrase)
             VALUES ('{statement}','{kb}','{watch}','{world}','open','is sold in');
         INSERT INTO facts (id, kb_id, subject_id, object_id, predicate_id, layer, from_statement_id) VALUES
             ('{following}','{kb}','{watch}','{world}','{rel}','typed','{statement}'),
             ('{own}','{kb}','{watch}','{europe}','{rel}','typed',NULL);
         INSERT INTO typed_fact_sources (fact_id, statement_id) VALUES ('{following}','{statement}');
         INSERT INTO documents (id, kb_id, filename, sha256, doc_time, doc_time_source)
             SELECT gen_random_uuid(), '{kb}', '{ORG}-' || g, '{ORG}-' || g,
                    timestamptz '2020-01-01' + g * interval '1 day', 'content'
               FROM generate_series(1, 3) g;
         INSERT INTO chunks (id, kb_id, document_id, seq, text)
             SELECT gen_random_uuid(), '{kb}', d.id, 0, 'the watch is sold worldwide'
               FROM documents d WHERE d.kb_id = '{kb}';
         INSERT INTO fact_evidence (fact_id, chunk_id, document_id)
             SELECT f.id, c.id, c.document_id
               FROM (VALUES ('{statement}'::uuid), ('{following}'::uuid), ('{own}'::uuid)) f(id)
              CROSS JOIN chunks c WHERE c.kb_id = '{kb}';"
    ))
    .execute(&pool)
    .await?;

    let run = async {
        let mut tx = pool.begin().await?;
        // A sequential scan reads the whole shared table, whatever the ids; the count holds for the index the steps use on a real base
        sqlx::query("SET LOCAL enable_seqscan = off")
            .execute(&mut *tx)
            .await?;
        // `idx_tup_fetch` counts rows fetched from the table: an index-only scan over all-visible pages fetches none, so the count would
        // depend on when the table was last vacuumed (`fact_evidence_witness_idx`, 9025)
        sqlx::query("SET LOCAL enable_indexonlyscan = off")
            .execute(&mut *tx)
            .await?;
        // Weighing a merge join, the planner reads the end of an index on `fact_id` for its range and fetches the dead rows it
        // meets there, which counts too: with dead rows left by other tests the count rose from 6 to 18. The steps' joins are small
        sqlx::query("SET LOCAL enable_mergejoin = off")
            .execute(&mut *tx)
            .await?;
        // With statistics that call `documents` small, the planner loops over the documents and reads the evidence of the fact again
        // for each one: three documents read its three rows three times, and the count rose to 12 or 18. Another test analyzes the
        // shared tables (RC-056), so this plan became the usual one. On a real base `documents` is not the small side. With nested
        // loops off the join is a hash join either way round, and each evidence row is read once
        sqlx::query("SET LOCAL enable_nestloop = off")
            .execute(&mut *tx)
            .await?;
        let before = evidence_read(&mut tx).await?;
        reattest_tx(&mut tx, kb, &[statement, following, own]).await?;
        let read = evidence_read(&mut tx).await? - before;
        tx.rollback().await?;
        anyhow::Ok(read)
    }
    .await;

    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    assert_eq!(
        run?,
        6,
        "three evidence rows each of the statement and the row of its own, none of the following row"
    );
    Ok(())
}
