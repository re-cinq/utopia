//! RC-044: a recompute reads its facts' witnesses from `fact_evidence_witness_idx` (9025) and not from the table.
//!
//! Both witness statements need `document_id` of every evidence row, which `fact_evidence_pkey (fact_id, chunk_id)` does not hold, so each
//! row was fetched from the table. On the internal cluster on 2026-12-09 one task read about 414,000 rows that way, scattered over a 21 GB
//! table, and single statements waited minutes on the disk.
//!
//! The plans target temp copies of `facts`, `fact_evidence` and `documents` (statistics come only from seeding), so writers in the shared
//! database cannot flip them. `LIKE ... INCLUDING ALL` copies the indexes the migrations made. The copies are vacuumed before the plans,
//! as autovacuum keeps the real table: an index-only scan reads the table only for pages not yet marked all-visible.
use super::{OPEN_WITNESS_SQL, OWN_WITNESS_SQL};
use sqlx::postgres::PgPoolOptions;
use sqlx::Connection;
use uuid::Uuid;

/// Facts recomputed in one batch, of each kind
const BATCH: usize = 4;
/// Evidence rows of each recomputed fact
const ROWS: u32 = 10_000;
/// Other facts in the table, two evidence rows each
const OTHERS: u32 = 50_000;

/// Rows of `fact_evidence` the plan fetched from the table, over all loops: every row an index scan or a sequential scan returned or
/// threw away, and for an index-only scan only its heap fetches.
fn evidence_rows_from_table(node: &serde_json::Value) -> f64 {
    let own = if node["Relation Name"].as_str() == Some("fact_evidence") {
        let loops = node["Actual Loops"].as_f64().unwrap_or(0.0);
        match node["Node Type"].as_str() {
            Some("Index Only Scan") => node["Heap Fetches"].as_f64().unwrap_or(0.0),
            _ => {
                ["Actual Rows", "Rows Removed by Filter"]
                    .iter()
                    .map(|field| node[*field].as_f64().unwrap_or(0.0))
                    .sum::<f64>()
                    * loops
            }
        }
    } else {
        0.0
    };
    own + node["Plans"].as_array().map_or(0.0, |children| {
        children.iter().map(evidence_rows_from_table).sum()
    })
}

/// Rows of `fact_evidence` the plan touched, from the table or an index, over all loops: a plan that scans a fact's rows once per
/// document, or per anything else, touches many times the rows it needs.
fn evidence_rows_touched(node: &serde_json::Value) -> f64 {
    let own = if node["Relation Name"].as_str() == Some("fact_evidence") {
        [
            "Actual Rows",
            "Rows Removed by Filter",
            "Rows Removed by Index Recheck",
        ]
        .iter()
        .map(|field| node[*field].as_f64().unwrap_or(0.0))
        .sum::<f64>()
            * node["Actual Loops"].as_f64().unwrap_or(0.0)
    } else {
        0.0
    };
    own + node["Plans"].as_array().map_or(0.0, |children| {
        children.iter().map(evidence_rows_touched).sum()
    })
}

