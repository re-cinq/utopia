//! The recompute's whole-base statements are planned for the base they are given (#1298): a cached
//! statement switches to a generic plan after a few runs, and the generic plan of the source
//! cleanup ran for hours on a production base where the plan for the base's own id takes seconds.
//!
//! The due statements are planned against temp copies of the tables (statistics come only from
//! the seed), so the shared database's concurrent writers cannot flip the plan.
use super::{due_sql, materialize};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

#[tokio::test]
async fn a_recompute_leaves_none_of_its_whole_base_statements_cached_on_its_connection(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let base = Uuid::now_v7();

    materialize(&pool, base).await?;
    materialize(&pool, base).await?;
    let cached: Vec<String> = sqlx::query_scalar(
        "SELECT statement FROM pg_prepared_statements
          WHERE statement LIKE '%kb_id = $1%' AND statement NOT LIKE '%pg_prepared_statements%'",
    )
    .fetch_all(&pool)
    .await?;

    assert_eq!(cached, Vec::<String>::new());
    Ok(())
}

/// The base's bound bindings and the relation types they spread over, as on the internal cluster.
const CLEANUP_BOUND: u32 = 1_767;
const CLEANUP_PREDICATES: u32 = 45;
/// The base's other bindings: undecided phrases carry no direction, so the planner, reading
/// `status` and `direction` as independent, sees few rows that are both bound and directed.
const CLEANUP_UNBOUND: u32 = 34_000;
/// Small enough that the seed stays a few seconds when the whole suite shares the database.
const CLEANUP_ROWS: u32 = 5_000;
const CLEANUP_ENTITIES: u32 = 1_000;
const CLEANUP_OTHER_FACTS: u32 = 15_000;

/// On the internal cluster the planner estimated 34 bound bindings for a base with 1,767 and
/// drove the holding set from them: for each, every live row of its predicate, the row's
/// sources and their statements, the phrase compared last, over an hour under the base's lock.
/// The bindings must be read per source, by the source's phrase, however few the planner thinks
/// there are.
#[tokio::test]
async fn the_source_cleanup_does_not_loop_over_the_bindings_it_underestimates() -> anyhow::Result<()>
{
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        source_cleanup_plan_case(&url),
    )
    .await?
}

