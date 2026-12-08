//! A batch read by external id (RC-039) finds all its keys in one query. It must read only the rows it
//! asks for through `documents_source_key_idx`, not the source's documents, and return only the live ones.
//!
//! As in `documents_source_plan_tests`, the plan targets a temp copy of documents, so concurrent writes in
//! the shared database cannot flip it. `LIKE ... INCLUDING ALL` copies the indexes the migrations made.
use super::LIVE_BY_EXTERNAL_KEYS_SQL;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

const DOCUMENTS: u32 = 200_000;
const SOURCES: u32 = 40;

#[tokio::test]
async fn a_batch_of_500_keys_reads_only_its_rows_and_returns_the_live_ones() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let mut tx = pool.begin().await?;
    // Every document has a key `item:n` in source n % 40; every seventh is in the trash, and those
    // with n % 7 = 1 are tombstoned.
    sqlx::raw_sql(&format!(
        "CREATE TEMP TABLE documents (LIKE public.documents INCLUDING ALL) ON COMMIT DROP;
         INSERT INTO documents (id, kb_id, source_id, filename, sha256, external_key, deleted_at, missing_since)
              SELECT gen_random_uuid(),
                     '00000000-0000-0000-0000-000000000001'::uuid,
                     ('00000000-0000-0000-0000-' || lpad((n % {SOURCES})::text, 12, '0'))::uuid,
                     'file-' || n || '.md',
                     'sha-' || n,
                     'item:' || n,
                     CASE WHEN n % 7 = 0 THEN now() END,
                     CASE WHEN n % 7 = 1 THEN now() END
                FROM generate_series(1, {DOCUMENTS}) n;
         ANALYZE pg_temp.documents"
    ))
    .execute(&mut *tx)
    .await?;

    // 450 keys of source 3, of which two in seven are trashed or tombstoned, and 50 keys never filed there.
    let source = Uuid::parse_str("00000000-0000-0000-0000-000000000003")?;
    let mut keys: Vec<String> = (0..450)
        .map(|i| format!("item:{}", 3 + i * SOURCES))
        .collect();
    keys.extend((0..50).map(|i| format!("item:{}", 4 + i * SOURCES)));
    let live = (0..450u32)
        .filter(|i| !matches!((3 + i * SOURCES) % 7, 0 | 1))
        .count() as u64;

    let plan: serde_json::Value = sqlx::query_scalar(&format!(
        "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {LIVE_BY_EXTERNAL_KEYS_SQL}"
    ))
    .persistent(false)
    .bind(source)
    .bind(&keys)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    let top = &plan[0]["Plan"];
    let read = document_rows_read(top);
    assert!(read <= 500, "{read} document rows read for 500 keys");
    assert_eq!(
        top["Actual Rows"].as_u64(),
        Some(live),
        "live rows returned"
    );
    Ok(())
}

/// Rows the plan read from `documents`, counting what filters threw away, over all loops.
fn document_rows_read(node: &serde_json::Value) -> u64 {
    let own_rows = if node["Relation Name"].as_str() == Some("documents") {
        ["Actual Rows", "Rows Removed by Filter"]
            .iter()
            .map(|field| node[*field].as_u64().unwrap_or(0))
            .sum::<u64>()
            * node["Actual Loops"].as_u64().unwrap_or(0)
    } else {
        0
    };
    own_rows
        + node["Plans"]
            .as_array()
            .map_or(0, |children| children.iter().map(document_rows_read).sum())
}
