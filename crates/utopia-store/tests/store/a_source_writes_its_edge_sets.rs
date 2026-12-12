//! RC-055: a source writes machine-made edges as typed facts, one whole set per request. A set is
//! replaced as a whole, a fact that left its last set is retracted unless something else holds it, and
//! the other engines leave a fact a set holds alone. Skipped without `UTOPIA_DATABASE_URL`.

use std::time::Instant;

use serde_json::json;
use sqlx::PgPool;
use utopia_core::models::Source;
use utopia_core::AppError;
use utopia_store::edge_sets::{self, Edge, Node, Outcome};
use uuid::Uuid;

struct Base {
    pool: PgPool,
    kb: Uuid,
    source: Source,
    /// `covers`, declared eternal, no phrase bound
    covers: Uuid,
    /// The class the kind word `SourceFile` is bound to
    class: Uuid,
}

/// A base with a class `SourceFile` its kind word is bound to, an eternal relation `covers`, and a
/// statements source whose names are identities; a body to run in it, then teardown.
async fn in_base<F, Fut>(body: F) -> anyhow::Result<()>
where
    F: FnOnce(Base) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let ids: [Uuid; 7] = std::array::from_fn(|_| Uuid::now_v7());
    let [org, ws, kb, class, covers, source, other] = ids;
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations (id, name) VALUES ('{org}', 'edge-sets');
         INSERT INTO workspaces (id, org_id, name) VALUES ('{ws}', '{org}', 'edge-sets');
         INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ('{kb}', '{ws}', 'edge-sets');
         INSERT INTO entity_types (id, kb_id, key, label) VALUES ('{class}', '{kb}', 'source_file', 'SourceFile');
         INSERT INTO type_bindings (id, kb_id, kind_word, type_id, status)
             VALUES ('{other}', '{kb}', 'sourcefile', '{class}', 'bound');
         INSERT INTO relation_types (id, kb_id, key, label, temporal) VALUES
             ('{covers}', '{kb}', 'covers', 'covers', 'eternal');
         INSERT INTO sources (id, kb_id, kind, name, config)
             VALUES ('{source}', '{kb}', 'statements', 'coverage', '{{\"names\": \"identity\"}}');"
    ))
    .execute(&pool)
    .await?;
    let source = utopia_store::sources::get(&pool, source).await?;
    let run = body(Base {
        pool: pool.clone(),
        kb,
        source,
        covers,
        class,
    })
    .await;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}

fn file(name: &str) -> Node {
    Node {
        name: name.into(),
        kind: "SourceFile".into(),
    }
}

fn covers(subject: &str, object: &str, object_lines: Option<[i32; 2]>) -> Edge {
    Edge {
        subject: file(subject),
        predicate: "covers".into(),
        object: file(object),
        subject_lines: None,
        object_lines,
        subject_ref: None,
        object_ref: None,
    }
}

/// `covers` with the caller's references on both ends (RC-055 amendment)
fn covers_ref(subject: &str, subject_ref: &str, object: &str, object_ref: &str) -> Edge {
    Edge {
        subject_lines: Some([4, 4]),
        subject_ref: Some(subject_ref.into()),
        object_ref: Some(object_ref.into()),
        ..covers(subject, object, None)
    }
}

fn code(error: AppError) -> &'static str {
    match error {
        AppError::Invalid { code, .. } => code,
        other => panic!("expected a refusal with a code, got {other:?}"),
    }
}

impl Base {
    async fn write(
        &self,
        set: &str,
        revision: &str,
        edges: &[Edge],
    ) -> anyhow::Result<edge_sets::Written> {
        Ok(edge_sets::write(&self.pool, &self.source, set, revision, edges).await?)
    }

    async fn refused(&self, edges: &[Edge]) -> &'static str {
        code(
            edge_sets::write(&self.pool, &self.source, "set", "r", edges)
                .await
                .expect_err("the write must be refused"),
        )
    }

    /// The live fact ids of `subject covers object`, by name.
    async fn facts(&self, subject: &str, object: &str) -> anyhow::Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar(
            "SELECT f.id FROM facts f
               JOIN entities s ON s.id = f.subject_id JOIN entities o ON o.id = f.object_id
              WHERE f.kb_id = $1 AND f.predicate_id = $2 AND f.invalidated_at IS NULL
                AND s.canonical_name = $3 AND o.canonical_name = $4 ORDER BY f.id",
        )
        .bind(self.kb)
        .bind(self.covers)
        .bind(subject)
        .bind(object)
        .fetch_all(&self.pool)
        .await?)
    }

    async fn the_fact(&self, subject: &str, object: &str) -> anyhow::Result<Uuid> {
        let facts = self.facts(subject, object).await?;
        assert_eq!(
            facts.len(),
            1,
            "one live fact for {subject} covers {object}"
        );
        Ok(facts[0])
    }

    async fn members(&self, set: &str) -> anyhow::Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT count(*) FROM edge_set_members WHERE source_id = $1 AND set_key = $2",
        )
        .bind(self.source.id)
        .bind(set)
        .fetch_one(&self.pool)
        .await?)
    }

    async fn count(&self, sql: &str) -> anyhow::Result<i64> {
        Ok(sqlx::query_scalar(sql)
            .bind(self.kb)
            .fetch_one(&self.pool)
            .await?)
    }

    async fn jobs(&self) -> anyhow::Result<i64> {
        self.count("SELECT count(*) FROM jobs WHERE payload->>'kb_id' = $1::text")
            .await
    }

    /// An open statement of the base, for the rows that point at one.
    async fn statement(&self, subject: &str) -> anyhow::Result<Uuid> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO facts (id, kb_id, subject_id, layer, phrase, object_value)
             SELECT $1, $2, e.id, 'open', 'covers', '{\"value\": \"x\"}'::jsonb
               FROM entities e WHERE e.kb_id = $2 AND e.canonical_name = $3 LIMIT 1",
        )
        .bind(id)
        .bind(self.kb)
        .bind(subject)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// A document of the source with one chunk that is evidence of `fact`.
    async fn evidence(&self, fact: Uuid) -> anyhow::Result<Uuid> {
        let (document, chunk) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(
            "INSERT INTO documents (id, kb_id, source_id, filename, sha256) VALUES ($1, $2, $3, 'd.txt', $4)",
        )
        .bind(document)
        .bind(self.kb)
        .bind(self.source.id)
        .bind(document.to_string())
        .execute(&self.pool)
        .await?;
        sqlx::query("INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES ($1, $2, $3, 0, 'a covers b')")
            .bind(chunk)
            .bind(self.kb)
            .bind(document)
            .execute(&self.pool)
            .await?;
        sqlx::query("INSERT INTO fact_evidence (fact_id, chunk_id, document_id, quote) VALUES ($1, $2, $3, 'a covers b')")
            .bind(fact)
            .bind(chunk)
            .bind(document)
            .execute(&self.pool)
            .await?;
        Ok(document)
    }
}