async fn source_cleanup_plan_case(url: &str) -> anyhow::Result<()> {
    let pool = PgPoolOptions::new().max_connections(1).connect(url).await?;
    let (base, other) = (Uuid::now_v7(), Uuid::now_v7());
    let (subject_class, object_class) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = pool.begin().await?;
    for table in [
        "facts",
        "typed_fact_sources",
        "phrase_bindings",
        "entities",
        "statement_qualifiers",
        "chunks",
        "documents",
        "fact_evidence",
    ] {
        sqlx::raw_sql(&format!(
            "CREATE TEMP TABLE {table} (LIKE public.{table} INCLUDING ALL) ON COMMIT DROP"
        ))
        .execute(&mut *tx)
        .await?;
    }
    sqlx::raw_sql(&format!(
        "CREATE TEMP TABLE predicates ON COMMIT DROP AS
              SELECT n AS k, gen_random_uuid() AS id FROM generate_series(0, {CLEANUP_PREDICATES} - 1) n;
         INSERT INTO entities (id, kb_id, type_id, canonical_name)
              SELECT gen_random_uuid(), '{base}',
                     CASE WHEN n % 2 = 0 THEN '{subject_class}'::uuid ELSE '{object_class}'::uuid END,
                     'entity ' || n
                FROM generate_series(0, {CLEANUP_ENTITIES} - 1) n;
         INSERT INTO entities (id, kb_id, canonical_name)
              SELECT gen_random_uuid(), '{other}', 'other ' || n
                FROM generate_series(0, {CLEANUP_ENTITIES} - 1) n;
         -- only bound bindings carry a direction (the shape check of phrase_bindings)
         INSERT INTO phrase_bindings (id, kb_id, phrase, subject_type_id, object_type_id,
                                      object_is_value, relation_type_id, direction, status)
              SELECT gen_random_uuid(), '{base}', 'bound ' || n, '{subject_class}', '{object_class}',
                     false, p.id, 'forward', 'bound'
                FROM generate_series(0, {CLEANUP_BOUND} - 1) n
                JOIN predicates p ON p.k = n % {CLEANUP_PREDICATES};
         INSERT INTO phrase_bindings (id, kb_id, phrase, object_is_value, status)
              SELECT gen_random_uuid(), '{base}', 'undecided ' || n, true, 'none'
                FROM generate_series(1, {CLEANUP_UNBOUND}) n;
         -- one statement per typed row, spread over the bound phrases, its subject of the
         -- binding's subject class and its object of the object class, so every source holds
         CREATE TEMP TABLE numbered ON COMMIT DROP AS
              SELECT row_number() OVER (PARTITION BY kb_id, type_id ORDER BY id) - 1 AS k,
                     id, kb_id, type_id
                FROM entities;
         INSERT INTO facts (id, kb_id, subject_id, object_id, layer, phrase)
              SELECT gen_random_uuid(), '{base}', a.id, b.id, 'open', 'Bound  ' || (n % {CLEANUP_BOUND})
                FROM generate_series(0, {CLEANUP_ROWS} - 1) n
                JOIN numbered a ON a.kb_id = '{base}' AND a.type_id = '{subject_class}'
                               AND a.k = n % ({CLEANUP_ENTITIES} / 2)
                JOIN numbered b ON b.kb_id = '{base}' AND b.type_id = '{object_class}'
                               AND b.k = (7 * n + 1) % ({CLEANUP_ENTITIES} / 2);
         INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_id, layer, from_statement_id)
              SELECT gen_random_uuid(), '{base}', s.subject_id, p.id, s.object_id, 'typed', s.id
                FROM facts s
                JOIN predicates p ON p.k = substring(s.phrase from 8)::int % {CLEANUP_PREDICATES};
         INSERT INTO typed_fact_sources (fact_id, statement_id)
              SELECT id, from_statement_id FROM facts WHERE layer = 'typed';
         -- other bases fill the table, so a scan of the base's rows looks dear next to the loop
         INSERT INTO facts (id, kb_id, subject_id, object_value, layer, phrase)
              SELECT gen_random_uuid(), '{other}', o.id, '1'::jsonb, 'open', 'other ' || (n % 500)
                FROM generate_series(1, {CLEANUP_OTHER_FACTS}) n
                JOIN numbered o ON o.kb_id = '{other}' AND o.k = n % {CLEANUP_ENTITIES};
         INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_value, layer, from_statement_id)
              SELECT gen_random_uuid(), '{other}', subject_id, gen_random_uuid(), '1'::jsonb, 'typed', id
                FROM facts WHERE kb_id = '{other}';
         INSERT INTO typed_fact_sources (fact_id, statement_id)
              SELECT id, from_statement_id FROM facts WHERE kb_id = '{other}' AND layer = 'typed';
         -- statistics from every row, not a random sample, and the cluster's planner settings, so
         -- the plan is the same on every run and every server
         SET LOCAL default_statistics_target = 1000;
         ANALYZE pg_temp.facts; ANALYZE pg_temp.typed_fact_sources; ANALYZE pg_temp.phrase_bindings;
         ANALYZE pg_temp.entities; ANALYZE pg_temp.statement_qualifiers; ANALYZE pg_temp.chunks;
         ANALYZE pg_temp.documents; ANALYZE pg_temp.fact_evidence;
         SET LOCAL random_page_cost = 1.1; SET LOCAL work_mem = '32MB'; SET LOCAL jit = off;
         SET LOCAL max_parallel_workers_per_gather = 0"
    ))
    .execute(&mut *tx)
    .await?;

    // the seed has the size it claims: every base source holds, the other base fills the tables
    let (base_sources, holding_sources, other_sources): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE t.kb_id = $1),
                count(*) FILTER (WHERE t.kb_id = $1 AND se.type_id = $3 AND oe.type_id = $4),
                count(*) FILTER (WHERE t.kb_id = $2)
           FROM typed_fact_sources src
           JOIN facts t ON t.id = src.fact_id
           JOIN facts s ON s.id = src.statement_id
           JOIN entities se ON se.id = s.subject_id
      LEFT JOIN entities oe ON oe.id = s.object_id",
    )
    .bind(base)
    .bind(other)
    .bind(subject_class)
    .bind(object_class)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(
        (base_sources, holding_sources, other_sources),
        (
            i64::from(CLEANUP_ROWS),
            i64::from(CLEANUP_ROWS),
            i64::from(CLEANUP_OTHER_FACTS)
        )
    );

    // the seed misleads the planner as the cluster did: bound and directed, estimated far too low
    let estimate: serde_json::Value = sqlx::query_scalar(
        "EXPLAIN (FORMAT JSON) SELECT 1 FROM phrase_bindings b
          WHERE b.kb_id = $1 AND b.status = 'bound'
            AND (b.direction = 'forward' OR b.direction = 'reverse')",
    )
    .persistent(false)
    .bind(base)
    .fetch_one(&mut *tx)
    .await?;
    let plan: serde_json::Value = sqlx::query_scalar(&format!(
        "EXPLAIN (FORMAT JSON) {}",
        super::source_cleanup_sql(false)
    ))
    .persistent(false)
    .bind(base)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;

    let estimated = estimate[0]["Plan"]["Plan Rows"].as_f64().unwrap_or(0.0);
    assert!(
        estimated < f64::from(CLEANUP_BOUND) / 10.0,
        "the seed must make the planner underestimate the bound bindings, got {estimated}"
    );
    let mut probes = Vec::new();
    binding_probes(&plan[0]["Plan"], false, &mut probes);
    assert!(
        !probes.is_empty()
            && probes
                .iter()
                .all(|(in_subplan, index_cond)| { *in_subplan && index_cond.contains("phrase =") }),
        "the bindings must be probed per source by phrase, never scanned to drive a loop, \
         got (in a per-source subplan, index condition) {probes:?}: {plan:#}"
    );
    let mut statement_reads = Vec::new();
    statement_scans(&plan[0]["Plan"], false, &mut statement_reads);
    assert!(
        !statement_reads.is_empty()
            && statement_reads.iter().all(|(in_subplan, index_cond)| {
                *in_subplan && index_cond.contains("id = src.statement_id")
            }),
        "each source's statement must be read by its key inside the per-source subplan, \
         got (in a per-source subplan, index condition) {statement_reads:?}: {plan:#}"
    );
    Ok(())
}

