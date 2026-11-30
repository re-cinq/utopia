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

#[tokio::test]
async fn the_source_cleanup_plans_the_sources_that_hold_once_as_a_cte_the_delete_scans(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;

    let plan_lines: Vec<String> =
        sqlx::query_scalar(&format!("EXPLAIN {}", super::source_cleanup_sql()))
            .persistent(false)
            .bind(Uuid::now_v7())
            .fetch_all(&pool)
            .await?;
    let plan = plan_lines.join("\n");

    assert!(
        plan.contains("CTE holding") && plan.contains("CTE Scan on holding"),
        "the delete must anti-join a CTE built once, not rescan the binding match per source, got:\n{plan}"
    );
    Ok(())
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

/// The source cleanup joins whole tables in one pass (nested loops off, #1553 follow-up), and the setting is handed back for the rest of the transaction:
/// step 3 writes row by row and needs its nested loops.
#[tokio::test]
async fn the_source_cleanup_switches_nested_loops_off_for_itself_and_hands_the_setting_back(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let mut tx = pool.begin().await?;
    let before: String = sqlx::query_scalar("SELECT current_setting('enable_nestloop')")
        .fetch_one(&mut *tx)
        .await?;

    // The statement fails with a division by zero unless nested loops are off while it runs (`random()` keeps the planner from folding the constant)
    super::run_without_nested_loops(
        &mut tx,
        "SELECT CASE WHEN current_setting('enable_nestloop') = 'off' THEN 1 ELSE 1 / (random() * 0)::int END, $1::uuid",
        Uuid::now_v7(),
    )
    .await?;

    let after: String = sqlx::query_scalar("SELECT current_setting('enable_nestloop')")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(after, before);
    tx.rollback().await?;
    Ok(())
}

/// With nested loops off the cleanup keeps and deletes the same sources: a source whose statement died is deleted, a source whose typed row died is
/// deleted (and the pair is rebuilt on a fresh row in step 3), a source that still holds stays.
#[tokio::test]
async fn the_source_cleanup_deletes_the_sources_that_no_longer_hold_and_keeps_the_rest(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await?;
    let [org, ws, kb, class, kept, dead_statement, dead_row, place, property, binding, s_kept, s_dead, s_row] =
        std::array::from_fn(|_| Uuid::now_v7());
    let run = async {
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','cleanup-sources');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','cleanup-sources');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','cleanup-sources');
             INSERT INTO entity_types(id,kb_id,key,label) VALUES ('{class}','{kb}','thing','Thing');
             INSERT INTO entities(id,kb_id,type_id,canonical_name) VALUES
                  ('{kept}','{kb}','{class}','Harbor Bakery'),
                  ('{dead_statement}','{kb}','{class}','Hill Mill'),
                  ('{dead_row}','{kb}','{class}','Dock Brewery'),
                  ('{place}','{kb}','{class}','Port Ellen');
             INSERT INTO relation_types (id,kb_id,key,label,temporal)
                  VALUES ('{property}','{kb}','based_in','based in','state');
             INSERT INTO phrase_bindings
                  (id,kb_id,phrase,subject_type_id,object_type_id,object_is_value,
                   relation_type_id,direction,status)
                  VALUES ('{binding}','{kb}','is based in','{class}','{class}',false,
                          '{property}','forward','bound');
             INSERT INTO facts (id,kb_id,subject_id,object_id,layer,phrase,confidence) VALUES
                  ('{s_kept}','{kb}','{kept}','{place}','open','is based in',0.9),
                  ('{s_dead}','{kb}','{dead_statement}','{place}','open','is based in',0.9),
                  ('{s_row}','{kb}','{dead_row}','{place}','open','is based in',0.9);"
        ))
        .execute(&pool)
        .await?;
        materialize(&pool, kb).await?;
        let typed_of = |statement: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(
                    "SELECT fact_id FROM typed_fact_sources WHERE statement_id = $1",
                )
                .bind(statement)
                .fetch_optional(&pool)
                .await
            }
        };
        let (Some(row_kept), Some(_), Some(row_old)) = (
            typed_of(s_kept).await?,
            typed_of(s_dead).await?,
            typed_of(s_row).await?,
        ) else {
            anyhow::bail!("the bound statements were not typed");
        };

        sqlx::query("UPDATE facts SET invalidated_at = now() WHERE id = $1 OR id = $2")
            .bind(s_dead)
            .bind(row_old)
            .execute(&pool)
            .await?;
        materialize(&pool, kb).await?;

        assert_eq!(typed_of(s_kept).await?, Some(row_kept), "a source that still holds stays on its row");
        assert_eq!(typed_of(s_dead).await?, None, "a source whose statement died is deleted");
        let rebuilt = typed_of(s_row).await?;
        assert!(
            rebuilt.is_some() && rebuilt != Some(row_old),
            "a source whose typed row died is deleted and the pair is rebuilt on a new row"
        );
        anyhow::Ok(())
    }
    .await;
    sqlx::query("DELETE FROM jobs WHERE payload->>'kb_id' = $1")
        .bind(kb.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM knowledge_bases WHERE id = $1")
        .bind(kb)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}

