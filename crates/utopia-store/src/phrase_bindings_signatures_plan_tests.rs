//! The signatures of a library are counted and ranked without looking up evidence for every statement (RC-023).
//!
//! On the internal cluster on 2026-12-02 one `align_phrases` run spent 1 h 54 min in this statement for the largest
//! base (5.3 million live open statements in 34,628 groups). The plan looked up the statement's evidence (an index scan of
//! `fact_evidence_pkey` plus a sort, per statement) for every statement before ranking them, although only the
//! three examples of each group show it.
//!
//! The tests run against temp copies of the tables (`LIKE ... INCLUDING ALL` keeps the keys and indexes the
//! migrations made), so concurrent writes in the shared database cannot flip the plan. Two things are checked: the
//! statement answers exactly what the old one answered (`LEGACY_SQL`, as it was before RC-023), and its plan looks up
//! evidence for the examples only.
use super::{signatures_sql, PhraseSignature};
use sqlx::postgres::PgPoolOptions;
use sqlx::Postgres;
use uuid::Uuid;

/// The statement as it was before RC-023: the evidence is looked up inside `live`, for every statement.
const LEGACY_SQL: &str = r#"WITH live AS (
             SELECT f.id, lower(btrim(regexp_replace(f.phrase, '\s+', ' ', 'g'))) AS phrase,
                    s.type_id AS subject_type_id, o.type_id AS object_type_id,
                    (f.object_id IS NULL) AS object_is_value,
                    s.canonical_name AS subject_name,
                    coalesce(o.canonical_name, f.object_value #>> '{value}', '') AS object_name,
                    f.phrase AS spelling, fe.chunk_id, fe.quote_start, fe.quote_end, f.recorded_at
             FROM facts f
             JOIN entities s ON s.id = f.subject_id
             LEFT JOIN entities o ON o.id = f.object_id
             LEFT JOIN LATERAL (
                 SELECT chunk_id, quote_start, quote_end FROM fact_evidence
                 WHERE fact_id = f.id
                 ORDER BY (quote_start IS NULL OR quote_end IS NULL), chunk_id
                 LIMIT 1
             ) fe ON true
             WHERE f.kb_id = $1 AND f.layer = 'open' AND f.invalidated_at IS NULL
               AND f.phrase IS NOT NULL AND btrim(f.phrase) <> ''
         ),
         ranked AS (
             SELECT l.*,
                    row_number() OVER (PARTITION BY l.phrase, l.subject_type_id, l.object_type_id, l.object_is_value
                                       ORDER BY l.recorded_at, l.id) AS rn
             FROM live l
         ),
         grouped AS (
             SELECT r.phrase, r.subject_type_id, r.object_type_id, r.object_is_value, count(*) AS count,
                    array_agg(r.subject_name || ' —' || r.spelling || '→ ' || r.object_name ORDER BY r.rn)
                        FILTER (WHERE r.rn <= 3) AS examples,
                    array_agg(coalesce(substr(c.text, r.quote_start + 1, r.quote_end - r.quote_start), '') ORDER BY r.rn)
                        FILTER (WHERE r.rn <= 3) AS quotes,
                    array_agg(r.id ORDER BY r.rn) FILTER (WHERE r.rn <= 3) AS example_statement_ids
             FROM ranked r
             LEFT JOIN chunks c ON c.id = r.chunk_id AND r.rn <= 3
             GROUP BY r.phrase, r.subject_type_id, r.object_type_id, r.object_is_value
         )
         SELECT g.phrase, g.subject_type_id, st.key AS subject_type_key,
                g.object_type_id, ot.key AS object_type_key, g.object_is_value, g.count,
                coalesce(g.examples, '{}') AS examples, coalesce(g.quotes, '{}') AS quotes,
                coalesce(g.example_statement_ids, '{}'::uuid[]) AS example_statement_ids
         FROM grouped g
         LEFT JOIN entity_types st ON st.id = g.subject_type_id
         LEFT JOIN entity_types ot ON ot.id = g.object_type_id
         ORDER BY g.count DESC, g.phrase, g.subject_type_id, g.object_type_id, g.object_is_value"#;

const KB: &str = "00000000-0000-4000-8000-00000000000a";
const OTHER_KB: &str = "00000000-0000-4000-8000-00000000000b";

type Shape = (
    String,
    Option<Uuid>,
    Option<Uuid>,
    bool,
    i64,
    Vec<String>,
    Vec<String>,
    Vec<Uuid>,
    (Option<String>, Option<String>),
);

fn shape(s: PhraseSignature) -> Shape {
    (
        s.phrase,
        s.subject_type_id,
        s.object_type_id,
        s.object_is_value,
        s.count,
        s.examples,
        s.quotes,
        s.example_statement_ids,
        (s.subject_type_key, s.object_type_key),
    )
}