#[tokio::test]
async fn a_set_is_created_left_unchanged_replaced_and_shrunk() -> anyhow::Result<()> {
    in_base(|base| async move {
        let first = [
            covers("o/r:a.test.ts", "o/r:add.ts", Some([1, 5])),
            covers("o/r:a.test.ts", "o/r:add.ts", Some([9, 12])),
            covers("o/r:a.test.ts", "o/r:sub.ts", None),
        ];
        let written = base.write("test:a>src", "r1", &first).await?;
        assert_eq!(
            (written.result, written.edges, written.names_created, written.facts_created),
            (Outcome::Created, 3, 3, 2),
            "two ranges between the same two files are one fact with two member rows"
        );
        assert_eq!(base.members("test:a>src").await?, 3);
        let add = base.the_fact("o/r:a.test.ts", "o/r:add.ts").await?;
        let sub = base.the_fact("o/r:a.test.ts", "o/r:sub.ts").await?;
        let shape: (String, f32, bool, Option<chrono::DateTime<chrono::Utc>>, Option<Uuid>) = sqlx::query_as(
            "SELECT layer, confidence, implied, valid_from, from_statement_id FROM facts WHERE id = $1",
        )
        .bind(add)
        .fetch_one(&base.pool)
        .await?;
        assert_eq!(shape, ("typed".into(), 1.0, false, None, None), "typed, certain, undated");

        // The same revision again writes nothing
        let again = base.write("test:a>src", "r1", &first).await?;
        assert_eq!((again.result, again.facts_created, again.names_created), (Outcome::Unchanged, 0, 0));
        assert_eq!(base.the_fact("o/r:a.test.ts", "o/r:add.ts").await?, add);

        // A new revision replaces the set: one range left, one file left, one file new
        let second = [
            covers("o/r:a.test.ts", "o/r:add.ts", Some([1, 5])),
            covers("o/r:a.test.ts", "o/r:mul.ts", None),
        ];
        let replaced = base.write("test:a>src", "r2", &second).await?;
        assert_eq!(
            (replaced.result, replaced.edges, replaced.facts_created, replaced.facts_retracted),
            (Outcome::Updated, 2, 1, 1)
        );
        assert_eq!(base.members("test:a>src").await?, 2);
        assert_eq!(base.the_fact("o/r:a.test.ts", "o/r:add.ts").await?, add, "a kept edge keeps its fact");
        assert!(base.facts("o/r:a.test.ts", "o/r:sub.ts").await?.is_empty(), "the edge that left is retracted");
        let voided: bool = sqlx::query_scalar("SELECT invalidated_at IS NOT NULL FROM facts WHERE id = $1")
            .bind(sub)
            .fetch_one(&base.pool)
            .await?;
        assert!(voided, "retracted on the record axis, not deleted");

        // No job follows a write, and nothing became a document
        assert_eq!(base.jobs().await?, 0);
        assert_eq!(base.count("SELECT count(*) FROM documents WHERE kb_id = $1").await?, 0);
        Ok(())
    })
    .await
}

