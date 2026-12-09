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

    // Rows read by one recompute of `ids`, in its own transaction. A sequential scan reads the whole shared table, whatever the ids;
    // the count holds for the index the steps use on a real base
    let read_by = |ids: Vec<Uuid>| {
        let pool = pool.clone();
        async move {
            let mut tx = pool.begin().await?;
            sqlx::query("SET LOCAL enable_seqscan = off")
                .execute(&mut *tx)
                .await?;
            let before = evidence_read(&mut tx).await?;
            reattest_tx(&mut tx, kb, &ids).await?;
            let read = evidence_read(&mut tx).await? - before;
            tx.rollback().await?;
            anyhow::Ok(read)
        }
    };
    // How many times a step reads a row depends on the plan the store picks for this small base, so the batch is compared with each
    // fact recomputed alone: the following row reads nothing, and together each kind reads what it reads alone, once
    let run = async {
        anyhow::Ok((
            read_by(vec![statement]).await?,
            read_by(vec![following]).await?,
            read_by(vec![own]).await?,
            read_by(vec![statement, following, own]).await?,
        ))
    }
    .await;

    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    let (alone_statement, alone_following, alone_own, together) = run?;
    assert!(
        alone_statement >= 3 && alone_own >= 3,
        "the statement and the row of its own read their three evidence rows: {alone_statement}, {alone_own}"
    );
    assert_eq!(alone_following, 0, "the following row reads no evidence");
    assert_eq!(
        together,
        alone_statement + alone_own,
        "together, each kind reads its own evidence once and none of the following row's"
    );
    Ok(())
}
