//! The neighbours read (RC-043) must reach the facts of the asked entities through an index on their side of the fact, read no
//! other fact, look no fact of another predicate up among the typed rows, and read no evidence for a fact that has a predicate
//! or for a statement a typed row stands for.
//!
//! As in the other plan tests, the migrated tables are copied into temporary tables, so the statistics come only from this
//! case and concurrent writes in the shared database cannot flip the plan. `fact_surface_predicate` names `fact_evidence`
//! without a schema, so inside this transaction it reads the temporary copy, whose scans the transaction's statistics count.
use super::entity_neighbours_sql;
use sqlx::postgres::PgPoolOptions;
use utopia_core::models::FactDirection;
use uuid::Uuid;

const ENTITIES: i32 = 20_000;
const ASKED: i32 = 200;
/// How often this transaction has scanned its copy of `fact_evidence`, by any path
const EVIDENCE_SCANS: &str =
    "SELECT coalesce(seq_scan, 0) + coalesce(idx_scan, 0) FROM pg_stat_xact_all_tables
                               WHERE relid = 'pg_temp.fact_evidence'::regclass";

#[tokio::test]
async fn neighbours_read_only_the_facts_of_the_asked_entities_and_no_evidence() -> anyhow::Result<()>
{
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let mut tx = pool.begin().await?;
    let (base, asked) = seed(&mut tx).await?;

    let scans_before: i64 = sqlx::query_scalar(EVIDENCE_SCANS)
        .fetch_one(&mut *tx)
        .await?;

    for (direction, side) in [
        (FactDirection::Out, "subject_id"),
        (FactDirection::In, "object_id"),
    ] {
        let live: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM facts WHERE {side} = ANY($1) AND invalidated_at IS NULL"
        ))
        .bind(&asked)
        .fetch_one(&mut *tx)
        .await?;
        let plan: serde_json::Value = sqlx::query_scalar(&format!(
            "EXPLAIN (ANALYZE, FORMAT JSON) {}",
            entity_neighbours_sql(direction)
        ))
        .persistent(false)
        .bind(base)
        .bind(&asked)
        .bind("defines")
        .fetch_one(&mut *tx)
        .await?;
        let top = &plan[0]["Plan"];
        assert!(
            !passes_over_a_fact_table(top),
            "{direction:?}: a pass over all facts or all typed rows: {plan}"
        );
        let read = fact_rows_read(top);
        assert!(
            read <= live as u64,
            "{direction:?}: {read} fact rows read, the asked entities have {live}: {plan}"
        );
        // The typed-row lookup runs for a fact with this predicate or with none, not for a fact of another predicate, and
        // the plan cannot run it earlier: the lookup itself waits for the relation's key
        let of_this_predicate: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM facts WHERE {side} = ANY($1) AND invalidated_at IS NULL
                AND (predicate_id IS NULL OR predicate_id = '00000000-0000-0002-0000-000000000000')"
        ))
        .bind(&asked)
        .fetch_one(&mut *tx)
        .await?;
        let (lookups, waits_for_the_key) = typed_row_lookups(top);
        assert!(
            lookups <= of_this_predicate as u64 && of_this_predicate < live,
            "{direction:?}: {lookups} typed-row lookups for {of_this_predicate} facts of this predicate: {plan}"
        );
        assert!(
            waits_for_the_key,
            "{direction:?}: the typed-row lookup does not depend on the relation's key: {plan}"
        );
        // Two `defines` facts per subject, each to another object: the asked entities have 400 as subjects, and as many
        // rows as there are such facts as objects
        let listed: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM facts WHERE {side} = ANY($1) AND invalidated_at IS NULL
                AND predicate_id = '00000000-0000-0002-0000-000000000000'"
        ))
        .bind(&asked)
        .fetch_one(&mut *tx)
        .await?;
        assert_eq!(
            top["Actual Rows"].as_i64(),
            Some(listed),
            "{direction:?}: {plan}"
        );
        if direction == FactDirection::Out {
            assert_eq!(listed, i64::from(ASKED) * 2);
        }
    }
    let scans_after: i64 = sqlx::query_scalar(EVIDENCE_SCANS)
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    assert_eq!(scans_after, scans_before, "evidence was read");
    Ok(())
}