/// The index condition of a scan; a bitmap heap scan has it on its bitmap index scan.
fn index_cond(node: &serde_json::Value) -> &str {
    node["Index Cond"]
        .as_str()
        .or_else(|| node["Plans"][0]["Index Cond"].as_str())
        .unwrap_or("")
}

/// For every scan of the statements (`facts` read as `s`): whether it runs inside a subplan, and
/// its index condition.
fn statement_scans<'a>(
    node: &'a serde_json::Value,
    in_subplan: bool,
    out: &mut Vec<(bool, &'a str)>,
) {
    let in_subplan = in_subplan || node["Parent Relationship"].as_str() == Some("SubPlan");
    if node["Relation Name"].as_str() == Some("facts") && node["Alias"].as_str() == Some("s") {
        out.push((in_subplan, index_cond(node)));
    }
    for child in node["Plans"].as_array().into_iter().flatten() {
        statement_scans(child, in_subplan, out);
    }
}

/// For every scan of `phrase_bindings`: whether it runs inside a subplan (once per outer row, so
/// it cannot drive the plan), and its index condition.
fn binding_probes<'a>(
    node: &'a serde_json::Value,
    in_subplan: bool,
    out: &mut Vec<(bool, &'a str)>,
) {
    let in_subplan = in_subplan || node["Parent Relationship"].as_str() == Some("SubPlan");
    if node["Relation Name"].as_str() == Some("phrase_bindings") {
        out.push((in_subplan, index_cond(node)));
    }
    for child in node["Plans"].as_array().into_iter().flatten() {
        binding_probes(child, in_subplan, out);
    }
}

/// More entities than the bound phrases' statements need, so a read of all of them per binding
/// is far above a read of the statements' own.
const ENTITIES: u32 = 300_000;
const BOUND_PHRASES: u32 = 30;

