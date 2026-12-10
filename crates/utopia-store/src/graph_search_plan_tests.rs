//! A substring search (`search_entities`, `exact = false`) must not read all of `facts` or every entity of the database; in production the alias half
//! walked the name facts of every base on each search, tens of seconds each time. Both canonical names and aliases must have their ids found by the
//! trigram index (a bitmap scan for `LIKE`) by pattern, rather than reading a whole base and filtering.
//!
//! The planner picks indexes by statistics, and other tests write the shared tables at the same time. So the migrated tables are copied with columns and indexes into temporary tables, and statistics come only from
//! this case: the searched base has twenty thousand entities and twenty thousand name facts, and fifty other bases have two thousand each.
use super::search_count_sql;
use uuid::Uuid;

const OTHER_BASES: i32 = 50;
const OTHER_BASE_SIZE: i32 = 2000;
const SEARCHED_BASE_SIZE: i32 = 20000;

async fn build_tables(conn: &mut sqlx::PgConnection, on_commit: &str) -> anyhow::Result<Uuid> {
    for table in ["relation_types", "entities", "facts"] {
        sqlx::raw_sql(&format!(
            "CREATE TEMP TABLE {table} (LIKE public.{table} INCLUDING ALL) {on_commit}"
        ))
        .execute(&mut *conn)
        .await?;
    }
    let searched_base = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO relation_types (id, kb_id, key, label, builtin)
         SELECT gen_random_uuid(), CASE WHEN n = 0 THEN $1 ELSE gen_random_uuid() END, 'known_as', 'known as', true
           FROM generate_series(0, $2) n",
    )
    .bind(searched_base)
    .bind(OTHER_BASES)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO entities (id, kb_id, canonical_name)
         SELECT gen_random_uuid(), nr.kb_id, 'entity ' || n
           FROM relation_types nr, generate_series(1, CASE WHEN nr.kb_id = $1 THEN $2 ELSE $3 END) n",
    )
    .bind(searched_base)
    .bind(SEARCHED_BASE_SIZE)
    .bind(OTHER_BASE_SIZE)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_value)
         SELECT gen_random_uuid(), nr.kb_id, gen_random_uuid(), nr.id, jsonb_build_object('value', 'alias ' || n)
           FROM relation_types nr, generate_series(1, CASE WHEN nr.kb_id = $1 THEN $2 ELSE $3 END) n",
    )
    .bind(searched_base)
    .bind(SEARCHED_BASE_SIZE)
    .bind(OTHER_BASE_SIZE)
    .execute(&mut *conn)
    .await?;
    sqlx::raw_sql(
        "ANALYZE pg_temp.relation_types; ANALYZE pg_temp.entities; ANALYZE pg_temp.facts",
    )
    .execute(&mut *conn)
    .await?;
    Ok(searched_base)
}

#[tokio::test]
async fn a_substring_search_reads_names_through_the_trigram_indexes() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let mut tx = pool.begin().await?;
    let searched_base = build_tables(&mut tx, "ON COMMIT DROP").await?;
    let plan: serde_json::Value = sqlx::query_scalar(&format!(
        "EXPLAIN (FORMAT JSON) {}",
        search_count_sql(false, false)
    ))
    .bind(searched_base)
    .bind("%alias 55%")
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;

    let mut tables = Vec::new();
    tables_read_by_pattern_index(&plan[0]["Plan"], &mut tables);
    tables.sort();
    assert_eq!(tables, ["entities", "facts"], "{plan}");
    Ok(())
}

/// Seven searches in a row on the same connection: sqlx caches prepared statements, and from the sixth on Postgres may switch to a generic plan that ignores the pattern,
/// so each search must be planned again for its own text (`persistent(false)`).
#[tokio::test]
async fn a_short_search_is_planned_for_its_text_on_every_run() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let searched_base = {
        let mut conn = pool.acquire().await?;
        sqlx::raw_sql("SET plan_cache_mode = auto")
            .execute(&mut *conn)
            .await?;
        build_tables(&mut conn, "").await?
    };
    for _ in 0..7 {
        super::search_entities(&pool, searched_base, "zq", 50, 0, None, false).await?;
    }
    let generic_plans: Vec<i64> = sqlx::query_scalar(
        "SELECT generic_plans FROM pg_prepared_statements
          WHERE statement LIKE '%LIKE lower($2)%' AND statement NOT LIKE '%pg_prepared_statements%'",
    )
    .fetch_all(&pool)
    .await?;
    sqlx::raw_sql(
        "DROP TABLE pg_temp.facts; DROP TABLE pg_temp.entities; DROP TABLE pg_temp.relation_types",
    )
    .execute(&pool)
    .await?;

    assert_eq!(
        generic_plans.iter().sum::<i64>(),
        0,
        "generic plans per prepared search statement: {generic_plans:?}"
    );
    Ok(())
}

fn tables_read_by_pattern_index<'a>(node: &'a serde_json::Value, tables: &mut Vec<&'a str>) {
    let matches_pattern = node["Recheck Cond"]
        .as_str()
        .is_some_and(|cond| cond.contains("~~"));
    if node["Node Type"] == "Bitmap Heap Scan" && matches_pattern {
        tables.extend(node["Relation Name"].as_str());
    }
    for child in node["Plans"].as_array().into_iter().flatten() {
        tables_read_by_pattern_index(child, tables);
    }
}