/// A fact without a relation that no typed row stands for is named by the wording its evidence proposed, as the detail names
/// it: it is listed when that wording is the asked predicate and not when it is another, and that is the read of evidence.
#[tokio::test]
async fn a_fact_without_a_relation_is_listed_by_the_wording_of_its_evidence() -> anyhow::Result<()>
{
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let mut tx = pool.begin().await?;
    let (base, asked) = seed(&mut tx).await?;
    // Two statements of the first asked entity that no typed row stands for: one worded `defines`, one `mentions`
    let [said_defines, said_mentions] = [19_001, 19_002]
        .map(|n| Uuid::parse_str(&format!("00000000-0000-0000-0000-{n:012}")).expect("a uuid"));
    sqlx::query(
        "WITH said AS (
           INSERT INTO facts (id, kb_id, subject_id, layer, phrase, object_id)
           SELECT gen_random_uuid(), $1, $2, 'open', wording, object
             FROM (VALUES ('defines', $3::uuid), ('mentions', $4::uuid)) v(wording, object)
           RETURNING id, phrase)
         INSERT INTO fact_evidence (fact_id, chunk_id, proposed_predicate)
         SELECT id, gen_random_uuid(), phrase FROM said",
    )
    .bind(base)
    .bind(asked[0])
    .bind(said_defines)
    .bind(said_mentions)
    .execute(&mut *tx)
    .await?;

    let scans_before: i64 = sqlx::query_scalar(EVIDENCE_SCANS)
        .fetch_one(&mut *tx)
        .await?;
    let listed: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT id FROM ({}) neighbours WHERE entity_id = $4",
        entity_neighbours_sql(FactDirection::Out)
    ))
    .bind(base)
    .bind(&asked)
    .bind("defines")
    .bind(asked[0])
    .fetch_all(&mut *tx)
    .await?;
    let scans_after: i64 = sqlx::query_scalar(EVIDENCE_SCANS)
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;

    assert!(listed.contains(&said_defines), "{listed:?}");
    assert!(!listed.contains(&said_mentions), "{listed:?}");
    assert_eq!(listed.len(), 3, "the two typed facts and the worded one");
    assert_eq!(
        scans_after - scans_before,
        2,
        "the evidence of the two statements no typed row stands for, and of no other fact"
    );
    Ok(())
}

