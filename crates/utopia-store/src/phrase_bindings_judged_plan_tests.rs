//! The aligner's signatures leave out the statements of structured sources without asking per statement (RC-056).
//!
//! On the internal cluster the largest base has about 6.3 million live open statements, nearly all of them pushed by
//! `statements` sources. Whether a statement has evidence from a document is a question about its evidence, and
//! asking it once per statement is the plan RC-023 removed. The statement works the answer out as one set, starting
//! from the documents.
//!
//! The tests run against temp copies of the tables, as `signatures_plan_tests` does. Three things are checked: the
//! counts are what a plain per-statement question answers (`REFERENCE_SQL`), a base without a structured source is
//! read by the statement every other caller uses, and the plan reads the evidence a fixed number of times plus the
//! examples, however many statements there are.
use super::{judged_signatures_sql, signatures_sql, signatures_to_judge, JudgedSignature};
use sqlx::postgres::PgPoolOptions;
use sqlx::Postgres;
use uuid::Uuid;

const KB: &str = "00000000-0000-4000-8000-00000000000a";
const OTHER_KB: &str = "00000000-0000-4000-8000-00000000000b";
/// Documents of the seed: 1 to 20 under a statements source, 21 to 25 under a statements source that opted in,
/// 26 to 30 under a folder, 31 without a source.
const DOCUMENTS: usize = 31;

/// The same answer asked the plain way, once per statement: a statement is left out when it has evidence from a
/// structured source and none from any other document.
const REFERENCE_SQL: &str = r#"
    SELECT lower(btrim(regexp_replace(f.phrase, '\s+', ' ', 'g'))) AS phrase,
           s.type_id, o.type_id, (f.object_id IS NULL),
           count(*) FILTER (WHERE NOT x.structured OR x.document) AS judged,
           count(*) AS statements
      FROM facts f
      JOIN entities s ON s.id = f.subject_id
 LEFT JOIN entities o ON o.id = f.object_id
     CROSS JOIN LATERAL (
           SELECT coalesce(bool_or(so.kind = 'statements'
                                   AND so.config->'align_phrases' IS DISTINCT FROM 'true'::jsonb), false) AS structured,
                  coalesce(bool_or(d.id IS NOT NULL
                                   AND NOT coalesce(so.kind = 'statements'
                                       AND so.config->'align_phrases' IS DISTINCT FROM 'true'::jsonb, false)), false) AS document
             FROM fact_evidence fe
        LEFT JOIN documents d ON d.id = fe.document_id
        LEFT JOIN sources so ON so.id = d.source_id
            WHERE fe.fact_id = f.id
           ) x
     WHERE f.kb_id = $1 AND f.layer = 'open' AND f.invalidated_at IS NULL
       AND f.phrase IS NOT NULL AND btrim(f.phrase) <> ''
     GROUP BY 1, 2, 3, 4"#;

type Counted = (String, Option<Uuid>, Option<Uuid>, bool, i64, i64);

fn counted(mut found: Vec<JudgedSignature>) -> Vec<Counted> {
    found.sort_by_key(|j| j.signature.key());
    found
        .into_iter()
        .map(|j| {
            let s = j.signature;
            (
                s.phrase,
                s.subject_type_id,
                s.object_type_id,
                s.object_is_value,
                s.count,
                j.statements,
            )
        })
        .collect()
}