#[tokio::test]
async fn the_due_statements_are_read_once_from_the_bound_phrases() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let (base, property) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = pool.begin().await?;
    for table in [
        "relation_types",
        "entities",
        "facts",
        "phrase_bindings",
        "statement_qualifiers",
        "errata_actions",
        "typed_fact_sources",
    ] {
        sqlx::raw_sql(&format!(
            "CREATE TEMP TABLE {table} (LIKE public.{table} INCLUDING ALL) ON COMMIT DROP"
        ))
        .execute(&mut *tx)
        .await?;
    }
    sqlx::raw_sql(&format!(
        "INSERT INTO relation_types (id, kb_id, key, label) VALUES ('{property}', '{base}', 'p', 'p');
         INSERT INTO entities (id, kb_id, canonical_name)
              SELECT gen_random_uuid(), '{base}', 'entity ' || n FROM generate_series(1, {ENTITIES}) n;
         -- one statement per entity, spread over the bound phrases and twenty times as many others
         INSERT INTO facts (id, kb_id, subject_id, object_value, layer, phrase)
              SELECT gen_random_uuid(), '{base}', e.id, '1'::jsonb, 'open',
                     CASE WHEN n % 3 = 0 THEN 'bound phrase ' || (n % {BOUND_PHRASES})
                          ELSE 'other phrase ' || (n % 600) END
                FROM (SELECT id, row_number() OVER () n FROM entities) e;
         INSERT INTO phrase_bindings (id, kb_id, phrase, object_is_value, relation_type_id, direction, status)
              SELECT gen_random_uuid(), '{base}', 'bound phrase ' || n, true, '{property}', 'forward', 'bound'
                FROM generate_series(0, {BOUND_PHRASES} - 1) n;
         INSERT INTO phrase_bindings (id, kb_id, phrase, object_is_value, status)
              SELECT gen_random_uuid(), '{base}', 'other phrase ' || n, true,
                     CASE WHEN n % 2 = 0 THEN 'none' ELSE 'undecided' END
                FROM generate_series(0, 599) n;
         ANALYZE pg_temp.relation_types; ANALYZE pg_temp.entities; ANALYZE pg_temp.facts;
         ANALYZE pg_temp.phrase_bindings; ANALYZE pg_temp.statement_qualifiers;
         ANALYZE pg_temp.errata_actions; ANALYZE pg_temp.typed_fact_sources"
    ))
    .execute(&mut *tx)
    .await?;

    let plan: serde_json::Value = sqlx::query_scalar(&format!(
        "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {}",
        due_sql()
    ))
    .persistent(false)
    .bind(base)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;

    let read = entity_rows_read(&plan[0]["Plan"]);
    assert!(
        read <= u64::from(ENTITIES),
        "{read} entity rows read for {ENTITIES} entities: {plan:#}"
    );
    Ok(())
}