#[tokio::test]
async fn a_recompute_reads_its_witnesses_without_fetching_evidence_rows() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    crate::db::migrate(&pool).await?;
    let mut conn = pool.acquire().await?;
    let kb = Uuid::now_v7();
    // Session temp tables, so they can be vacuumed outside a transaction. 400 dated documents; the recomputed facts cite each of them
    // 25 times (one row per chunk), the other facts two each.
    sqlx::raw_sql(&format!(
        "DROP TABLE IF EXISTS pg_temp.facts, pg_temp.fact_evidence, pg_temp.documents;
         CREATE TEMP TABLE facts (LIKE public.facts INCLUDING ALL);
         CREATE TEMP TABLE fact_evidence (LIKE public.fact_evidence INCLUDING ALL);
         CREATE TEMP TABLE documents (LIKE public.documents INCLUDING ALL);
         INSERT INTO documents (id, kb_id, filename, sha256, doc_time, doc_time_source)
              SELECT gen_random_uuid(), '{kb}', 'doc-' || g, 'doc-' || g,
                     timestamptz '2020-01-01' + g * interval '1 day', 'content'
                FROM generate_series(1, 400) g;
         INSERT INTO facts (id, kb_id, subject_id, object_id, layer, phrase)
              SELECT gen_random_uuid(), '{kb}', gen_random_uuid(), gen_random_uuid(),
                     CASE WHEN g <= {BATCH} THEN 'open' WHEN g <= 2 * {BATCH} THEN 'typed' ELSE 'open' END, 'is sold in'
                FROM generate_series(1, 2 * {BATCH} + {OTHERS}) g;
         ANALYZE pg_temp.facts, pg_temp.documents"
    ))
    .execute(&mut *conn)
    .await?;
    // The batch: the four open statements and the four typed rows inserted first (by kind), each with ROWS evidence rows
    let open: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM facts WHERE layer = 'open' AND kb_id = $1 ORDER BY id LIMIT $2",
    )
    .bind(kb)
    .bind(BATCH as i64)
    .fetch_all(&mut *conn)
    .await?;
    let own: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM facts WHERE layer = 'typed' AND kb_id = $1")
            .bind(kb)
            .fetch_all(&mut *conn)
            .await?;
    assert_eq!((open.len(), own.len()), (BATCH, BATCH));
    let batch: Vec<Uuid> = open.iter().chain(&own).copied().collect();
    sqlx::query(
        // Every tenth row carries a section date before any document's and that date's name, so each open statement's witness is
        // a dated row and the open step reads its name ("section 10", the earliest)
        "INSERT INTO fact_evidence (fact_id, chunk_id, quote, document_id, doc_version, attested_at, attested_by)
         SELECT f, gen_random_uuid(), 'q', d.id, 1,
                CASE WHEN g % 10 = 0 THEN timestamptz '2019-01-01' + g * interval '1 hour' END,
                CASE WHEN g % 10 = 0 THEN 'section ' || g END
           FROM unnest($1::uuid[]) f
          CROSS JOIN generate_series(1, $2) g
           JOIN (SELECT id, row_number() OVER (ORDER BY id) - 1 AS n FROM documents) d
             ON d.n = g % 400",
    )
    .bind(&batch)
    .bind(ROWS as i32)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO fact_evidence (fact_id, chunk_id, quote, document_id, doc_version)
         SELECT f.id, gen_random_uuid(), 'q', (SELECT id FROM documents ORDER BY id LIMIT 1), 1
           FROM facts f CROSS JOIN generate_series(1, 2)
          WHERE f.id <> ALL($1)",
    )
    .bind(&batch)
    .execute(&mut *conn)
    .await?;
    sqlx::raw_sql("VACUUM ANALYZE pg_temp.fact_evidence, pg_temp.facts, pg_temp.documents")
        .execute(&mut *conn)
        .await?;

    for (name, sql, ids) in [
        ("open", OPEN_WITNESS_SQL, &open),
        ("own", OWN_WITNESS_SQL, &own),
    ] {
        let mut tx = conn.begin().await?;
        let plan: serde_json::Value =
            sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {sql}"))
                .persistent(false)
                .bind(ids)
                .fetch_one(&mut *tx)
                .await?;
        tx.rollback().await?;
        let fetched = evidence_rows_from_table(&plan[0]["Plan"]);
        // The batch has BATCH * ROWS evidence rows of this kind: a plan that fetches them from the table reads them all
        assert!(
            fetched < 100.0,
            "{name} witnesses: {fetched} evidence rows fetched from the table: {plan:#}"
        );
        let touched = evidence_rows_touched(&plan[0]["Plan"]);
        let needed = (BATCH as f64) * f64::from(ROWS);
        assert!(
            touched <= needed * 1.1,
            "{name} witnesses: {touched} evidence rows touched for {needed}: {plan:#}"
        );
    }
    // The open step writes the earliest dated row's date and name, read by its key
    let mut tx = conn.begin().await?;
    sqlx::query(OPEN_WITNESS_SQL)
        .persistent(false)
        .bind(&open)
        .execute(&mut *tx)
        .await?;
    let names: Vec<Option<String>> =
        sqlx::query_scalar("SELECT attested_by FROM facts WHERE id = ANY($1)")
            .bind(&open)
            .fetch_all(&mut *tx)
            .await?;
    tx.rollback().await?;
    assert_eq!(names, vec![Some("section 10".to_string()); BATCH]);
    sqlx::raw_sql("DROP TABLE pg_temp.facts, pg_temp.fact_evidence, pg_temp.documents")
        .execute(&mut *conn)
        .await?;
    Ok(())
}