/// Temp copies of the four tables the statement reads, filled with `facts` statements of the library `KB` (and a few
/// of another library, which must not count). The data is deterministic, so a failure can be reproduced.
async fn seed(tx: &mut sqlx::Transaction<'_, Postgres>, facts: u32) -> anyhow::Result<()> {
    sqlx::raw_sql(&format!(
        "CREATE TEMP TABLE entities (LIKE public.entities INCLUDING ALL) ON COMMIT DROP;
         CREATE TEMP TABLE facts (LIKE public.facts INCLUDING ALL) ON COMMIT DROP;
         CREATE TEMP TABLE chunks (LIKE public.chunks INCLUDING ALL) ON COMMIT DROP;
         CREATE TEMP TABLE fact_evidence (LIKE public.fact_evidence INCLUDING ALL) ON COMMIT DROP;
         CREATE TEMP TABLE entity_types (LIKE public.entity_types INCLUDING ALL) ON COMMIT DROP;

         INSERT INTO entity_types (id, kb_id, key, label)
              VALUES ('00000000-0000-4000-8000-0000000000a1', '{KB}', 'company', 'Company'),
                     ('00000000-0000-4000-8000-0000000000b1', '{KB}', 'person', 'Person'),
                     ('00000000-0000-4000-8000-0000000000c1', '{KB}', 'product', 'Product'),
                     ('00000000-0000-4000-8000-0000000000d1', '{KB}', 'place', 'Place');

         -- 40 subjects of class A, 40 of class B, objects: 10 of class C, 5 of class D, 5 without a class
         -- (beside a literal object, only `object_is_value` tells those apart)
         INSERT INTO entities (id, kb_id, type_id, canonical_name)
              SELECT ('00000000-0000-4000-8000-' || lpad(n::text, 12, '0'))::uuid, '{KB}',
                     CASE WHEN n <= 40 THEN '00000000-0000-4000-8000-0000000000a1'::uuid
                          WHEN n <= 80 THEN '00000000-0000-4000-8000-0000000000b1'::uuid
                          WHEN n <= 90 THEN '00000000-0000-4000-8000-0000000000c1'::uuid
                          WHEN n <= 95 THEN '00000000-0000-4000-8000-0000000000d1'::uuid
                          END,
                     CASE WHEN n <= 80 THEN 'Company-' || n ELSE 'Object-' || n END
                FROM generate_series(1, 100) n;

         INSERT INTO chunks (id, kb_id, document_id, seq, text)
              SELECT ('00000000-0000-4000-8000-c' || lpad(n::text, 11, '0'))::uuid, '{KB}', gen_random_uuid(), n,
                     'chunk text number ' || n || ': the quick brown fox jumps over the lazy dog'
                FROM generate_series(1, 50) n;

         -- Phrases in four spellings of two phrases (one with inner whitespace to collapse); ties in recorded_at (seven distinct minutes), so the id
         -- breaks them; some statements are not live, not open, or have no phrase, and do not count.
         INSERT INTO facts (id, kb_id, subject_id, object_id, object_value, confidence, valid_from,
                            valid_from_precision, layer, phrase, recorded_at, invalidated_at)
              SELECT ('f0000000-0000-4000-8000-' || lpad(n::text, 12, '0'))::uuid,
                     CASE WHEN n % 23 = 0 THEN '{OTHER_KB}'::uuid ELSE '{KB}'::uuid END,
                     ('00000000-0000-4000-8000-' || lpad((1 + (n * 7) % 80)::text, 12, '0'))::uuid,
                     CASE WHEN n % 5 = 0 THEN NULL
                          ELSE ('00000000-0000-4000-8000-' || lpad((81 + n % 20)::text, 12, '0'))::uuid END,
                     CASE WHEN n % 5 = 0 THEN jsonb_build_object('value', 'v' || (n % 3)) END,
                     0.9, '2023-01-01T00:00:00Z', 'day',
                     -- an open statement always has a phrase (`facts_open_statement_shape`); the one without is typed
                     CASE WHEN n % 11 = 0 OR n % 19 = 0 THEN 'typed' ELSE 'open' END,
                     CASE WHEN n % 19 = 0 THEN NULL
                          WHEN n % 17 = 0 THEN '   '
                          WHEN n % 3 = 0 THEN 'owns'
                          WHEN n % 3 = 1 THEN '  Owns '
                          WHEN n % 2 = 0 THEN 'supplies   to'
                          ELSE 'Supplies to' END,
                     '2026-01-01T10:00:00Z'::timestamptz + (n % 7) * interval '1 minute',
                     CASE WHEN n % 13 = 0 THEN '2026-06-01T00:00:00Z'::timestamptz END
                FROM generate_series(1, {facts}) n;

         -- Evidence: none for every fourth statement, otherwise one to three pieces; some without a position.
         INSERT INTO fact_evidence (fact_id, chunk_id, quote_start, quote_end)
              SELECT ('f0000000-0000-4000-8000-' || lpad(n::text, 12, '0'))::uuid,
                     ('00000000-0000-4000-8000-c' || lpad((1 + (n + k) % 50)::text, 11, '0'))::uuid,
                     CASE WHEN (n + k) % 3 = 0 THEN NULL ELSE 2 + k END,
                     CASE WHEN (n + k) % 3 = 0 THEN NULL ELSE 12 + k END
                FROM generate_series(1, {facts}) n, generate_series(0, 2) k
               WHERE n % 4 <> 0 AND k <= n % 3;

         ANALYZE pg_temp.entities;
         ANALYZE pg_temp.facts;
         ANALYZE pg_temp.chunks;
         ANALYZE pg_temp.fact_evidence"
    ))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Evidence lookups the plan made and evidence rows it read, over all loops (an index scan of `fact_evidence` runs
/// once per statement it serves; a scan of the whole table would be one loop that reads every row).
fn evidence_reads(node: &serde_json::Value) -> (f64, f64) {
    let own = if node["Relation Name"].as_str() == Some("fact_evidence") {
        let loops = node["Actual Loops"].as_f64().unwrap_or(0.0);
        let rows = [
            "Actual Rows",
            "Rows Removed by Filter",
            "Rows Removed by Index Recheck",
        ]
        .iter()
        .map(|field| node[*field].as_f64().unwrap_or(0.0))
        .sum::<f64>();
        (loops, rows * loops)
    } else {
        (0.0, 0.0)
    };
    node["Plans"].as_array().map_or(own, |children| {
        children
            .iter()
            .map(evidence_reads)
            .fold(own, |(l, r), (cl, cr)| (l + cl, r + cr))
    })
}

#[tokio::test]
async fn the_signatures_are_what_the_statement_before_rc_023_answered() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    crate::db::migrate(&pool).await?;
    let mut tx = pool.begin().await?;
    seed(&mut tx, 400).await?;
    let kb: Uuid = KB.parse()?;

    let now: Vec<Shape> = sqlx::query_as::<_, PhraseSignature>(&signatures_sql())
        .bind(kb)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(shape)
        .collect();
    let before: Vec<Shape> = sqlx::query_as::<_, PhraseSignature>(LEGACY_SQL)
        .bind(kb)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(shape)
        .collect();
    tx.rollback().await?;

    // The seed is rich enough to mean something: groups that differ in the class at either end (one phrase and
    // subject class with two object classes), in a literal
    // object, groups with more than three statements, examples with a quote and examples without one.
    assert!(now.len() >= 12, "{} groups: {now:#?}", now.len());
    assert!(now.iter().any(|s| s.3), "a group with a literal object");
    assert!(
        now.iter().any(|s| !s.3 && s.2.is_none()),
        "a group whose entity object has no class"
    );
    assert!(
        now.iter().any(|s| s.8 .0.is_some() && s.8 .1.is_some()),
        "groups carry their class keys"
    );
    assert!(
        now.iter().any(|s| s.4 > 3),
        "a group with more than three statements"
    );
    assert!(
        now.iter().any(|s| s.6.iter().any(String::is_empty)),
        "an example without a quote"
    );
    assert!(
        now.iter().any(|s| s.6.iter().any(|q| !q.is_empty())),
        "an example with a quote"
    );
    assert!(now
        .iter()
        .all(|s| s.5.len() <= 3 && s.5.len() == s.6.len() && s.5.len() == s.7.len()));
    assert_eq!(
        now, before,
        "same groups, counts, examples, quotes and order"
    );
    Ok(())
}

#[tokio::test]
async fn the_signatures_look_up_evidence_for_the_examples_only() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    crate::db::migrate(&pool).await?;
    let mut tx = pool.begin().await?;
    seed(&mut tx, 20_000).await?;
    let kb: Uuid = KB.parse()?;

    let plan: serde_json::Value = sqlx::query_scalar(&format!(
        "EXPLAIN (ANALYZE, FORMAT JSON) {}",
        signatures_sql()
    ))
    .persistent(false)
    .bind(kb)
    .fetch_one(&mut *tx)
    .await?;
    let groups = sqlx::query_as::<_, PhraseSignature>(&signatures_sql())
        .bind(kb)
        .fetch_all(&mut *tx)
        .await?
        .len();
    tx.rollback().await?;

    // Three examples per group, one evidence lookup each. The statement before RC-023 looked evidence up for
    // every live statement: 14,313 lookups for the twelve groups of this seed.
    // A statement has at most three pieces of evidence in this seed, so an example reads at most three rows.
    let (lookups, rows) = evidence_reads(&plan[0]["Plan"]);
    assert!(
        lookups <= (groups * 3) as f64,
        "{lookups} evidence lookups for {groups} groups: {plan:#}"
    );
    assert!(
        rows <= (groups * 3 * 3) as f64,
        "{rows} evidence rows read for {groups} groups: {plan:#}"
    );
    Ok(())
}
