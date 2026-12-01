//! Restoring a document revives the facts its delete voided. On the internal cluster on 2026-12-01 that
//! statement read all 17.9 million facts (a sequential scan, 20 to 57 seconds) while the restore held its
//! source's row, so every push to the source waited and gave up after 30 seconds (RC-020).
//!
//! The plan targets a temp copy of facts (statistics come only from seeding), so concurrent writes in the
//! shared database cannot flip it. `LIKE ... INCLUDING ALL` copies the indexes the migrations made.
use super::REVIVED_FACTS_SQL;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

const FACTS: u32 = 200_000;

/// Rows the plan read from facts, counting what filters threw away, over all loops.
fn fact_rows_read(node: &serde_json::Value) -> f64 {
    let own = if node["Relation Name"].as_str() == Some("facts") {
        ["Actual Rows", "Rows Removed by Filter"]
            .iter()
            .map(|field| node[*field].as_f64().unwrap_or(0.0))
            .sum::<f64>()
            * node["Actual Loops"].as_f64().unwrap_or(0.0)
    } else {
        0.0
    };
    own + node["Plans"]
        .as_array()
        .map_or(0.0, |children| children.iter().map(fact_rows_read).sum())
}

#[tokio::test]
async fn a_restore_revives_its_facts_without_reading_every_fact() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    crate::db::migrate(&pool).await?;
    let mut tx = pool.begin().await?;
    let deleted_at: DateTime<Utc> = "2026-11-30T10:00:00Z".parse()?;
    let other_delete: DateTime<Utc> = "2026-11-30T11:00:00Z".parse()?;
    // Every tenth fact is voided, at a time no delete in this test names.
    sqlx::raw_sql(&format!(
        "CREATE TEMP TABLE facts (LIKE public.facts INCLUDING ALL) ON COMMIT DROP;
         INSERT INTO facts (id, kb_id, subject_id, object_id, confidence, valid_from,
                            valid_from_precision, layer, phrase, invalidated_at)
              SELECT gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), 0.9,
                     '2023-01-01', 'day', 'open', 'meets',
                     CASE WHEN n % 10 = 0 THEN '2026-01-01T00:00:00Z'::timestamptz END
                FROM generate_series(1, {FACTS}) n;
         ANALYZE pg_temp.facts"
    ))
    .execute(&mut *tx)
    .await?;
    let picked: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM facts OFFSET 1234 LIMIT 5")
        .fetch_all(&mut *tx)
        .await?;
    let (own, voided_since, shared, live) = (picked[0], picked[1], picked[2], picked[3]);
    sqlx::query("UPDATE facts SET invalidated_at = $2 WHERE id = $1")
        .bind(own)
        .bind(deleted_at)
        .execute(&mut *tx)
        .await?;
    // On the delete's list, but voided again later by something else: it stays voided.
    sqlx::query("UPDATE facts SET invalidated_at = $2 WHERE id = $1")
        .bind(voided_since)
        .bind(other_delete)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE facts SET invalidated_at = $2 WHERE id = $1")
        .bind(shared)
        .bind(other_delete)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE facts SET invalidated_at = NULL WHERE id = $1")
        .bind(live)
        .execute(&mut *tx)
        .await?;

    let fact_ids = vec![own, voided_since, live];
    let shared_ids = vec![shared];
    let restored: Vec<Uuid> = fact_ids.iter().chain(&shared_ids).copied().collect();
    let plan: serde_json::Value = sqlx::query_scalar(&format!(
        "EXPLAIN (ANALYZE, FORMAT JSON) {REVIVED_FACTS_SQL}"
    ))
    .persistent(false)
    .bind(&fact_ids)
    .bind(&shared_ids)
    .bind(vec![other_delete])
    .bind(deleted_at)
    .bind(&restored)
    .fetch_one(&mut *tx)
    .await?;
    let mut revived: Vec<Uuid> = sqlx::query_scalar(REVIVED_FACTS_SQL)
        .persistent(false)
        .bind(&fact_ids)
        .bind(&shared_ids)
        .bind(vec![other_delete])
        .bind(deleted_at)
        .bind(&restored)
        .fetch_all(&mut *tx)
        .await?;
    tx.rollback().await?;

    let read = fact_rows_read(&plan[0]["Plan"]);
    assert!(read < 100.0, "{read} fact rows read: {plan:#}");
    let mut expected = vec![own, shared];
    expected.sort();
    revived.sort();
    assert_eq!(
        revived, expected,
        "its own fact and the shared one are revived; the one voided since and the live one are not"
    );
    Ok(())
}