/// Rows the plan read from `entities`, counting what filters threw away, over all loops.
fn entity_rows_read(node: &serde_json::Value) -> u64 {
    let own_rows = if node["Relation Name"].as_str() == Some("entities") {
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
            .map_or(0, |children| children.iter().map(entity_rows_read).sum())
}

const OTHER_BASES_FACTS: u32 = 600_000;
const BASE_STATEMENTS: u32 = 300;
const ENTITY_SOURCED_FACTS: u32 = 30_000;

#[tokio::test]
async fn attestation_sync_reads_only_the_facts_of_its_base() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let (base, other_base, rule) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let mut tx = pool.begin().await?;
    for table in [
        "facts",
        "typed_fact_sources",
        "implied_fact_sources",
        "implication_rules",
    ] {
        sqlx::raw_sql(&format!(
            "CREATE TEMP TABLE {table} (LIKE public.{table} INCLUDING ALL) ON COMMIT DROP"
        ))
        .execute(&mut *tx)
        .await?;
    }
    sqlx::raw_sql(&format!(
        "INSERT INTO facts (id, kb_id, subject_id, object_value, layer, phrase, attested_from)
              SELECT gen_random_uuid(), '{other_base}', gen_random_uuid(), '1'::jsonb, 'open',
                     'phrase ' || (n % 50), now()
                FROM generate_series(1, {OTHER_BASES_FACTS}) n;
         INSERT INTO facts (id, kb_id, subject_id, object_value, layer, phrase, attested_from)
              SELECT gen_random_uuid(), '{base}', gen_random_uuid(), '1'::jsonb, 'open',
                     'statement ' || n, now() - make_interval(days => n)
                FROM generate_series(1, {BASE_STATEMENTS}) n;
         -- one typed fact per statement, attested at a time that is not its statement's
         INSERT INTO facts (id, kb_id, subject_id, object_value, layer, phrase, attested_from)
              SELECT gen_random_uuid(), '{base}', gen_random_uuid(), '1'::jsonb, 'typed',
                     'typed ' || n, now()
                FROM generate_series(1, {BASE_STATEMENTS}) n;
         INSERT INTO typed_fact_sources (fact_id, statement_id)
              SELECT t.id, s.id
                FROM (SELECT id, row_number() OVER () n FROM facts WHERE kb_id = '{base}' AND layer = 'typed') t
                JOIN (SELECT id, row_number() OVER () n FROM facts WHERE kb_id = '{base}' AND layer = 'open') s
                  USING (n);
         -- facts a kind-word rule implies: their sources are entities, no statement to attest
         INSERT INTO implication_rules (id, kb_id, trigger, phrase, conclude_property_id, status)
              VALUES ('{rule}', '{base}', 'kind_word', 'kind', gen_random_uuid(), 'approved');
         INSERT INTO facts (id, kb_id, subject_id, object_value, layer, phrase, implied)
              SELECT gen_random_uuid(), '{base}', gen_random_uuid(), '1'::jsonb, 'typed', 'kind ' || n, true
                FROM generate_series(1, {ENTITY_SOURCED_FACTS}) n;
         INSERT INTO implied_fact_sources (fact_id, rule_id, entity_id)
              SELECT id, '{rule}', gen_random_uuid() FROM facts WHERE kb_id = '{base}' AND implied;
         ANALYZE pg_temp.facts; ANALYZE pg_temp.typed_fact_sources;
         ANALYZE pg_temp.implied_fact_sources; ANALYZE pg_temp.implication_rules"
    ))
    .execute(&mut *tx)
    .await?;

    let plan: serde_json::Value = sqlx::query_scalar(&format!(
        "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {}",
        super::typed_attestation_sql(super::SyncScope::Base)
    ))
    .persistent(false)
    .bind(base)
    .bind(None::<&[Uuid]>)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;

    let read = rows_read_from(&plan[0]["Plan"], "facts");
    let base_facts = u64::from(BASE_STATEMENTS * 2 + ENTITY_SOURCED_FACTS);
    assert!(
        read < base_facts * 10,
        "{read} facts rows read for a base of {base_facts} facts among {OTHER_BASES_FACTS} others: {plan:#}"
    );
    Ok(())
}
const GIVEN_BASE_STATEMENTS: u32 = 120_000;
const GIVEN_ROWS: i64 = 7;

