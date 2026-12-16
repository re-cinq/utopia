//! The vector backfill runs `pending` once per document (#1296): it reaches the index through the predicate as its index condition on `facts_live_predicate_idx`,
//! reads only this library's name facts, in id order, with no sort. If it goes back to a JOIN, the planner reads the whole library along `facts_kb_id_key`.
//!
//! The planner picks indexes by statistics: when the library is empty, several indexes cost the same and which one is chosen is luck (other tests write to facts at the same time,
//! so the choice would flip). So here, inside a rolled-back transaction, we build a library of 2000 facts, one tenth of them names, and ANALYZE it,
//! and check which path it takes with data present. `facts` and `name_vectors` are temporary copies with the migrated indexes under their own names:
//! analyzing the shared tables also counted the rows other tests were writing, and the plan then sorted a bitmap scan now and then.
use super::{DROP_FOR_DOCUMENT_SQL, DROP_FOR_SOURCE_SQL, PENDING_SQL};
use sqlx::PgPool;
use uuid::Uuid;

#[tokio::test]
async fn pending_reads_the_name_facts_through_the_predicate_index() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (named, other, thing) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let mut tx = pool.begin().await?;
    for table in ["facts", "name_vectors"] {
        copy_with_its_indexes(&mut tx, table).await?;
    }
    for (sql, ids) in [
        ("SET LOCAL enable_seqscan = off", vec![]),
        (
            "INSERT INTO organizations (id, name) VALUES ($1, 'plan')",
            vec![org],
        ),
        (
            "INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'plan')",
            vec![ws, org],
        ),
        (
            "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'plan')",
            vec![kb, ws],
        ),
        (
            "INSERT INTO relation_types (id, kb_id, key, label, builtin)
             VALUES ($1, $3, 'known_as', 'known as', true), ($2, $3, 'mentions', 'mentions', false)",
            vec![named, other, kb],
        ),
        (
            "INSERT INTO entities (id, kb_id, canonical_name) VALUES ($1, $2, 'thing')",
            vec![thing, kb],
        ),
        (
            "INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_value)
             SELECT gen_random_uuid(), $1, $2, CASE WHEN n % 10 = 0 THEN $3 ELSE $4 END,
                    jsonb_build_object('value', 'v' || n)
               FROM generate_series(1, 2000) n",
            vec![kb, thing, named, other],
        ),
        (
            "CREATE TEMP TABLE identity_names (LIKE public.identity_names INCLUDING ALL) ON COMMIT DROP",
            vec![],
        ),
        (
            "INSERT INTO identity_names (fact_id)
             SELECT id FROM facts WHERE kb_id = $1 AND predicate_id = $2 ORDER BY id LIMIT 50",
            vec![kb, named],
        ),
        ("ANALYZE pg_temp.facts", vec![]),
        ("ANALYZE pg_temp.name_vectors", vec![]),
        ("ANALYZE pg_temp.identity_names", vec![]),
    ] {
        let mut q = sqlx::query(sql);
        for id in ids {
            q = q.bind(id);
        }
        q.execute(&mut *tx).await?;
    }
    let plan: Vec<String> = sqlx::query_scalar(&format!("EXPLAIN {PENDING_SQL}"))
        .bind(kb)
        .bind(crate::names::KNOWN_AS)
        .bind(64_i64)
        .fetch_all(&mut *tx)
        .await?;
    tx.rollback().await?;

    let plan = plan.join("\n");
    assert!(plan.contains("facts_live_predicate_idx"), "{plan}");
    assert!(!plan.contains("Sort"), "{plan}");
    assert!(plan.contains("identity_names_pkey"), "{plan}");
    assert!(!plan.contains("fact_evidence"), "{plan}");
    Ok(())
}

/// A temporary table shadowing `public.{table}`, with its columns, defaults and indexes under the same index names, so a plan names them as it would on the real table
async fn copy_with_its_indexes(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    table: &str,
) -> anyhow::Result<()> {
    sqlx::raw_sql(&format!(
        "CREATE TEMP TABLE {table} (LIKE public.{table} INCLUDING DEFAULTS) ON COMMIT DROP"
    ))
    .execute(&mut **tx)
    .await?;
    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT replace(indexdef, ' ON public.' || $1 || ' ', ' ON pg_temp.' || $1 || ' ')
           FROM pg_indexes WHERE schemaname = 'public' AND tablename = $1",
    )
    .bind(table)
    .fetch_all(&mut **tx)
    .await?;
    for index in &indexes {
        sqlx::raw_sql(index).execute(&mut **tx).await?;
    }
    Ok(())
}