/// Temporary copies of the tables the read touches, one base in them, and the entities asked for.
async fn seed(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> anyhow::Result<(Uuid, Vec<Uuid>)> {
    for table in [
        "relation_types",
        "entities",
        "facts",
        "typed_fact_sources",
        "fact_evidence",
    ] {
        sqlx::raw_sql(&format!(
            "CREATE TEMP TABLE {table} (LIKE public.{table} INCLUDING ALL) ON COMMIT DROP"
        ))
        .execute(&mut **tx)
        .await?;
    }
    // Entity n is the subject of ten typed facts, two of them `defines` (relation 0) and one invalidated. Each `defines`
    // fact stands for an open statement with the same ends, as a bound statement leaves it.
    let base = Uuid::now_v7();
    sqlx::query(
        "WITH relations AS (
           INSERT INTO relation_types (id, kb_id, key, label)
           SELECT ('00000000-0000-0002-0000-' || lpad(r::text, 12, '0'))::uuid, $1,
                  CASE WHEN r = 0 THEN 'defines' ELSE 'relation-' || r END, 'relation'
             FROM generate_series(0, 4) r),
         things AS (
           INSERT INTO entities (id, kb_id, canonical_name)
           SELECT ('00000000-0000-0000-0000-' || lpad(n::text, 12, '0'))::uuid, $1, 'thing ' || n
             FROM generate_series(1, $2) n),
         edges AS (
           SELECT ('00000000-0000-0000-' || lpad(k::text, 4, '0') || '-' || lpad(n::text, 12, '0'))::uuid AS id,
                  ('00000000-0000-0001-' || lpad(k::text, 4, '0') || '-' || lpad(n::text, 12, '0'))::uuid AS statement,
                  ('00000000-0000-0000-0000-' || lpad(n::text, 12, '0'))::uuid AS subject,
                  ('00000000-0000-0002-0000-' || lpad((k % 5)::text, 12, '0'))::uuid AS predicate,
                  ('00000000-0000-0000-0000-' || lpad(((n * 7 + k) % $2 + 1)::text, 12, '0'))::uuid AS object,
                  k
             FROM generate_series(1, $2) n, generate_series(1, 10) k),
         typed AS (
           INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_id, invalidated_at)
           SELECT id, $1, subject, predicate, object, CASE WHEN k = 9 THEN now() END FROM edges),
         statements AS (
           INSERT INTO facts (id, kb_id, subject_id, layer, phrase, object_id)
           SELECT statement, $1, subject, 'open', 'defines', object FROM edges WHERE k % 5 = 0)
         INSERT INTO typed_fact_sources (fact_id, statement_id)
         SELECT id, statement FROM edges WHERE k % 5 = 0",
    )
    .bind(base)
    .bind(ENTITIES)
    .execute(&mut **tx)
    .await?;
    sqlx::raw_sql(
        "ANALYZE pg_temp.relation_types; ANALYZE pg_temp.entities; ANALYZE pg_temp.facts;
         ANALYZE pg_temp.typed_fact_sources",
    )
    .execute(&mut **tx)
    .await?;
    let asked = (1..=ASKED)
        .map(|n| {
            Uuid::parse_str(&format!(
                "00000000-0000-0000-0000-{:012}",
                n * 97 % ENTITIES + 1
            ))
        })
        .collect::<Result<Vec<Uuid>, _>>()?;
    Ok((base, asked))
}

/// Rows the plan read from `facts` as the listed fact `f`, counting what filters threw away, over all loops.
fn fact_rows_read(node: &serde_json::Value) -> u64 {
    let own_rows = if node["Relation Name"].as_str() == Some("facts")
        && node["Alias"].as_str() == Some("f")
        && node["Node Type"].as_str() != Some("Bitmap Index Scan")
    {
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
            .map_or(0, |children| children.iter().map(fact_rows_read).sum())
}

fn passes_over_a_fact_table(node: &serde_json::Value) -> bool {
    let whole_table = node["Node Type"].as_str() == Some("Seq Scan")
        && matches!(
            node["Relation Name"].as_str(),
            Some("facts" | "typed_fact_sources" | "fact_evidence")
        );
    whole_table
        || node["Plans"]
            .as_array()
            .is_some_and(|children| children.iter().any(passes_over_a_fact_table))
}

/// How often the plan looked a fact up in `typed_fact_sources`, and whether that lookup sits under a filter on the relation's key.
fn typed_row_lookups(node: &serde_json::Value) -> (u64, bool) {
    fn walk(node: &serde_json::Value, under_key: bool, found: &mut (u64, bool)) {
        let under_key = under_key
            || node["One-Time Filter"]
                .as_str()
                .is_some_and(|filter| filter.contains("r.key"));
        if node["Relation Name"].as_str() == Some("typed_fact_sources") {
            found.0 += node["Actual Loops"].as_u64().unwrap_or(0);
            found.1 = under_key;
        }
        for child in node["Plans"].as_array().into_iter().flatten() {
            walk(child, under_key, found);
        }
    }
    let mut found = (0, false);
    walk(node, false, &mut found);
    found
}