/// Temp copies of the tables the statement reads, with `facts` statements of the library `KB`. With `structured`
/// false the two statements sources are folders: the same base, pushed as documents.
async fn seed(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    facts: u32,
    structured: bool,
) -> anyhow::Result<()> {
    let pushed = if structured { "statements" } else { "folder" };
    sqlx::raw_sql(&format!(
        "CREATE TEMP TABLE entities (LIKE public.entities INCLUDING ALL) ON COMMIT DROP;
         CREATE TEMP TABLE facts (LIKE public.facts INCLUDING ALL) ON COMMIT DROP;
         CREATE TEMP TABLE chunks (LIKE public.chunks INCLUDING ALL) ON COMMIT DROP;
         CREATE TEMP TABLE fact_evidence (LIKE public.fact_evidence INCLUDING ALL) ON COMMIT DROP;
         CREATE TEMP TABLE entity_types (LIKE public.entity_types INCLUDING ALL) ON COMMIT DROP;
         CREATE TEMP TABLE sources (LIKE public.sources INCLUDING ALL) ON COMMIT DROP;
         CREATE TEMP TABLE documents (LIKE public.documents INCLUDING ALL) ON COMMIT DROP;

         INSERT INTO entity_types (id, kb_id, key, label)
              VALUES ('00000000-0000-4000-8000-0000000000a1', '{KB}', 'test', 'Test'),
                     ('00000000-0000-4000-8000-0000000000b1', '{KB}', 'function', 'Function'),
                     ('00000000-0000-4000-8000-0000000000c1', '{KB}', 'file', 'File');

         INSERT INTO entities (id, kb_id, type_id, canonical_name)
              SELECT ('00000000-0000-4000-8000-' || lpad(n::text, 12, '0'))::uuid, '{KB}',
                     CASE WHEN n <= 40 THEN '00000000-0000-4000-8000-0000000000a1'::uuid
                          WHEN n <= 80 THEN '00000000-0000-4000-8000-0000000000b1'::uuid
                          WHEN n <= 95 THEN '00000000-0000-4000-8000-0000000000c1'::uuid
                          END,
                     'Thing-' || n
                FROM generate_series(1, 100) n;

         INSERT INTO sources (id, kb_id, kind, name, config)
              VALUES ('00000000-0000-4000-8000-5000000000a1', '{KB}', '{pushed}', 'coverage', '{{}}'),
                     ('00000000-0000-4000-8000-5000000000b1', '{KB}', '{pushed}', 'tickets',
                      '{{\"align_phrases\": true}}'),
                     ('00000000-0000-4000-8000-5000000000c1', '{KB}', 'folder', 'handbook',
                      '{{\"align_phrases\": false}}');

         INSERT INTO documents (id, kb_id, filename, sha256, source_id)
              SELECT ('00000000-0000-4000-8000-d' || lpad(n::text, 11, '0'))::uuid, '{KB}', 'doc-' || n, 'x' || n,
                     CASE WHEN n <= 20 THEN '00000000-0000-4000-8000-5000000000a1'::uuid
                          WHEN n <= 25 THEN '00000000-0000-4000-8000-5000000000b1'::uuid
                          WHEN n <= 30 THEN '00000000-0000-4000-8000-5000000000c1'::uuid
                          END
                FROM generate_series(1, {DOCUMENTS}) n;

         -- Chunk c belongs to document 1 + c % 31
         INSERT INTO chunks (id, kb_id, document_id, seq, text)
              SELECT ('00000000-0000-4000-8000-c' || lpad(c::text, 11, '0'))::uuid, '{KB}',
                     ('00000000-0000-4000-8000-d' || lpad((1 + c % {DOCUMENTS})::text, 11, '0'))::uuid, c,
                     'chunk text number ' || c
                FROM generate_series(1, 600) c;

         INSERT INTO facts (id, kb_id, subject_id, object_id, object_value, confidence, valid_from,
                            valid_from_precision, layer, phrase, recorded_at, invalidated_at)
              SELECT ('f0000000-0000-4000-8000-' || lpad(n::text, 12, '0'))::uuid,
                     CASE WHEN n % 23 = 0 THEN '{OTHER_KB}'::uuid ELSE '{KB}'::uuid END,
                     ('00000000-0000-4000-8000-' || lpad((1 + (n * 7) % 80)::text, 12, '0'))::uuid,
                     CASE WHEN n % 5 = 0 THEN NULL
                          ELSE ('00000000-0000-4000-8000-' || lpad((81 + n % 20)::text, 12, '0'))::uuid END,
                     CASE WHEN n % 5 = 0 THEN jsonb_build_object('value', 'v' || (n % 3)) END,
                     0.9, '2023-01-01T00:00:00Z', 'day',
                     CASE WHEN n % 11 = 0 THEN 'typed' ELSE 'open' END,
                     -- `line_start` only ever comes with evidence of the statements source (see below)
                     CASE WHEN n % 7 = 0 THEN 'line_start'
                          WHEN n % 3 = 0 THEN 'covers'
                          WHEN n % 3 = 1 THEN '  Covers '
                          ELSE 'defined   in' END,
                     '2026-01-01T10:00:00Z'::timestamptz + (n % 7) * interval '1 minute',
                     CASE WHEN n % 13 = 0 THEN '2026-06-01T00:00:00Z'::timestamptz END
                FROM generate_series(1, {facts}) n;

         -- Evidence: none for every ninth statement, otherwise one to three pieces. A statement's pieces fall on
         -- different documents, so some statements have evidence of one source only and some of several. Every
         -- nineteenth piece has no document. A `line_start` statement always has evidence, all of it of the
         -- statements source.
         INSERT INTO fact_evidence (fact_id, chunk_id, document_id, quote_start, quote_end)
              SELECT ('f0000000-0000-4000-8000-' || lpad(n::text, 12, '0'))::uuid,
                     ('00000000-0000-4000-8000-c' || lpad(c::text, 11, '0'))::uuid,
                     CASE WHEN n % 7 <> 0 AND (n + k) % 19 = 0 THEN NULL
                          ELSE ('00000000-0000-4000-8000-d' || lpad((1 + c % {DOCUMENTS})::text, 11, '0'))::uuid END,
                     2 + k, 12 + k
                FROM generate_series(1, {facts}) n, generate_series(0, 2) k,
                     LATERAL (SELECT CASE WHEN n % 7 = 0 THEN 31 * (1 + k) + (n % 20)
                                          ELSE k * 200 + 1 + (n * (k + 1)) % 200 END AS c) pick
               WHERE (n % 9 <> 0 OR n % 7 = 0) AND k <= n % 3;

         ANALYZE pg_temp.entities;
         ANALYZE pg_temp.facts;
         ANALYZE pg_temp.chunks;
         ANALYZE pg_temp.fact_evidence;
         ANALYZE pg_temp.sources;
         ANALYZE pg_temp.documents"
    ))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn connect() -> anyhow::Result<Option<sqlx::PgPool>> {
    let Some(url) = crate::test_db::url() else {
        return Ok(None);
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    crate::db::migrate(&pool).await?;
    Ok(Some(pool))
}

#[tokio::test]
async fn a_statement_counts_unless_all_its_evidence_is_of_a_structured_source() -> anyhow::Result<()>
{
    let Some(pool) = connect().await? else {
        return Ok(());
    };
    let mut tx = pool.begin().await?;
    seed(&mut tx, 3_000, true).await?;
    let kb: Uuid = KB.parse()?;

    let found: Vec<JudgedSignature> = sqlx::query_as(&judged_signatures_sql())
        .bind(kb)
        .fetch_all(&mut *tx)
        .await?;
    let mut reference: Vec<Counted> = sqlx::query_as(REFERENCE_SQL)
        .bind(kb)
        .fetch_all(&mut *tx)
        .await?;
    reference.sort_by_key(|r| (r.0.clone(), r.1, r.2, r.3));
    // The examples of a judged signature are judged statements: none has evidence of the statements source alone
    let shown: Vec<Uuid> = found
        .iter()
        .filter(|j| j.signature.count > 0)
        .flat_map(|j| j.signature.example_statement_ids.clone())
        .collect();
    let unjudged_shown: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM fact_evidence fe
           JOIN documents d ON d.id = fe.document_id
           JOIN sources so ON so.id = d.source_id
          WHERE fe.fact_id = ANY($1) AND so.name = 'coverage'
            AND NOT EXISTS (SELECT 1 FROM fact_evidence o JOIN documents od ON od.id = o.document_id
                             WHERE o.fact_id = fe.fact_id
                               AND od.source_id IS DISTINCT FROM so.id)",
    )
    .bind(&shown)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;

    // The seed means something: a signature nothing but the statements source brought, signatures of both, and
    // statements that count although a statements source brought them too.
    assert!(
        found
            .iter()
            .any(|j| j.signature.phrase == "line_start" && j.signature.count == 0),
        "a signature only a structured source brought: {found:#?}"
    );
    assert!(
        found
            .iter()
            .any(|j| j.signature.count > 0 && j.signature.count < j.statements),
        "a signature of both"
    );
    for j in &found {
        assert!(j.signature.examples.len() <= 3 && !j.signature.examples.is_empty());
        assert_eq!(
            j.signature.examples.len(),
            j.signature.example_statement_ids.len()
        );
    }
    assert_eq!(unjudged_shown, 0);

    assert_eq!(counted(found), reference);
    Ok(())
}

#[tokio::test]
async fn a_base_without_a_structured_source_is_read_as_before() -> anyhow::Result<()> {
    let Some(pool) = connect().await? else {
        return Ok(());
    };
    let mut tx = pool.begin().await?;
    seed(&mut tx, 3_000, false).await?;
    let kb: Uuid = KB.parse()?;
    let all: Vec<JudgedSignature> = sqlx::query_as(&signatures_sql())
        .bind(kb)
        .fetch_all(&mut *tx)
        .await?;
    // The same base read by the statement with the source check: nothing is left out
    let checked: Vec<JudgedSignature> = sqlx::query_as(&judged_signatures_sql())
        .bind(kb)
        .fetch_all(&mut *tx)
        .await?;
    tx.rollback().await?;
    assert!(all.len() >= 6, "{} groups", all.len());
    assert!(all.iter().all(|j| j.signature.count == j.statements));
    let shape = |found: Vec<JudgedSignature>| -> Vec<_> {
        found
            .into_iter()
            .map(|j| {
                (
                    j.signature.key(),
                    j.signature.count,
                    j.statements,
                    j.signature.examples,
                    j.signature.quotes,
                    j.signature.example_statement_ids,
                )
            })
            .collect()
    };
    assert_eq!(shape(all), shape(checked));
    Ok(())
}

/// A base whose sources all deliver documents does not pay for the check: `signatures_to_judge` reads it with the
/// statement every other caller uses. Real tables here, so the base is its own.
#[tokio::test]
async fn only_a_base_with_a_structured_source_is_read_with_the_source_check() -> anyhow::Result<()>
{
    let Some(pool) = connect().await? else {
        return Ok(());
    };
    let (org, ws, kb, subject, source, document, chunk, statement) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','judged-signatures');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','judged-signatures');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','judged-signatures');
         INSERT INTO sources(id,kb_id,kind,name) VALUES ('{source}','{kb}','api','pushed documents');
         INSERT INTO documents(id,kb_id,filename,sha256,source_id) VALUES ('{document}','{kb}','a.md','x{document}','{source}');
         INSERT INTO chunks(id,kb_id,document_id,seq,text) VALUES ('{chunk}','{kb}','{document}',0,'a.ts has 40 lines');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES ('{subject}','{kb}','a.ts');
         INSERT INTO facts(id,kb_id,subject_id,object_value,layer,phrase)
              VALUES ('{statement}','{kb}','{subject}','{{\"value\": \"40\"}}','open','line_end');
         INSERT INTO fact_evidence(fact_id,chunk_id,document_id) VALUES ('{statement}','{chunk}','{document}');"
    ))
    .execute(&pool)
    .await?;
    let run = async {
        let counts = |found: Vec<JudgedSignature>| -> Vec<(i64, i64)> {
            found
                .iter()
                .map(|j| (j.signature.count, j.statements))
                .collect()
        };
        // Documents pushed through `api` are documents
        assert_eq!(counts(signatures_to_judge(&pool, kb).await?), vec![(1, 1)]);
        sqlx::query("UPDATE sources SET kind='statements' WHERE id=$1")
            .bind(source)
            .execute(&pool)
            .await?;
        assert_eq!(counts(signatures_to_judge(&pool, kb).await?), vec![(0, 1)]);
        // The switch, stored the way the source's other settings are
        crate::sources::update(
            &pool,
            source,
            None,
            Some(&serde_json::json!({ "align_phrases": true })),
            None,
            None,
            None,
        )
        .await?;
        assert_eq!(counts(signatures_to_judge(&pool, kb).await?), vec![(1, 1)]);
        // Anything but the boolean is unset
        crate::sources::update(
            &pool,
            source,
            None,
            Some(&serde_json::json!({ "align_phrases": "yes" })),
            None,
            None,
            None,
        )
        .await?;
        assert_eq!(counts(signatures_to_judge(&pool, kb).await?), vec![(0, 1)]);
        anyhow::Ok(())
    }
    .await;
    sqlx::query("DELETE FROM organizations WHERE id=$1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}

/// Scans and lookups of `fact_evidence` in the plan, over all loops, and the rows they read.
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
async fn the_source_check_reads_the_evidence_by_document_not_by_statement() -> anyhow::Result<()> {
    let Some(pool) = connect().await? else {
        return Ok(());
    };
    let kb: Uuid = KB.parse()?;
    for facts in [20_000u32, 60_000] {
        let mut tx = pool.begin().await?;
        seed(&mut tx, facts, true).await?;
        let plan: serde_json::Value = sqlx::query_scalar(&format!(
            "EXPLAIN (ANALYZE, FORMAT JSON) {}",
            judged_signatures_sql()
        ))
        .persistent(false)
        .bind(kb)
        .fetch_one(&mut *tx)
        .await?;
        let groups = sqlx::query_as::<_, JudgedSignature>(&judged_signatures_sql())
            .bind(kb)
            .fetch_all(&mut *tx)
            .await?
            .len();
        let evidence: i64 = sqlx::query_scalar("SELECT count(*) FROM fact_evidence")
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        let (lookups, rows) = evidence_reads(&plan[0]["Plan"]);
        // Three examples per group, one lookup each (RC-023), and the two halves of the source check: each reads the
        // evidence in one pass or once per document. Asked per statement it would be one lookup for each of the
        // 15,000 live statements of the smaller seed, and three times that for the larger.
        let allowed = (groups * 3 + 2 * DOCUMENTS) as f64;
        assert!(
            lookups <= allowed,
            "{lookups} evidence lookups for {groups} groups and {facts} statements: {plan:#}"
        );
        // Each half reads each piece of evidence at most once; an example reads at most three
        assert!(
            rows <= (2 * evidence + (groups * 3 * 3) as i64) as f64,
            "{rows} evidence rows read of {evidence}: {plan:#}"
        );
    }
    Ok(())
}