/// 0071's vector clearing runs once per identity document, and must not read other documents' evidence before picking this one (#1408).
/// Temporary tables copy the migrated columns and indexes, and statistics come only from this case, so other tests' writes do not change the plan.
/// This constrains a selective small source; when one pass covers many documents a sequential scan may be cheaper, and the planner should choose.
#[tokio::test]
async fn dropping_vectors_reads_only_the_selected_documents_evidence() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let mut tx = pool.begin().await?;
    sqlx::raw_sql(
        "CREATE TEMP TABLE documents (LIKE public.documents INCLUDING ALL) ON COMMIT DROP;
         CREATE TEMP TABLE fact_evidence (LIKE public.fact_evidence INCLUDING ALL) ON COMMIT DROP;
         CREATE TEMP TABLE name_vectors (LIKE public.name_vectors INCLUDING ALL) ON COMMIT DROP;
         INSERT INTO documents (id, kb_id, source_id, filename, sha256, external_key)
         SELECT gen_random_uuid(), md5('kb')::uuid,
                md5(CASE WHEN n <= 2 THEN 'selected' ELSE 'other' END)::uuid,
                'document-' || n, md5(n::text), n::text
           FROM generate_series(1, 1000) n;
         INSERT INTO fact_evidence (fact_id, chunk_id, document_id)
         SELECT gen_random_uuid(), gen_random_uuid(), d.id
           FROM documents d CROSS JOIN generate_series(1, 20) n;
         INSERT INTO name_vectors (fact_id, kb_id, entity_id, embedding)
         SELECT fact_id, md5('kb')::uuid, md5('entity')::uuid, '[1,0,0]'::vector
           FROM fact_evidence;
         ANALYZE pg_temp.documents;
         ANALYZE pg_temp.fact_evidence;
         ANALYZE pg_temp.name_vectors;",
    )
    .execute(&mut *tx)
    .await?;
    let (document, source): (Uuid, Uuid) =
        sqlx::query_as("SELECT id, source_id FROM documents WHERE external_key = '1'")
            .fetch_one(&mut *tx)
            .await?;

    for (query, id, expected_rows) in [
        (DROP_FOR_DOCUMENT_SQL, document, 20),
        (DROP_FOR_SOURCE_SQL, source, 40),
    ] {
        // It really runs the delete, but each time it goes back to the same vector set. It compares rows accessed, not machine speed, so the test is not an assertion about the hardware.
        sqlx::query("SAVEPOINT plan_case").execute(&mut *tx).await?;
        let plan: serde_json::Value =
            sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {query}"))
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        sqlx::query("ROLLBACK TO SAVEPOINT plan_case")
            .execute(&mut *tx)
            .await?;
        let visited = evidence_rows_visited(&plan[0]["Plan"]);
        assert!(visited > 0 && visited <= expected_rows, "{plan}");
    }
    tx.rollback().await?;
    Ok(())
}