/// A recompute for a few rows (a deleted document's, or those following a dated document's statements)
/// reads those rows' sources, not the base: on the internal cluster a recompute for seven facts read the
/// base's 7.3 M facts and all 4.6 M sources and took three minutes (RC-012).
#[tokio::test]
async fn attestation_sync_of_given_rows_reads_only_their_sources() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let (base, rule) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = pool.begin().await?;
    for table in [
        "facts",
        "typed_fact_sources",
        "implied_fact_sources",
        "implication_rules",
    ] {
        sqlx::raw_sql(&format!(
            "CREATE TEMP TABLE {table} (LIKE public.{table} INCLUDING ALL) ON COMMIT DROP"
        ))
        .execute(&mut *tx)
        .await?;
    }
    sqlx::raw_sql(&format!(
        "INSERT INTO facts (id, kb_id, subject_id, object_value, layer, phrase, attested_from)
              SELECT gen_random_uuid(), '{base}', gen_random_uuid(), '1'::jsonb, 'open',
                     'statement ' || n, now() - make_interval(days => n % 900)
                FROM generate_series(1, {GIVEN_BASE_STATEMENTS}) n;
         INSERT INTO facts (id, kb_id, subject_id, object_value, layer, phrase, attested_from)
              SELECT gen_random_uuid(), '{base}', gen_random_uuid(), '1'::jsonb, 'typed',
                     'typed ' || n, now()
                FROM generate_series(1, {GIVEN_BASE_STATEMENTS}) n;
         INSERT INTO typed_fact_sources (fact_id, statement_id)
              SELECT t.id, s.id
                FROM (SELECT id, row_number() OVER () n FROM facts WHERE layer = 'typed') t
                JOIN (SELECT id, row_number() OVER () n FROM facts WHERE layer = 'open') s
                  USING (n);
         INSERT INTO implication_rules (id, kb_id, trigger, phrase, conclude_property_id, status)
              VALUES ('{rule}', '{base}', 'phrase', 'statement', gen_random_uuid(), 'approved');
         -- a tenth of the typed rows are also read by a rule from their statement
         INSERT INTO implied_fact_sources (fact_id, rule_id, statement_id)
              SELECT ts.fact_id, '{rule}', ts.statement_id
                FROM (SELECT fact_id, statement_id, row_number() OVER () n FROM typed_fact_sources) ts
               WHERE ts.n % 10 = 0;
         ANALYZE pg_temp.facts; ANALYZE pg_temp.typed_fact_sources;
         ANALYZE pg_temp.implied_fact_sources; ANALYZE pg_temp.implication_rules"
    ))
    .execute(&mut *tx)
    .await?;
    let mut given: Vec<Uuid> = sqlx::query_scalar(
        "SELECT fact_id FROM (SELECT fact_id, row_number() OVER () n FROM typed_fact_sources) ts
          WHERE ts.n % 10 = 0 LIMIT $1",
    )
    .bind(GIVEN_ROWS)
    .fetch_all(&mut *tx)
    .await?;
    // two rows a rule read from a statement and nothing materialized: reached only through `implied_fact_sources`
    let implied_only: Vec<Uuid> = sqlx::query_scalar(&format!(
        "WITH s AS (INSERT INTO facts (id, kb_id, subject_id, object_value, layer, phrase, attested_from)
                    SELECT gen_random_uuid(), '{base}', gen_random_uuid(), '1'::jsonb, 'open', 'ruled ' || n, now() - interval '9 days'
                      FROM generate_series(1, 2) n RETURNING id),
              t AS (INSERT INTO facts (id, kb_id, subject_id, object_value, layer, phrase, implied, attested_from)
                    SELECT gen_random_uuid(), '{base}', gen_random_uuid(), '1'::jsonb, 'typed', 'ruled', true, now()
                      FROM generate_series(1, 2) RETURNING id),
              pairs AS (SELECT s.id AS statement_id, t.id AS fact_id
                          FROM (SELECT id, row_number() OVER () n FROM s) s
                          JOIN (SELECT id, row_number() OVER () n FROM t) t USING (n))
         INSERT INTO implied_fact_sources (fact_id, rule_id, statement_id)
              SELECT fact_id, '{rule}', statement_id FROM pairs RETURNING fact_id"
    ))
    .fetch_all(&mut *tx)
    .await?;
    given.extend(&implied_only);

    let plan: serde_json::Value = sqlx::query_scalar(&format!(
        "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {}",
        super::typed_attestation_sql(super::SyncScope::Rows)
    ))
    .persistent(false)
    .bind(base)
    .bind(&given)
    .fetch_one(&mut *tx)
    .await?;
    // the same rows reached through their statements (a dated document's pass)
    let statements: Vec<Uuid> = sqlx::query_scalar(
        "SELECT statement_id FROM typed_fact_sources WHERE fact_id = ANY($1)
         UNION
         SELECT statement_id FROM implied_fact_sources WHERE fact_id = ANY($1)",
    )
    .bind(&given)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query("UPDATE facts SET attested_from = now() WHERE id = ANY($1)")
        .bind(&given)
        .execute(&mut *tx)
        .await?;
    let following: serde_json::Value = sqlx::query_scalar(&format!(
        "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {}",
        super::typed_attestation_sql(super::SyncScope::FollowingStatements)
    ))
    .persistent(false)
    .bind(base)
    .bind(&statements)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    let following_top = &following[0]["Plan"];
    let (following_facts, following_sources, following_rule_sources) = (
        rows_read_from(following_top, "facts"),
        rows_read_from(following_top, "typed_fact_sources"),
        rows_read_from(following_top, "implied_fact_sources"),
    );
    assert_eq!(
        following_top["Actual Rows"].as_u64(),
        Some(9),
        "all rows following the 9 statements move: {following:#}"
    );
    assert!(
        following_facts < 200 && following_sources < 200 && following_rule_sources < 200,
        "{following_facts} facts rows, {following_sources} source rows and {following_rule_sources} rule source rows read for the rows following 9 statements: {following:#}"
    );

    let top = &plan[0]["Plan"];
    let (facts, sources, rule_sources) = (
        rows_read_from(top, "facts"),
        rows_read_from(top, "typed_fact_sources"),
        rows_read_from(top, "implied_fact_sources"),
    );
    assert_eq!(given.len(), 9);
    assert_eq!(
        top["Actual Rows"].as_u64(),
        Some(9),
        "all given rows move: {plan:#}"
    );
    assert!(
        facts < 200 && sources < 200 && rule_sources < 200,
        "{facts} facts rows, {sources} source rows and {rule_sources} rule source rows read for 9 given rows in a base of {GIVEN_BASE_STATEMENTS} statements: {plan:#}"
    );
    Ok(())
}