/// RC-055: a push does no background work, whatever it creates, replaces or retracts.
#[tokio::test]
async fn writing_replacing_and_deleting_a_set_queues_no_job_and_leaves_no_mark(
) -> anyhow::Result<()> {
    in_base(|base| async move {
        let last_job_id: i64 = sqlx::query_scalar("SELECT COALESCE(max(id), 0) FROM jobs")
            .fetch_one(&base.pool)
            .await?;

        let first = [
            covers("o/r:a.test.ts", "o/r:add.ts", Some([1, 5])),
            covers("o/r:a.test.ts", "o/r:add.ts", Some([9, 12])),
            covers("o/r:a.test.ts", "o/r:sub.ts", None),
            covers("o/r:a.test.ts", "o/r:mul.ts", Some([20, 30])),
        ];
        base.write("test:a>src", "r1", &first).await?;
        base.write("test:a>src", "r1", &first).await?;
        let second = [
            covers("o/r:a.test.ts", "o/r:add.ts", Some([1, 5])),
            covers("o/r:a.test.ts", "o/r:div.ts", None),
        ];
        let replaced = base.write("test:a>src", "r2", &second).await?;
        assert!(replaced.facts_retracted > 0, "the replace retracts facts");
        edge_sets::delete(&base.pool, base.source.id, "test:a>src").await?;

        let mut touched: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM entities WHERE kb_id = $1 UNION ALL SELECT id FROM facts WHERE kb_id = $1",
        )
        .bind(base.kb)
        .fetch_all(&base.pool)
        .await?;
        touched.extend([base.kb, base.source.id]);
        let patterns: Vec<String> = touched.iter().map(|id| format!("%{id}%")).collect();

        let jobs: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM jobs WHERE id > $1 AND payload::text LIKE ANY($2::text[])",
        )
        .bind(last_job_id)
        .bind(&patterns)
        .fetch_one(&base.pool)
        .await?;
        let recompute_marks = base
            .count("SELECT count(*) FROM typed_recompute_marks WHERE kb_id = $1")
            .await?;
        let provenance_marks = base
            .count("SELECT count(*) FROM provenance_marks WHERE kb_id = $1")
            .await?;
        assert_eq!(
            (jobs, recompute_marks, provenance_marks),
            (0, 0, 0),
            "no job queued, no recompute mark, no provenance mark"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_fact_that_left_a_set_stays_while_something_else_holds_it() -> anyhow::Result<()> {
    in_base(|base| async move {
        let all = ["o/r:set.ts", "o/r:doc.ts", "o/r:typed.ts", "o/r:implied.ts", "o/r:free.ts"];
        let edges: Vec<Edge> = all.iter().map(|object| covers("o/r:t.ts", object, None)).collect();
        base.write("one", "r1", &edges).await?;
        // another set of the source
        base.write("two", "r1", &[covers("o/r:t.ts", "o/r:set.ts", None)]).await?;
        // evidence of a document
        base.evidence(base.the_fact("o/r:t.ts", "o/r:doc.ts").await?).await?;
        // a statement behind it
        let statement = base.statement("o/r:t.ts").await?;
        sqlx::query("INSERT INTO typed_fact_sources (fact_id, statement_id) VALUES ($1, $2)")
            .bind(base.the_fact("o/r:t.ts", "o/r:typed.ts").await?)
            .bind(statement)
            .execute(&base.pool)
            .await?;
        // a rule behind it
        let rule = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO implication_rules (id, kb_id, trigger, phrase, conclude_property_id, status)
             VALUES ($1, $2, 'phrase', 'covers', $3, 'approved')",
        )
        .bind(rule)
        .bind(base.kb)
        .bind(base.covers)
        .execute(&base.pool)
        .await?;
        sqlx::query("INSERT INTO implied_fact_sources (fact_id, rule_id, statement_id) VALUES ($1, $2, $3)")
            .bind(base.the_fact("o/r:t.ts", "o/r:implied.ts").await?)
            .bind(rule)
            .bind(statement)
            .execute(&base.pool)
            .await?;

        let gone = base.write("one", "r2", &[covers("o/r:t.ts", "o/r:kept.ts", None)]).await?;
        assert_eq!(gone.facts_retracted, 1, "only the fact nothing else holds");
        for held in &all[..4] {
            assert_eq!(base.facts("o/r:t.ts", held).await?.len(), 1, "{held} is still held");
        }
        assert!(base.facts("o/r:t.ts", "o/r:free.ts").await?.is_empty());

        // The other set lets go too: now nothing holds it
        let last = edge_sets::delete(&base.pool, base.source.id, "two").await?;
        assert_eq!((last.result, last.facts_retracted), (Outcome::Deleted, 1));
        assert!(base.facts("o/r:t.ts", "o/r:set.ts").await?.is_empty());
        assert_eq!(base.members("two").await?, 0);
        // A set the source does not hold
        assert_eq!(edge_sets::delete(&base.pool, base.source.id, "two").await?.result, Outcome::Unchanged);
        // Writing a set with no edges is the delete
        assert_eq!(base.write("one", "r3", &[]).await?.result, Outcome::Deleted);
        assert!(base.facts("o/r:t.ts", "o/r:kept.ts").await?.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_set_damaged_from_outside_is_written_again() -> anyhow::Result<()> {
    in_base(|base| async move {
        let edges = [
            covers("o/r:t.ts", "o/r:a.ts", Some([3, 4])),
            covers("o/r:t.ts", "o/r:b.ts", None),
        ];
        base.write("set", "r1", &edges).await?;
        let damaged = base.the_fact("o/r:t.ts", "o/r:a.ts").await?;
        // another engine voids the fact (a merge, a person)
        sqlx::query("UPDATE facts SET invalidated_at = now() WHERE id = $1")
            .bind(damaged)
            .execute(&base.pool)
            .await?;
        let healed = base.write("set", "r1", &edges).await?;
        assert_eq!(
            (healed.result, healed.facts_created),
            (Outcome::Updated, 1),
            "same revision, but a member row stands on a dead fact"
        );
        assert_ne!(base.the_fact("o/r:t.ts", "o/r:a.ts").await?, damaged);
        assert_eq!(
            base.write("set", "r1", &edges).await?.result,
            Outcome::Unchanged
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_door_and_the_rules_refuse_before_anything_is_written() -> anyhow::Result<()> {
    in_base(|base| async move {
        let ok = covers("o/r:t.ts", "o/r:a.ts", None);
        // bounds
        let many: Vec<Edge> = (0..=edge_sets::MAX_EDGES)
            .map(|n| covers("o/r:t.ts", &format!("o/r:{n}.ts"), None))
            .collect();
        assert_eq!(base.refused(&many).await, "too_many_edges");
        assert_eq!(base.refused(&[covers("o/r:t.ts", "o/r:a.ts", Some([0, 3]))]).await, "bad_lines");
        assert_eq!(base.refused(&[covers("o/r:t.ts", "o/r:a.ts", Some([7, 3]))]).await, "bad_lines");
        assert_eq!(base.refused(&[covers("  ", "o/r:a.ts", None)]).await, "missing_field");
        assert_eq!(
            code(edge_sets::write(&base.pool, &base.source, " ", "r", std::slice::from_ref(&ok)).await.unwrap_err()),
            "missing_field"
        );
        assert_eq!(
            code(edge_sets::write(&base.pool, &base.source, "set", "", std::slice::from_ref(&ok)).await.unwrap_err()),
            "missing_field"
        );
        // the kind word must be bound to a class
        let mut unbound = ok.clone();
        unbound.object.kind = "Definition".into();
        assert_eq!(base.refused(&[unbound]).await, "unknown_kind");
        // the relation rule
        let relation = |key: &'static str| {
            let mut edge = ok.clone();
            edge.predicate = key.into();
            edge
        };
        let (state, attribute, bound) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        sqlx::raw_sql(&format!(
            "INSERT INTO relation_types (id, kb_id, key, label, temporal, kind, datatype) VALUES
                 ('{state}', '{kb}', 'owns', 'owns', 'state', 'relation', NULL),
                 ('{attribute}', '{kb}', 'size', 'size', 'eternal', 'attribute', 'number'),
                 ('{bound}', '{kb}', 'defines', 'defines', 'eternal', 'relation', NULL);
             INSERT INTO phrase_bindings (id, kb_id, phrase, relation_type_id, direction, status)
                 VALUES ('{state}', '{kb}', 'defines', '{bound}', 'forward', 'bound');",
            kb = base.kb
        ))
        .execute(&base.pool)
        .await?;
        assert_eq!(base.refused(&[relation("mentions")]).await, "unknown_predicate");
        assert_eq!(base.refused(&[relation("owns")]).await, "predicate_not_eternal");
        assert_eq!(base.refused(&[relation("size")]).await, "predicate_not_a_relation");
        assert_eq!(base.refused(&[relation("defines")]).await, "predicate_phrase_bound");
        // a relation that declares a domain or a range takes only those classes and their subclasses
        let (spec, test_file, tests, validated_by) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        sqlx::raw_sql(&format!(
            "INSERT INTO entity_types (id, kb_id, key, label) VALUES
                 ('{spec}', '{kb}', 'spec', 'Spec'), ('{test_file}', '{kb}', 'test_file', 'TestFile');
             INSERT INTO entity_type_parents (child_id, parent_id) VALUES ('{test_file}', '{class}');
             INSERT INTO type_bindings (id, kb_id, kind_word, type_id, status) VALUES
                 ('{spec}', '{kb}', 'spec', '{spec}', 'bound'), ('{test_file}', '{kb}', 'testfile', '{test_file}', 'bound');
             INSERT INTO relation_types (id, kb_id, key, label, temporal) VALUES
                 ('{tests}', '{kb}', 'tests', 'tests', 'eternal'),
                 ('{validated_by}', '{kb}', 'validated_by', 'validated by', 'eternal');
             INSERT INTO relation_type_domains (relation_type_id, entity_type_id) VALUES ('{tests}', '{class}');
             INSERT INTO relation_type_ranges (relation_type_id, entity_type_id) VALUES ('{validated_by}', '{class}');",
            kb = base.kb,
            class = base.class
        ))
        .execute(&base.pool)
        .await?;
        let typed = |subject: &'static str, key: &'static str, object: &'static str| {
            let mut edge = relation(key);
            edge.subject.kind = subject.into();
            edge.object.kind = object.into();
            edge
        };
        assert_eq!(base.refused(&[typed("Spec", "tests", "SourceFile")]).await, "outside_domain");
        assert_eq!(base.refused(&[typed("SourceFile", "validated_by", "Spec")]).await, "outside_range");
        // one bad edge refuses the whole set, and a refused set leaves nothing behind
        assert_eq!(base.refused(&[ok.clone(), relation("owns")]).await, "predicate_not_eternal");
        assert_eq!(base.count("SELECT count(*) FROM entities WHERE kb_id = $1").await?, 0);
        assert_eq!(base.count("SELECT count(*) FROM facts WHERE kb_id = $1").await?, 0);
        // the phrase is unbound: the relation moves over
        sqlx::query("UPDATE phrase_bindings SET status = 'none', relation_type_id = NULL, direction = NULL WHERE id = $1")
            .bind(state)
            .execute(&base.pool)
            .await?;
        assert_eq!(base.write("set", "r", &[relation("defines")]).await?.result, Outcome::Created);
        // a subclass is inside the domain, and a relation that declares no range takes any class
        base.write("typed", "r", &[typed("TestFile", "tests", "Spec"), typed("Spec", "validated_by", "TestFile")])
            .await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn two_writers_of_one_set_queue() -> anyhow::Result<()> {
    in_base(|base| async move {
        let one = [
            covers("o/r:t.ts", "o/r:a.ts", Some([1, 2])),
            covers("o/r:t.ts", "o/r:b.ts", None),
        ];
        let two = [
            covers("o/r:t.ts", "o/r:a.ts", Some([5, 6])),
            covers("o/r:t.ts", "o/r:c.ts", None),
        ];
        for round in 0..8 {
            let (r1, r2) = (format!("one-{round}"), format!("two-{round}"));
            let (a, b) = tokio::join!(base.write("set", &r1, &one), base.write("set", &r2, &two));
            a?;
            b?;
            // Whoever came second owns the set whole: never a mix, never doubled rows
            let recorded: String = sqlx::query_scalar(
                "SELECT revision FROM edge_sets WHERE source_id = $1 AND set_key = 'set'",
            )
            .bind(base.source.id)
            .fetch_one(&base.pool)
            .await?;
            let (last, other) = if recorded == r1 {
                ("o/r:b.ts", "o/r:c.ts")
            } else {
                ("o/r:c.ts", "o/r:b.ts")
            };
            assert_eq!(base.members("set").await?, 2);
            assert_eq!(
                base.facts("o/r:t.ts", "o/r:a.ts").await?.len(),
                1,
                "one fact, never two, for the shared triple"
            );
            assert_eq!(base.facts("o/r:t.ts", last).await?.len(), 1);
            assert!(base.facts("o/r:t.ts", other).await?.is_empty());
            let dangling: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM edge_set_members m JOIN facts f ON f.id = m.fact_id
                  WHERE m.source_id = $1 AND f.invalidated_at IS NOT NULL",
            )
            .bind(base.source.id)
            .fetch_one(&base.pool)
            .await?;
            assert_eq!(dangling, 0, "no member row on a retracted fact");
        }
        // Two sets that bring the same new triple at once write one fact, and each holds it
        for round in 0..8 {
            let object = format!("o/r:shared-{round}.ts");
            let edge = [covers("o/r:t.ts", &object, None)];
            let (a, b) = tokio::join!(
                base.write("left", &object, &edge),
                base.write("right", &object, &edge)
            );
            assert_eq!(a?.facts_created + b?.facts_created, 1);
            assert_eq!(base.facts("o/r:t.ts", &object).await?.len(), 1);
        }
        // One set drops a fact while another takes it up: it stays, held by the one that took it
        for round in 0..8 {
            let object = format!("o/r:handover-{round}.ts");
            let edge = [covers("o/r:t.ts", &object, None)];
            base.write("giver", &object, &edge).await?;
            let filler = [covers("o/r:t.ts", "o/r:filler.ts", None)];
            let revision = format!("without-{round}");
            let (a, b) = tokio::join!(
                base.write("giver", &revision, &filler),
                base.write("taker", &object, &edge)
            );
            a?;
            b?;
            assert_eq!(
                base.facts("o/r:t.ts", &object).await?.len(),
                1,
                "round {round}"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_other_engines_leave_a_fact_a_set_holds() -> anyhow::Result<()> {
    in_base(|base| async move {
        // A row a statement made is never adopted: the set gets a fact of its own
        let (s, o) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::raw_sql(&format!(
            "INSERT INTO entities (id, kb_id, type_id, canonical_name) VALUES
                 ('{s}', '{kb}', '{class}', 'o/r:t.ts'), ('{o}', '{kb}', '{class}', 'o/r:made.ts');",
            kb = base.kb,
            class = base.class
        ))
        .execute(&base.pool)
        .await?;
        let statement = base.statement("o/r:t.ts").await?;
        let made = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_id, from_statement_id)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(made)
        .bind(base.kb)
        .bind(s)
        .bind(base.covers)
        .bind(o)
        .bind(statement)
        .execute(&base.pool)
        .await?;
        let written = base
            .write("set", "r1", &[covers("o/r:t.ts", "o/r:made.ts", None), covers("o/r:t.ts", "o/r:doc.ts", None)])
            .await?;
        assert_eq!((written.names_created, written.facts_created), (1, 2), "the existing names are found, the statement's row is not adopted");
        let both = base.facts("o/r:t.ts", "o/r:made.ts").await?;
        assert_eq!(both.len(), 2);
        let edge_fact = *both.iter().find(|id| **id != made).unwrap();

        // The recompute's retire step: a row a statement attached to since, with no source row left
        sqlx::query("UPDATE facts SET from_statement_id = $2 WHERE id = $1")
            .bind(edge_fact)
            .bind(statement)
            .execute(&base.pool)
            .await?;
        utopia_store::materialize::materialize(&base.pool, base.kb).await?;
        assert_eq!(
            base.facts("o/r:t.ts", "o/r:made.ts").await?,
            vec![edge_fact],
            "the statement's row with no source is retired; the set's row stays"
        );

        // Document deletion: extraction added a document's evidence to the edge fact
        let held = base.the_fact("o/r:t.ts", "o/r:doc.ts").await?;
        let document = base.evidence(held).await?;
        utopia_store::documents::delete(&base.pool, base.kb, document, None).await?;
        assert_eq!(base.the_fact("o/r:t.ts", "o/r:doc.ts").await?, held, "the set still asserts it");
        // ... and once the set lets go, the document's deletion is what retracted it: no live evidence is left,
        // but the evidence row is, so the retraction rule leaves the row to the document's own life cycle
        let control = Uuid::now_v7();
        sqlx::query("INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_id) VALUES ($1, $2, $3, $4, $5)")
            .bind(control)
            .bind(base.kb)
            .bind(o)
            .bind(base.covers)
            .bind(s)
            .execute(&base.pool)
            .await?;
        let control_document = base.evidence(control).await?;
        utopia_store::documents::delete(&base.pool, base.kb, control_document, None).await?;
        assert!(base.facts("o/r:made.ts", "o/r:t.ts").await?.is_empty(), "without a member row the deletion voids it, as before");

        // A person's interval correction would mint a new fact id
        let refused = utopia_store::temporal::correct_interval(
            &base.pool,
            held,
            utopia_store::graph::Validity::starting(None, None),
        )
        .await
        .expect_err("a correction of an edge fact is refused");
        assert_eq!(code(refused), "edge_fact");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_marked_recompute_leaves_a_fact_a_set_holds() -> anyhow::Result<()> {
    in_base(|base| async move {
        base.write("set", "r1", &[covers("o/r:t.ts", "o/r:doc.ts", None)]).await?;
        let statement = base.statement("o/r:t.ts").await?;
        let edge_fact = base.the_fact("o/r:t.ts", "o/r:doc.ts").await?;
        // The base has had its full run, so the next run reads marks
        utopia_store::materialize::materialize(&base.pool, base.kb).await?;

        // A statement attached to the edge fact, which is then voided and revived outside a recompute: the revival
        // marks the row, so the marked run reaches it with no source left
        sqlx::query("UPDATE facts SET from_statement_id = $2 WHERE id = $1")
            .bind(edge_fact)
            .bind(statement)
            .execute(&base.pool)
            .await?;
        sqlx::query("UPDATE facts SET invalidated_at = now() WHERE id = $1")
            .bind(edge_fact)
            .execute(&base.pool)
            .await?;
        sqlx::query("UPDATE facts SET invalidated_at = NULL WHERE id = $1")
            .bind(edge_fact)
            .execute(&base.pool)
            .await?;
        let marks: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM typed_recompute_marks WHERE kb_id = $1 AND kind = 't' AND id = $2",
        )
        .bind(base.kb)
        .bind(edge_fact)
        .fetch_one(&base.pool)
        .await?;
        assert_eq!(marks, 1, "the revival marks the row, so the run reaches it");

        utopia_store::materialize::try_materialize(&base.pool, base.kb).await?;
        assert_eq!(
            base.facts("o/r:t.ts", "o/r:doc.ts").await?,
            vec![edge_fact],
            "the marked run reaches the row with no statement source left, and leaves it to the set"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn deleting_the_source_retracts_its_sets_first() -> anyhow::Result<()> {
    in_base(|base| async move {
        base.write("one", "r", &[covers("o/r:t.ts", "o/r:a.ts", None), covers("o/r:t.ts", "o/r:doc.ts", None)]).await?;
        base.write("two", "r", &[covers("o/r:t.ts", "o/r:b.ts", Some([1, 9]))]).await?;
        let documented = base.the_fact("o/r:t.ts", "o/r:doc.ts").await?;
        base.evidence(documented).await?;
        utopia_store::sources::delete(&base.pool, base.source.id).await?;
        assert!(base.facts("o/r:t.ts", "o/r:a.ts").await?.is_empty());
        assert!(base.facts("o/r:t.ts", "o/r:b.ts").await?.is_empty());
        assert_eq!(base.the_fact("o/r:t.ts", "o/r:doc.ts").await?, documented, "evidence holds it");
        assert_eq!(base.count("SELECT count(*) FROM edge_set_members m JOIN facts f ON f.id = m.fact_id WHERE f.kb_id = $1").await?, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_edges_of_a_name_are_read_at_either_end() -> anyhow::Result<()> {
    in_base(|base| async move {
        let mut down = covers("o/r:a.test.ts", "o/r:add.ts", Some([12, 40]));
        down.subject_lines = Some([3, 8]);
        base.write(
            "test:a>add",
            "r",
            &[down, covers("o/r:a.test.ts", "o/r:add.ts", Some([50, 51]))],
        )
        .await?;
        base.write(
            "test:b>add",
            "r",
            &[covers("o/r:b.test.ts", "o/r:add.ts", None)],
        )
        .await?;
        base.write("test:add>x", "r", &[covers("o/r:add.ts", "o/r:x.ts", None)])
            .await?;
        base.write(
            "test:b>y",
            "r",
            &[covers("o/r:b.test.ts", "o/r:y.ts", None)],
        )
        .await?;

        let read = |name: &'static str, after, limit| {
            edge_sets::read_by_name(&base.pool, base.kb, base.source.id, name, after, limit)
        };
        let page = read("o/r:add.ts", None, 1000).await?;
        assert!(page.next.is_none());
        let seen: Vec<_> = page
            .edges
            .iter()
            .map(|e| {
                (
                    e.set.as_str(),
                    e.subject.name.as_str(),
                    e.predicate.as_str(),
                    e.object.name.as_str(),
                    e.subject_lines,
                    e.object_lines,
                )
            })
            .collect();
        assert_eq!(
            seen,
            vec![
                (
                    "test:a>add",
                    "o/r:a.test.ts",
                    "covers",
                    "o/r:add.ts",
                    None,
                    Some([50, 51])
                ),
                (
                    "test:a>add",
                    "o/r:a.test.ts",
                    "covers",
                    "o/r:add.ts",
                    Some([3, 8]),
                    Some([12, 40])
                ),
                (
                    "test:b>add",
                    "o/r:b.test.ts",
                    "covers",
                    "o/r:add.ts",
                    None,
                    None
                ),
                ("test:add>x", "o/r:add.ts", "covers", "o/r:x.ts", None, None),
            ],
            "every edge that touches the file, at either end, with its set and both ranges, in the order the rows were written"
        );
        assert_eq!(page.edges[0].object.kind.as_deref(), Some("source_file"));

        // pages
        let first = read("o/r:add.ts", None, 3).await?;
        assert_eq!(first.edges.len(), 3);
        let rest = read(
            "o/r:add.ts",
            first.next.as_deref().map(|n| n.parse().unwrap()),
            3,
        )
        .await?;
        assert_eq!((rest.edges.len(), rest.next), (1, None));
        assert_eq!(rest.edges[0].set, "test:add>x");

        // a name the base does not hold, and the edges of another source
        assert!(read("o/r:none.ts", None, 1000).await?.edges.is_empty());
        let other = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO sources (id, kb_id, kind, name) VALUES ($1, $2, 'statements', 'other')",
        )
        .bind(other)
        .bind(base.kb)
        .execute(&base.pool)
        .await?;
        assert!(
            edge_sets::read_by_name(&base.pool, base.kb, other, "o/r:add.ts", None, 1000)
                .await?
                .edges
                .is_empty()
        );
        // a retracted edge is not read
        edge_sets::delete(&base.pool, base.source.id, "test:b>add").await?;
        assert_eq!(read("o/r:add.ts", None, 1000).await?.edges.len(), 3);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_pushed_name_is_marked_an_identity_name() -> anyhow::Result<()> {
    in_base(|base| async move {
        base.write("set", "r", &[covers("o/r:t.ts", "o/r:a.ts", None)]).await?;
        let marked = "SELECT count(*) FROM identity_names m JOIN facts f ON f.id = m.fact_id WHERE f.kb_id = $1";
        assert_eq!(base.count(marked).await?, 2, "one name fact per pushed name");
        assert!(
            utopia_store::name_vectors::pending(&base.pool, base.kb, 10).await?.is_empty(),
            "an identity name waits for no vector"
        );
        // Found unmarked (a switch flipped and back), it is marked again; another name of the entity is not
        sqlx::query("DELETE FROM identity_names m USING facts f WHERE f.id = m.fact_id AND f.kb_id = $1")
            .bind(base.kb)
            .execute(&base.pool)
            .await?;
        let entity: Uuid = sqlx::query_scalar("SELECT id FROM entities WHERE kb_id = $1 AND canonical_name = 'o/r:a.ts'")
            .bind(base.kb)
            .fetch_one(&base.pool)
            .await?;
        utopia_store::names::record(&base.pool, base.kb, entity, "the adder", None, None).await?;
        base.write("set", "r", &[covers("o/r:t.ts", "o/r:a.ts", None)]).await?;
        assert_eq!(base.count(marked).await?, 2);
        let pending = utopia_store::name_vectors::pending(&base.pool, base.kb, 10).await?;
        assert_eq!(pending.iter().map(|p| p.2.as_str()).collect::<Vec<_>>(), ["the adder"]);
        // A source that turned identity names off marks nothing
        sqlx::query("DELETE FROM identity_names m USING facts f WHERE f.id = m.fact_id AND f.kb_id = $1")
            .bind(base.kb)
            .execute(&base.pool)
            .await?;
        sqlx::query("UPDATE sources SET config = $2 WHERE id = $1")
            .bind(base.source.id)
            .bind(json!({}))
            .execute(&base.pool)
            .await?;
        base.write("set", "r2", &[covers("o/r:t.ts", "o/r:a.ts", None)]).await?;
        assert_eq!(base.count(marked).await?, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_merge_of_two_subjects_keeps_both_sets_edges_to_the_same_object() -> anyhow::Result<()> {
    in_base(|base| async move {
        let mut from_x = covers("o/r:x.ts", "o/r:z.ts", Some([3, 4]));
        from_x.subject_lines = Some([1, 2]);
        let mut from_y = covers("o/r:y.ts", "o/r:z.ts", Some([7, 8]));
        from_y.subject_lines = Some([5, 6]);
        base.write("a", "r", &[from_x]).await?;
        base.write("b", "r", &[from_y]).await?;
        let entity = |name: &'static str| {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM entities WHERE kb_id = $1 AND canonical_name = $2",
            )
            .bind(base.kb)
            .bind(name)
            .fetch_one(&base.pool)
        };
        let (x, y) = (entity("o/r:x.ts").await?, entity("o/r:y.ts").await?);

        utopia_store::resolution::merge_entities(&base.pool, base.kb, y, x, None, "test").await?;

        let page =
            edge_sets::read_by_name(&base.pool, base.kb, base.source.id, "o/r:z.ts", None, 1000)
                .await?;
        let seen: Vec<_> = page
            .edges
            .iter()
            .map(|edge| {
                (
                    edge.set.as_str(),
                    edge.subject.id,
                    edge.subject_lines,
                    edge.object_lines,
                )
            })
            .collect();
        assert_eq!(
            seen,
            vec![
                ("a", x, Some([1, 2]), Some([3, 4])),
                ("b", x, Some([5, 6]), Some([7, 8])),
            ]
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_name_merged_into_another_entity_resolves_to_the_survivor_on_the_next_push(
) -> anyhow::Result<()> {
    in_base(|base| async move {
        let from_x = covers("o/r:x.ts", "o/r:z.ts", None);
        let from_y = covers("o/r:y.ts", "o/r:z.ts", None);
        base.write("a", "r1", &[from_x]).await?;
        base.write("b", "r1", std::slice::from_ref(&from_y)).await?;
        let entity = |name: &'static str| {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM entities WHERE kb_id = $1 AND canonical_name = $2",
            )
            .bind(base.kb)
            .bind(name)
            .fetch_one(&base.pool)
        };
        let (x, y) = (entity("o/r:x.ts").await?, entity("o/r:y.ts").await?);
        utopia_store::resolution::merge_entities(&base.pool, base.kb, y, x, None, "test").await?;

        base.write("b", "r2", &[from_y]).await?;

        let live_named_y = base
            .count(
                "SELECT count(*) FROM entities
                  WHERE kb_id = $1 AND merged_into IS NULL AND lower(canonical_name) = 'o/r:y.ts'",
            )
            .await?;
        let page =
            edge_sets::read_by_name(&base.pool, base.kb, base.source.id, "o/r:z.ts", None, 1000)
                .await?;
        let subject_of_b = page
            .edges
            .iter()
            .find(|edge| edge.set == "b")
            .map(|edge| edge.subject.id);
        assert_eq!((live_named_y, subject_of_b), (0, Some(x)));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn undoing_a_merge_gives_each_set_its_own_edge_back() -> anyhow::Result<()> {
    in_base(|base| async move {
        let mut from_x = covers("o/r:x.ts", "o/r:z.ts", Some([3, 4]));
        from_x.subject_lines = Some([1, 2]);
        let mut from_y = covers("o/r:y.ts", "o/r:z.ts", Some([7, 8]));
        from_y.subject_lines = Some([5, 6]);
        base.write("a", "r", &[from_x]).await?;
        base.write("b", "r", &[from_y]).await?;
        let entity = |name: &'static str| {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM entities WHERE kb_id = $1 AND canonical_name = $2",
            )
            .bind(base.kb)
            .bind(name)
            .fetch_one(&base.pool)
        };
        let (x, y) = (entity("o/r:x.ts").await?, entity("o/r:y.ts").await?);
        let merge =
            utopia_store::resolution::merge_entities(&base.pool, base.kb, y, x, None, "test")
                .await?;

        utopia_store::resolution::revert_merge(&base.pool, base.kb, merge).await?;

        let page =
            edge_sets::read_by_name(&base.pool, base.kb, base.source.id, "o/r:z.ts", None, 1000)
                .await?;
        let seen: Vec<_> = page
            .edges
            .iter()
            .map(|edge| {
                (
                    edge.set.as_str(),
                    edge.subject.id,
                    edge.subject_lines,
                    edge.object_lines,
                )
            })
            .collect();
        assert_eq!(
            seen,
            vec![
                ("a", x, Some([1, 2]), Some([3, 4])),
                ("b", y, Some([5, 6]), Some([7, 8])),
            ]
        );
        let held_facts: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT fact_id) FROM edge_set_members WHERE source_id = $1",
        )
        .bind(base.source.id)
        .fetch_one(&base.pool)
        .await?;
        assert_eq!(held_facts, 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_merge_that_makes_an_edge_a_self_loop_drops_it_from_its_set_and_undoing_gives_it_back(
) -> anyhow::Result<()> {
    in_base(|base| async move {
        base.write("a", "r", &[covers("o/r:x.ts", "o/r:y.ts", Some([3, 4]))])
            .await?;
        let fact = base.the_fact("o/r:x.ts", "o/r:y.ts").await?;
        let entity = |name: &'static str| {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM entities WHERE kb_id = $1 AND canonical_name = $2",
            )
            .bind(base.kb)
            .bind(name)
            .fetch_one(&base.pool)
        };
        let (x, y) = (entity("o/r:x.ts").await?, entity("o/r:y.ts").await?);
        let members_of_fact = || {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM edge_set_members WHERE fact_id = $1")
                .bind(fact)
                .fetch_one(&base.pool)
        };

        let merge =
            utopia_store::resolution::merge_entities(&base.pool, base.kb, y, x, None, "test")
                .await?;
        assert_eq!(members_of_fact().await?, 0, "after the merge");

        utopia_store::resolution::revert_merge(&base.pool, base.kb, merge).await?;
        assert_eq!(members_of_fact().await?, 1, "after the undo");
        Ok(())
    })
    .await
}

/// The measurement RC-055 names: one set of 2,000 edges whose names the base already holds.
#[tokio::test]
async fn a_set_of_two_thousand_edges_with_known_names_is_one_short_write() -> anyhow::Result<()> {
    in_base(|base| async move {
        let names: Vec<String> = (0..edge_sets::MAX_EDGES).map(|n| format!("o/r:src/file-{n}.ts")).collect();
        let ids: Vec<Uuid> = names.iter().map(|_| Uuid::now_v7()).collect();
        let test_file = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO entities (id, kb_id, type_id, canonical_name)
             SELECT * FROM unnest($1::uuid[], $2::uuid[], $3::uuid[], $4::text[])",
        )
        .bind([ids.clone(), vec![test_file]].concat())
        .bind(vec![base.kb; names.len() + 1])
        .bind(vec![base.class; names.len() + 1])
        .bind([names.clone(), vec!["o/r:big.test.ts".to_string()]].concat())
        .execute(&base.pool)
        .await?;
        let edges: Vec<Edge> = names
            .iter()
            .enumerate()
            .map(|(n, name)| covers("o/r:big.test.ts", name, Some([n as i32 + 1, n as i32 + 20])))
            .collect();

        let started = Instant::now();
        let first = base.write("big", "r1", &edges).await?;
        let first_took = started.elapsed();
        assert_eq!((first.result, first.edges, first.names_created, first.facts_created), (Outcome::Created, 2_000, 0, 2_000));

        let started = Instant::now();
        assert_eq!(base.write("big", "r1", &edges).await?.result, Outcome::Unchanged);
        let unchanged_took = started.elapsed();

        // every range moved by one line: the same facts, every member row replaced
        let moved: Vec<Edge> = names
            .iter()
            .enumerate()
            .map(|(n, name)| covers("o/r:big.test.ts", name, Some([n as i32 + 2, n as i32 + 21])))
            .collect();
        let started = Instant::now();
        let second = base.write("big", "r2", &moved).await?;
        let replace_took = started.elapsed();
        assert_eq!((second.result, second.facts_created, second.facts_retracted), (Outcome::Updated, 0, 0));

        println!(
            "RC-055 measurement, 2,000 edges, names known: first write {first_took:?}, unchanged {unchanged_took:?}, replace {replace_took:?}"
        );
        // A bound against a write that grew with the base, not a benchmark: a shared CI machine is slow
        assert!(first_took.as_secs() < 20 && replace_took.as_secs() < 20, "{first_took:?} {replace_took:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_reference_on_each_end_is_kept_read_back_and_tells_two_edges_on_one_line_apart(
) -> anyhow::Result<()> {
    in_base(|base| async move {
        // Two sentences on one line of a spec, each validated by the same test file: one triple, the same
        // lines, two edges told apart by the reference only
        let first = covers_ref("o/r:specs/a.md", "#s:fr1", "o/r:a.test.ts", "aaaa1111");
        let second = covers_ref("o/r:specs/a.md", "#s:fr2", "o/r:a.test.ts", "bbbb2222");
        let written = base
            .write("doc:specs/a.md", "r1", &[first.clone(), second, first])
            .await?;
        assert_eq!((written.edges, written.facts_created), (2, 1));
        assert_eq!(base.members("doc:specs/a.md").await?, 2);

        let page = edge_sets::read_by_name(
            &base.pool,
            base.kb,
            base.source.id,
            "o/r:a.test.ts",
            None,
            1000,
        )
        .await?;
        let mut seen: Vec<_> = page
            .edges
            .iter()
            .map(|e| (e.subject_ref.clone(), e.object_ref.clone(), e.subject_lines))
            .collect();
        seen.sort();
        assert_eq!(
            seen,
            vec![
                (Some("#s:fr1".into()), Some("aaaa1111".into()), Some([4, 4])),
                (Some("#s:fr2".into()), Some("bbbb2222".into()), Some([4, 4])),
            ]
        );

        // A set written without references reads them as absent
        base.write(
            "test:b>add",
            "r",
            &[covers("o/r:b.test.ts", "o/r:add.ts", None)],
        )
        .await?;
        let plain = edge_sets::read_by_name(
            &base.pool,
            base.kb,
            base.source.id,
            "o/r:b.test.ts",
            None,
            10,
        )
        .await?;
        assert_eq!(
            (
                plain.edges[0].subject_ref.clone(),
                plain.edges[0].object_ref.clone()
            ),
            (None, None)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_merge_and_its_undo_keep_each_edges_references() -> anyhow::Result<()> {
    in_base(|base| async move {
        base.write(
            "a",
            "r",
            &[covers_ref("o/r:x.ts", "x-ref", "o/r:z.ts", "z-from-x")],
        )
        .await?;
        base.write(
            "b",
            "r",
            &[covers_ref("o/r:y.ts", "y-ref", "o/r:z.ts", "z-from-y")],
        )
        .await?;
        let entity = |name: &'static str| {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM entities WHERE kb_id = $1 AND canonical_name = $2",
            )
            .bind(base.kb)
            .bind(name)
            .fetch_one(&base.pool)
        };
        let (x, y) = (entity("o/r:x.ts").await?, entity("o/r:y.ts").await?);
        let refs = || async {
            let page = edge_sets::read_by_name(
                &base.pool,
                base.kb,
                base.source.id,
                "o/r:z.ts",
                None,
                1000,
            )
            .await?;
            let mut seen: Vec<_> = page
                .edges
                .iter()
                .map(|e| (e.set.clone(), e.subject_ref.clone(), e.object_ref.clone()))
                .collect();
            seen.sort();
            anyhow::Ok(seen)
        };
        let expected = vec![
            (
                "a".to_string(),
                Some("x-ref".to_string()),
                Some("z-from-x".to_string()),
            ),
            (
                "b".to_string(),
                Some("y-ref".to_string()),
                Some("z-from-y".to_string()),
            ),
        ];

        let merge =
            utopia_store::resolution::merge_entities(&base.pool, base.kb, y, x, None, "test")
                .await?;
        let merged = refs().await?;
        utopia_store::resolution::revert_merge(&base.pool, base.kb, merge).await?;

        assert_eq!((merged, refs().await?), (expected.clone(), expected));
        Ok(())
    })
    .await
}

/// A signature of the phrase `covers` between two classes, as the aligner and an ontology import judge it.
fn covers_signature(subject: Uuid, object: Uuid) -> utopia_store::phrase_bindings::PhraseSignature {
    utopia_store::phrase_bindings::PhraseSignature {
        phrase: "covers".into(),
        subject_type_id: Some(subject),
        subject_type_key: None,
        object_type_id: Some(object),
        object_type_key: None,
        object_is_value: false,
        count: 1,
        examples: Vec::new(),
        quotes: Vec::new(),
        example_statement_ids: Vec::new(),
    }
}

/// `(status, relation, decided_by, reason)` of the signature's binding.
async fn binding_of(
    base: &Base,
    subject: Uuid,
    object: Uuid,
) -> anyhow::Result<(String, Option<Uuid>, String, Option<String>)> {
    Ok(sqlx::query_as(
        "SELECT status, relation_type_id, decided_by, votes->>'reason' FROM phrase_bindings
          WHERE kb_id = $1 AND phrase = 'covers' AND subject_type_id = $2 AND object_type_id = $3",
    )
    .bind(base.kb)
    .bind(subject)
    .bind(object)
    .fetch_one(&base.pool)
    .await?)
}

#[tokio::test]
async fn neither_the_ontology_nor_the_aligner_binds_a_phrase_to_a_relation_a_set_holds(
) -> anyhow::Result<()> {
    use utopia_store::phrase_bindings::{decide, Decision};
    in_base(|base| async move {
        // A second class: a signature between it and SourceFile is one the base has not judged yet, as a
        // widened domain in a new ontology version brings
        let spec = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO entity_types (id, kb_id, key, label) VALUES ($1, $2, 'spec', 'Spec')",
        )
        .bind(spec)
        .bind(base.kb)
        .execute(&base.pool)
        .await?;
        let bind = |decided_by: &'static str, subject: Uuid| {
            let sig = covers_signature(subject, base.class);
            let pool = base.pool.clone();
            let (kb, covers) = (base.kb, base.covers);
            async move {
                decide(
                    &pool,
                    kb,
                    &sig,
                    Decision {
                        relation_type_id: Some(covers),
                        direction: Some("forward"),
                        status: "bound",
                        votes: &json!({ "reason": "declared_relation" }),
                        decided_by,
                        basis: None,
                        marks: None,
                        marks_asked: false,
                    },
                )
                .await
            }
        };

        // Before any set holds `covers`, the ontology binds as it always did
        bind("ontology", base.class).await?;
        let before = binding_of(&base, base.class, base.class).await?;
        assert_eq!((before.0.as_str(), before.1), ("bound", Some(base.covers)));
        // A person takes the phrase off the relation, as the switch-over to edges does, and a set is written
        decide(
            &base.pool,
            base.kb,
            &covers_signature(base.class, base.class),
            Decision {
                relation_type_id: None,
                direction: None,
                status: "none",
                votes: &json!({}),
                decided_by: "person",
                basis: None,
                marks: None,
                marks_asked: false,
            },
        )
        .await?;
        base.write(
            "test:a>add",
            "r",
            &[covers("o/r:a.test.ts", "o/r:add.ts", None)],
        )
        .await?;

        // A new signature of the same phrase: the ontology and the aligner leave it unbound, with the reason
        bind("ontology", spec).await?;
        assert_eq!(
            binding_of(&base, spec, base.class).await?,
            (
                "none".to_string(),
                None,
                "ontology".to_string(),
                Some("relation_written_as_edges".to_string())
            )
        );
        bind("agent", spec).await?;
        assert_eq!(
            binding_of(&base, spec, base.class).await?.0,
            "none".to_string()
        );
        // The set still writes: no bound phrase points at `covers`
        base.write(
            "test:b>add",
            "r",
            &[covers("o/r:b.test.ts", "o/r:add.ts", None)],
        )
        .await?;

        // A person may still bind it on purpose; the relation rule then refuses the next write
        bind("person", spec).await?;
        assert_eq!(binding_of(&base, spec, base.class).await?.0, "bound");
        assert_eq!(
            base.refused(&[covers("o/r:c.test.ts", "o/r:add.ts", None)])
                .await,
            "predicate_phrase_bound"
        );
        Ok(())
    })
    .await
}

/// RC-063: a machine's binding and a relation's first set, at the same time, do not both win. The binding holds
/// the relation's lock until it commits; the first set waits for it, sees the bound phrase and is refused.
#[tokio::test]
async fn a_first_set_written_while_a_machine_binds_the_relation_waits_and_is_refused(
) -> anyhow::Result<()> {
    use utopia_store::phrase_bindings::{decide_on, Decision};
    in_base(|base| async move {
        let mut tx = base.pool.begin().await?;
        decide_on(
            &mut tx,
            base.kb,
            &covers_signature(base.class, base.class),
            Decision {
                relation_type_id: Some(base.covers),
                direction: Some("forward"),
                status: "bound",
                votes: &json!({ "reason": "declared_relation" }),
                decided_by: "ontology",
                basis: None,
                marks: None,
                marks_asked: false,
            },
        )
        .await?;
        let pool = base.pool.clone();
        let source = base.source.clone();
        let first = tokio::spawn(async move {
            edge_sets::write(
                &pool,
                &source,
                "test:a>add",
                "r",
                &[covers("o/r:a.test.ts", "o/r:add.ts", None)],
            )
            .await
        });
        // Wait until Postgres shows the set write waiting on an advisory lock: only then is the binding's lock
        // what decides, not a write that has not reached its check yet
        let waiting = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let n: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted",
                )
                .fetch_one(&base.pool)
                .await?;
                if n > 0 {
                    return anyhow::Ok(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        })
        .await;
        assert!(
            matches!(waiting, Ok(Ok(()))),
            "the set waits for the binding's lock"
        );
        tx.commit().await?;

        let refused = first.await?.expect_err("the set must be refused");
        assert_eq!(code(refused), "predicate_phrase_bound");
        assert_eq!(base.members("test:a>add").await?, 0);
        Ok(())
    })
    .await
}

/// RC-063: two writes of different sets of one relation do not wait for each other on the relation's lock.
#[tokio::test]
async fn writes_of_two_sets_of_one_relation_do_not_wait_for_each_other() -> anyhow::Result<()> {
    in_base(|base| async move {
        let mut first = base.pool.begin().await?;
        sqlx::query(
            "SELECT pg_advisory_xact_lock_shared(hashtext('edge-relation:' || $1::text), hashtext($2::text))",
        )
        .bind(base.kb)
        .bind(base.covers)
        .execute(&mut *first)
        .await?;
        // A set write while another holds the relation's lock shared finishes at once
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            base.write("test:b>add", "r", &[covers("o/r:b.test.ts", "o/r:add.ts", None)]),
        )
        .await
        .expect("a second set write does not wait for the first")?;
        first.rollback().await?;
        Ok(())
    })
    .await
}