/// Clearing one document's vectors runs once per extracted identity document: it must look up only that document's vectors by key and not read the whole
/// `name_vectors` table to hash it (internal cluster, 199k vectors: the join read all of them for every document). 100 documents with 500 evidence rows each
/// reproduce the cluster's shape, where the join hashes the whole table; with fewer rows per document the planner already picks the lookup. Rows accessed, not elapsed time.
#[tokio::test]
async fn dropping_a_documents_vectors_reads_only_its_own_vectors() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let mut tx = pool.begin().await?;
    sqlx::raw_sql(
        "CREATE TEMP TABLE fact_evidence (LIKE public.fact_evidence INCLUDING ALL) ON COMMIT DROP;
         CREATE TEMP TABLE name_vectors (LIKE public.name_vectors INCLUDING ALL) ON COMMIT DROP;
         INSERT INTO fact_evidence (fact_id, chunk_id, document_id)
         SELECT gen_random_uuid(), gen_random_uuid(), md5('document-' || (n % 100))::uuid
           FROM generate_series(1, 50000) n;
         INSERT INTO name_vectors (fact_id, kb_id, entity_id, embedding)
         SELECT fact_id, md5('kb')::uuid, md5('entity')::uuid, '[1,0,0]'::vector
           FROM fact_evidence;
         ANALYZE pg_temp.fact_evidence;
         ANALYZE pg_temp.name_vectors;",
    )
    .execute(&mut *tx)
    .await?;
    let document: Uuid = sqlx::query_scalar("SELECT md5('document-1')::uuid")
        .fetch_one(&mut *tx)
        .await?;

    let plan: serde_json::Value = sqlx::query_scalar(&format!(
        "EXPLAIN (ANALYZE, FORMAT JSON) {DROP_FOR_DOCUMENT_SQL}"
    ))
    .bind(document)
    .fetch_one(&mut *tx)
    .await?;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM name_vectors")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;

    let visited = rows_visited(&plan[0]["Plan"], "name_vectors");
    assert!(
        visited <= 500,
        "read {visited} vectors for one document: {plan}"
    );
    assert_eq!(
        left,
        50000 - 500,
        "the document's 500 vectors are deleted, the rest stay"
    );
    Ok(())
}

/// The vector backfill runs `pending` once per document: it lists one library's names, and when checking identity evidence it should read only that library's own
/// evidence. When another library has a very large identity source, it must not read through that library's evidence just to pick a few dozen candidates of this one.
/// The temporary table copies the migrated columns and indexes; statistics come only from this case. Compare rows accessed, not elapsed time.
fn evidence_rows_visited(node: &serde_json::Value) -> u64 {
    rows_visited(node, "fact_evidence")
}

fn rows_visited(node: &serde_json::Value, relation: &str) -> u64 {
    let own_rows = if node["Relation Name"] == relation
        && node["Node Type"]
            .as_str()
            .is_some_and(|kind| kind.ends_with("Scan"))
    {
        (node["Actual Rows"].as_u64().unwrap_or(0)
            + node["Rows Removed by Filter"].as_u64().unwrap_or(0)
            + node["Rows Removed by Index Recheck"].as_u64().unwrap_or(0))
            * node["Actual Loops"].as_u64().unwrap_or(0)
    } else {
        0
    };
    own_rows
        + node["Plans"]
            .as_array()
            .map(|children| {
                children
                    .iter()
                    .map(|child| rows_visited(child, relation))
                    .sum::<u64>()
            })
            .unwrap_or(0)
}

/// When deleting a document, the source is found per block (`lock_cited_timelines`), linking from `chunks` to `fact_evidence.chunk_id`;
/// without an index on that column, every call does a sequential scan of the whole evidence table. Turn off sequential scans to see whether the planner has an index it can use.
#[tokio::test]
async fn the_evidence_of_a_chunk_is_found_by_an_index() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await?;
    // A temp copy of the table with the indexes the migrations made and its own rows: on the near-empty shared table, reading all
    // of `fact_evidence_witness_idx` (9025, `chunk_id` second) costs less than a lookup by chunk, which it never does on a real base
    copy_with_its_indexes(&mut tx, "fact_evidence").await?;
    sqlx::raw_sql(
        "INSERT INTO pg_temp.fact_evidence (fact_id, chunk_id, quote, document_id, doc_version)
         SELECT gen_random_uuid(), gen_random_uuid(), 'q', gen_random_uuid(), 1 FROM generate_series(1, 20000);
         ANALYZE pg_temp.fact_evidence",
    )
    .execute(&mut *tx)
    .await?;
    let plan: Vec<String> =
        sqlx::query_scalar("EXPLAIN SELECT fact_id FROM fact_evidence WHERE chunk_id = $1")
            .bind(Uuid::now_v7())
            .fetch_all(&mut *tx)
            .await?;
    tx.rollback().await?;

    let plan = plan.join("\n");
    // `fact_evidence_chunk_idx` (9013) and `fact_evidence_chunk_fk_idx` (0127) are the same index on `chunk_id`: either will do
    assert!(
        (plan.contains("fact_evidence_chunk_idx") || plan.contains("fact_evidence_chunk_fk_idx"))
            && plan.contains("Index Cond: (chunk_id = "),
        "{plan}"
    );
    Ok(())
}