/// What `enable_nestloop` is while the source cleanup deletes a stale source of a base with `noise` extra open statements. A row trigger on
/// `typed_fact_sources` records the setting, so this goes through the real `materialize` path and not through the helper.
async fn nestloop_during_the_source_cleanup(noise: i64) -> anyhow::Result<String> {
    let url = crate::test_db::url().expect("callers skip without a database");
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await?;
    let [org, ws, kb, class, who, place, property, binding, statement] =
        std::array::from_fn(|_| Uuid::now_v7());
    let probe = format!("nl_probe_{}", kb.simple());
    let run = async {
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','cleanup-plan');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','cleanup-plan');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','cleanup-plan');
             INSERT INTO entity_types(id,kb_id,key,label) VALUES ('{class}','{kb}','thing','Thing');
             INSERT INTO entities(id,kb_id,type_id,canonical_name) VALUES
                  ('{who}','{kb}','{class}','Harbor Bakery'),
                  ('{place}','{kb}','{class}','Port Ellen');
             INSERT INTO relation_types (id,kb_id,key,label,temporal)
                  VALUES ('{property}','{kb}','based_in','based in','state');
             INSERT INTO phrase_bindings
                  (id,kb_id,phrase,subject_type_id,object_type_id,object_is_value,
                   relation_type_id,direction,status)
                  VALUES ('{binding}','{kb}','is based in','{class}','{class}',false,
                          '{property}','forward','bound');
             INSERT INTO facts (id,kb_id,subject_id,object_id,layer,phrase,confidence)
                  VALUES ('{statement}','{kb}','{who}','{place}','open','is based in',0.9);
             CREATE TABLE {probe} (setting text);
             CREATE FUNCTION {probe}() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
               IF OLD.statement_id = '{statement}' THEN
                 INSERT INTO {probe} VALUES (current_setting('enable_nestloop'));
               END IF;
               RETURN OLD; END $$;
             CREATE TRIGGER {probe} BEFORE DELETE ON typed_fact_sources
               FOR EACH ROW EXECUTE FUNCTION {probe}();"
        ))
        .execute(&pool)
        .await?;
        if noise > 0 {
            let mut tx = pool.begin().await?;
            sqlx::query("SET LOCAL session_replication_role = 'replica'")
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO facts (id,kb_id,subject_id,object_id,layer,phrase)
                 SELECT gen_random_uuid(), $1, $2, $3, 'open', 'noise' FROM generate_series(1, $4)",
            )
            .bind(kb)
            .bind(who)
            .bind(place)
            .bind(noise)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        materialize(&pool, kb).await?;
        sqlx::query("UPDATE facts SET invalidated_at = now() WHERE id = $1")
            .bind(statement)
            .execute(&pool)
            .await?;
        materialize(&pool, kb).await?;
        let seen: Vec<String> = sqlx::query_scalar(&format!("SELECT setting FROM {probe}"))
            .fetch_all(&pool)
            .await?;
        assert_eq!(seen.len(), 1, "the stale source is deleted once");
        anyhow::Ok(seen[0].clone())
    }
    .await;
    sqlx::query(&format!(
        "DROP TRIGGER IF EXISTS {probe} ON typed_fact_sources"
    ))
    .execute(&pool)
    .await?;
    sqlx::query(&format!("DROP FUNCTION IF EXISTS {probe}()"))
        .execute(&pool)
        .await?;
    sqlx::query(&format!("DROP TABLE IF EXISTS {probe}"))
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM jobs WHERE payload->>'kb_id' = $1")
        .bind(kb.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM knowledge_bases WHERE id = $1")
        .bind(kb)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}

#[tokio::test]
async fn a_large_base_runs_its_source_cleanup_without_nested_loops() -> anyhow::Result<()> {
    if crate::test_db::url().is_none() {
        return Ok(());
    }
    assert_eq!(
        nestloop_during_the_source_cleanup(super::LARGE_BASE_FACTS).await?,
        "off"
    );
    Ok(())
}

#[tokio::test]
async fn a_small_base_keeps_its_nested_loops_in_the_source_cleanup() -> anyhow::Result<()> {
    if crate::test_db::url().is_none() {
        return Ok(());
    }
    assert_eq!(nestloop_during_the_source_cleanup(0).await?, "on");
    Ok(())
}
