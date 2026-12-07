//! The same-name lookup of an entity detail (`same_name_peers` without replay) must find the name through an index: on the
//! internal cluster, where nearly every entity sits in one base, it read every entity of that base on each entity detail (RC-035).
//!
//! The planner chooses its path from statistics, and other tests write to the shared tables, so the columns and indexes of the migrated tables are copied into
//! temporary tables whose statistics come only from this case: one base holding two hundred thousand entities, two of them named alike.
//! The copied indexes get new names, so the check looks for an index condition on the lower-cased name, which only the name indexes
//! (all partial on `merged_into IS NULL`) can give.
use super::same_name_peers_sql;
use uuid::Uuid;

const ENTITIES_IN_BASE: i32 = 200_000;

#[tokio::test]
async fn a_same_name_lookup_finds_the_name_through_an_index() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let mut tx = pool.begin().await?;
    for table in [
        "relation_types",
        "entity_types",
        "entity_merges",
        "entities",
        "facts",
    ] {
        sqlx::raw_sql(&format!(
            "CREATE TEMP TABLE {table} (LIKE public.{table} INCLUDING ALL) ON COMMIT DROP"
        ))
        .execute(&mut *tx)
        .await?;
    }
    let base = Uuid::now_v7();
    let asked = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO entities (id, kb_id, canonical_name)
         SELECT CASE WHEN n = 1 THEN $2 ELSE gen_random_uuid() END, $1,
                CASE WHEN n <= 2 THEN 'Zhang Wei' ELSE 'person ' || n END
           FROM generate_series(1, $3) n",
    )
    .bind(base)
    .bind(asked)
    .bind(ENTITIES_IN_BASE)
    .execute(&mut *tx)
    .await?;
    sqlx::raw_sql("ANALYZE pg_temp.entities")
        .execute(&mut *tx)
        .await?;
    let plan: serde_json::Value = sqlx::query_scalar(&format!(
        "EXPLAIN (FORMAT JSON) {}",
        same_name_peers_sql(false)
    ))
    .bind(base)
    .bind(asked)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;

    assert!(finds_the_name_through_an_index(&plan[0]["Plan"]), "{plan}");
    Ok(())
}

fn finds_the_name_through_an_index(node: &serde_json::Value) -> bool {
    let by_name = node["Index Cond"]
        .as_str()
        .is_some_and(|condition| condition.contains("lower("));
    by_name
        || node["Plans"]
            .as_array()
            .is_some_and(|children| children.iter().any(finds_the_name_through_an_index))
}