const COPY_BATCH_ROWS: u32 = 300;
const GATHERED_EVIDENCE: u32 = 60_000;
const OTHER_EVIDENCE: u32 = 400_000;

/// The copy checks what a typed row already holds by each row's own key, so a typed row in the
/// batch that has gathered many rows from former sources is not read whole: on
/// the internal cluster one such row with 356,000 evidence rows made a batch of 2,000 read all of
/// them, 126 s instead of 0.5 s (RC-061).
#[tokio::test]
async fn the_copy_does_not_read_the_rows_a_typed_row_already_holds() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let base = Uuid::now_v7();
    let mut tx = pool.begin().await?;
    for table in [
        "facts",
        "typed_fact_sources",
        "implied_fact_sources",
        "fact_evidence",
        "statement_qualifiers",
    ] {
        sqlx::raw_sql(&format!(
            "CREATE TEMP TABLE {table} (LIKE public.{table} INCLUDING ALL) ON COMMIT DROP"
        ))
        .execute(&mut *tx)
        .await?;
    }
    sqlx::raw_sql(&format!(
        "INSERT INTO facts (id, kb_id, subject_id, object_value, layer, phrase)
              SELECT gen_random_uuid(), '{base}', gen_random_uuid(), '1'::jsonb, 'open', 'statement ' || n
                FROM generate_series(1, {COPY_BATCH_ROWS}) n;
         INSERT INTO facts (id, kb_id, subject_id, object_value, layer, phrase)
              SELECT gen_random_uuid(), '{base}', gen_random_uuid(), '1'::jsonb, 'typed', 'typed ' || n
                FROM generate_series(1, {COPY_BATCH_ROWS}) n;
         INSERT INTO typed_fact_sources (fact_id, statement_id)
              SELECT t.id, s.id
                FROM (SELECT id, row_number() OVER () n FROM facts WHERE layer = 'typed') t
                JOIN (SELECT id, row_number() OVER () n FROM facts WHERE layer = 'open') s
                  USING (n);
         -- each statement has one evidence row and one role word, already copied to its typed row
         INSERT INTO fact_evidence (fact_id, chunk_id, quote)
              SELECT s.id, gen_random_uuid(), 'quote' FROM facts s WHERE s.layer = 'open';
         INSERT INTO fact_evidence (fact_id, chunk_id, quote)
              SELECT ts.fact_id, e.chunk_id, e.quote
                FROM typed_fact_sources ts JOIN fact_evidence e ON e.fact_id = ts.statement_id;
         INSERT INTO statement_qualifiers (fact_id, role, value, chunk_id)
              SELECT s.id, 'mood', '\"possible\"'::jsonb, gen_random_uuid() FROM facts s WHERE s.layer = 'open';
         INSERT INTO statement_qualifiers (fact_id, role, value, chunk_id)
              SELECT ts.fact_id, q.role, q.value, q.chunk_id
                FROM typed_fact_sources ts JOIN statement_qualifiers q ON q.fact_id = ts.statement_id;
         -- the evidence of other statements, so the table is not read whole
         INSERT INTO fact_evidence (fact_id, chunk_id, quote)
              SELECT gen_random_uuid(), gen_random_uuid(), 'other' FROM generate_series(1, {OTHER_EVIDENCE});
         INSERT INTO statement_qualifiers (fact_id, role, value, chunk_id)
              SELECT gen_random_uuid(), 'mood', '\"possible\"'::jsonb, gen_random_uuid()
                FROM generate_series(1, {OTHER_EVIDENCE});
         -- one typed row also holds the rows of sources it no longer has
         INSERT INTO fact_evidence (fact_id, chunk_id, quote)
              SELECT (SELECT min(fact_id::text)::uuid FROM typed_fact_sources), gen_random_uuid(), 'former'
                FROM generate_series(1, {GATHERED_EVIDENCE});
         INSERT INTO statement_qualifiers (fact_id, role, value, chunk_id)
              SELECT (SELECT min(fact_id::text)::uuid FROM typed_fact_sources), 'mood', '\"possible\"'::jsonb,
                     gen_random_uuid()
                FROM generate_series(1, {GATHERED_EVIDENCE});
         -- the cluster's estimate: its sample of 199 M evidence rows counts 84,683 facts, so the planner
         -- expects 2,351 rows per fact where most have one, and a batch of 2,000 to reach 2.4 % of
         -- the table; the same share here
         ALTER TABLE pg_temp.fact_evidence ALTER COLUMN fact_id SET (n_distinct = 12500);
         ALTER TABLE pg_temp.statement_qualifiers ALTER COLUMN fact_id SET (n_distinct = 12500);
         ANALYZE pg_temp.facts; ANALYZE pg_temp.typed_fact_sources; ANALYZE pg_temp.implied_fact_sources;
         ANALYZE pg_temp.fact_evidence; ANALYZE pg_temp.statement_qualifiers"
    ))
    .execute(&mut *tx)
    .await?;
    let rows: Vec<Uuid> = sqlx::query_scalar("SELECT fact_id FROM typed_fact_sources")
        .fetch_all(&mut *tx)
        .await?;

    // the cluster's tables are too large to be read whole for one batch; these are not
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await?;
    let mut read = Vec::new();
    for (sql, table) in [
        (super::COPY_EVIDENCE_SQL, "fact_evidence"),
        (super::COPY_ROLE_WORDS_SQL, "statement_qualifiers"),
    ] {
        let plan: serde_json::Value =
            sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {sql}"))
                .persistent(false)
                .bind(&rows)
                .fetch_one(&mut *tx)
                .await?;
        read.push((table, rows_read_from(&plan[0]["Plan"], table), plan));
    }
    tx.rollback().await?;

    for (table, read, plan) in read {
        assert!(
            read < u64::from(COPY_BATCH_ROWS) * 10,
            "{read} {table} rows read to copy onto {COPY_BATCH_ROWS} typed rows, one of which holds {GATHERED_EVIDENCE}: {plan:#}"
        );
    }
    Ok(())
}

/// Rows the plan read from `relation`, counting what filters threw away, over all loops.
fn rows_read_from(node: &serde_json::Value, relation: &str) -> u64 {
    let own_rows = if node["Relation Name"].as_str() == Some(relation) {
        let loops = node["Actual Loops"].as_u64().unwrap_or(1);
        ["Actual Rows", "Rows Removed by Filter"]
            .iter()
            .map(|field| node[*field].as_u64().unwrap_or(0))
            .sum::<u64>()
            * loops
    } else {
        0
    };
    own_rows
        + node["Plans"].as_array().map_or(0, |children| {
            children
                .iter()
                .map(|child| rows_read_from(child, relation))
                .sum()
        })
}
