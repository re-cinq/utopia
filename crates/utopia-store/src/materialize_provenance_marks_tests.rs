//! RC-045: after a base's one full walk, the provenance copy reads only the typed rows that follow
//! statements marked since the last copy, and a mark it did not read stays for the next copy.
use super::{copy_provenance, copy_provenance_between, copy_step, materialize};
use sqlx::PgPool;
use uuid::Uuid;

/// A base with a bound phrase, one document with three chunks (only the first carries evidence),
/// and one open statement "<person> is based in Port Ellen" per person, materialized: every
/// statement has a typed row that holds its evidence, and the base has had its full walk.
struct Base {
    org: Uuid,
    kb: Uuid,
    doc: Uuid,
    chunks: [Uuid; 3],
    /// (statement, its typed row), in the order of the persons
    pairs: Vec<(Uuid, Uuid)>,
}

async fn seed(pool: &PgPool, name: &str, persons: usize) -> anyhow::Result<Base> {
    let [org, ws, kb, person, town, based_in, binding, doc, port] =
        std::array::from_fn(|_| Uuid::now_v7());
    let chunks: [Uuid; 3] = std::array::from_fn(|_| Uuid::now_v7());
    let [c0, c1, c2] = chunks;
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','{name}');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','{name}');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','{name}');
         INSERT INTO entity_types(id,kb_id,key,label,color,shape) VALUES
              ('{person}','{kb}','person','person','#7fd0ff','circle'),
              ('{town}','{kb}','town','town','#7fd0ff','circle');
         INSERT INTO relation_types(id,kb_id,key,label,temporal)
              VALUES ('{based_in}','{kb}','based_in','based in','state');
         INSERT INTO entities(id,kb_id,type_id,canonical_name)
              VALUES ('{port}','{kb}','{town}','Port Ellen');
         INSERT INTO phrase_bindings
              (id,kb_id,phrase,subject_type_id,object_type_id,object_is_value,
               relation_type_id,direction,status)
              VALUES ('{binding}','{kb}','is based in','{person}','{town}',false,
                      '{based_in}','forward','bound');
         INSERT INTO documents(id,kb_id,filename,sha256) VALUES ('{doc}','{kb}','a.md','{name}');
         INSERT INTO chunks(id,kb_id,document_id,seq,text) VALUES
              ('{c0}','{kb}','{doc}',0,'v1'), ('{c1}','{kb}','{doc}',1,'v2'),
              ('{c2}','{kb}','{doc}',2,'v3');
         INSERT INTO entities(id,kb_id,type_id,canonical_name)
              SELECT gen_random_uuid(), '{kb}', '{person}', 'person ' || g
                FROM generate_series(1, {persons}) g;
         INSERT INTO facts(id,kb_id,subject_id,object_id,layer,phrase,confidence)
              SELECT gen_random_uuid(), '{kb}', e.id, '{port}', 'open', 'is based in', 0.9
                FROM entities e WHERE e.kb_id = '{kb}' AND e.type_id = '{person}';
         INSERT INTO fact_evidence(fact_id,chunk_id,document_id,quote)
              SELECT f.id, '{c0}', '{doc}', 'q' FROM facts f WHERE f.kb_id = '{kb}';"
    ))
    .execute(pool)
    .await?;
    materialize(pool, kb).await?;
    let pairs: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT src.statement_id, src.fact_id
           FROM typed_fact_sources src JOIN facts s ON s.id = src.statement_id
           JOIN entities e ON e.id = s.subject_id
          WHERE s.kb_id = $1 ORDER BY e.canonical_name",
    )
    .bind(kb)
    .fetch_all(pool)
    .await?;
    assert_eq!(pairs.len(), persons, "one typed row per statement");
    Ok(Base {
        org,
        kb,
        doc,
        chunks,
        pairs,
    })
}

async fn drop_base(pool: &PgPool, base: &Base) -> anyhow::Result<()> {
    sqlx::raw_sql(&format!(
        "DELETE FROM jobs WHERE payload->>'kb_id' = '{kb}';
         DELETE FROM knowledge_bases WHERE id = '{kb}';
         DELETE FROM organizations WHERE id = '{org}';",
        kb = base.kb,
        org = base.org
    ))
    .execute(pool)
    .await?;
    Ok(())
}

/// The chunks a fact's evidence rows point at, sorted.
async fn evidence_chunks(pool: &PgPool, fact: Uuid) -> anyhow::Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT chunk_id FROM fact_evidence WHERE fact_id = $1 ORDER BY chunk_id",
    )
    .bind(fact)
    .fetch_all(pool)
    .await?)
}

fn sorted(mut v: Vec<Uuid>) -> Vec<Uuid> {
    v.sort();
    v
}

async fn add_evidence<'e, E: sqlx::PgExecutor<'e>>(
    executor: E,
    base: &Base,
    statement: Uuid,
    chunk: Uuid,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO fact_evidence(fact_id,chunk_id,document_id,quote) VALUES ($1,$2,$3,'q')",
    )
    .bind(statement)
    .bind(chunk)
    .bind(base.doc)
    .execute(executor)
    .await?;
    Ok(())
}

/// A typed row whose statement gained an evidence row, or a role word, after the base's last
/// complete copy gets it from the next copy. Nothing walks the base any more, so this holds only
/// because the statement was marked.
#[tokio::test]
async fn a_row_whose_statement_gained_evidence_or_a_role_word_gets_it_from_the_copy(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-gain", 2).await?;
    let run = async {
        let [c0, c1, _] = base.chunks;
        let [(says_a, typed_a), (says_b, typed_b)] = [base.pairs[0], base.pairs[1]];
        add_evidence(&pool, &base, says_a, c1).await?;
        sqlx::query(
            "INSERT INTO statement_qualifiers(fact_id,role,value,chunk_id) VALUES ($1,'lines','\"3-4\"',$2)",
        )
        .bind(says_b)
        .bind(c1)
        .execute(&pool)
        .await?;

        assert_eq!(copy_provenance(&pool, base.kb, 2_000).await?, Some(2));
        assert_eq!(evidence_chunks(&pool, typed_a).await?, sorted(vec![c0, c1]));
        let roles: Vec<Uuid> =
            sqlx::query_scalar("SELECT chunk_id FROM statement_qualifiers WHERE fact_id = $1")
                .bind(typed_b)
                .fetch_all(&pool)
                .await?;
        assert_eq!(roles, vec![c1]);
        assert_eq!(evidence_chunks(&pool, typed_b).await?, vec![c0]);
        anyhow::Ok(())
    }
    .await;
    drop_base(&pool, &base).await?;
    run
}

/// Rows of `facts` this transaction has read so far.
async fn facts_read(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(seq_tup_read, 0) + COALESCE(idx_tup_fetch, 0)
           FROM pg_stat_xact_user_tables WHERE relname = 'facts'",
    )
    .fetch_one(&mut **tx)
    .await?)
}

/// A batch of the copy reads the typed row that follows the marked statement and none of the
/// base's other typed rows. Counted by this transaction's own table statistics
/// (`pg_stat_xact_user_tables`), with the plan pinned to key lookups, so neither writers beside the
/// test nor the size of the shared table count.
#[tokio::test]
async fn an_untouched_typed_row_is_not_read_by_the_copy() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    const UNTOUCHED: usize = 60;
    let base = seed(&pool, "provenance-marks-reads", UNTOUCHED + 1).await?;
    let run = async {
        let [c0, c1, _] = base.chunks;
        let (says, typed) = base.pairs[0];
        add_evidence(&pool, &base, says, c1).await?;

        let mut tx = pool.begin().await?;
        // The plan a large base gets: one key lookup per named row. On the small shared test
        // database the planner would rather hash-join the whole of `facts`, which says nothing
        // about which rows the copy chose
        sqlx::raw_sql(
            "SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off;
             SET LOCAL enable_hashjoin = off; SET LOCAL enable_mergejoin = off;",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('typed_materialize'), hashtext($1))")
            .bind(base.kb.to_string())
            .execute(&mut *tx)
            .await?;
        let before = facts_read(&mut tx).await?;
        let copied = copy_step(&mut tx, base.kb, 2_000, || async { Ok(()) }).await?;
        let read = facts_read(&mut tx).await? - before;
        tx.commit().await?;

        assert_eq!(copied, Some(1));
        assert_eq!(evidence_chunks(&pool, typed).await?, sorted(vec![c0, c1]));
        // The followed row checked to be live, its foreign-key and same-base checks and the mark
        // its new evidence row writes: a handful of reads whatever the size of the base. A walk
        // would read every one of the base's typed rows
        assert!(
            read < 10,
            "the batch read {read} rows of facts, the base has {UNTOUCHED} untouched typed rows"
        );
        anyhow::Ok(())
    }
    .await;
    drop_base(&pool, &base).await?;
    run
}

/// A mark written while a batch runs is not lost. The batch below reads statement B's mark
/// (seq b); statement A's mark (seq a < b) was written before it, by a transaction that commits
/// only after the batch copied, so neither the mark nor A's new evidence was visible to it. The
/// batch deletes exactly the marks it read, so A's mark stays and the next copy brings the
/// evidence.
#[tokio::test]
async fn a_mark_written_while_a_batch_runs_is_not_lost() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-race", 2).await?;
    let run = async {
        let [c0, c1, _] = base.chunks;
        let [(says_a, typed_a), (says_b, typed_b)] = [base.pairs[0], base.pairs[1]];
        // A's evidence and mark, not committed yet: its mark takes the lower sequence value
        let mut late = pool.begin().await?;
        add_evidence(&mut *late, &base, says_a, c1).await?;
        // B's evidence and mark, committed
        add_evidence(&pool, &base, says_b, c1).await?;

        let mut tx = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('typed_materialize'), hashtext($1))")
            .bind(base.kb.to_string())
            .execute(&mut *tx)
            .await?;
        // A's transaction commits after the batch copied and before it deletes its marks
        let copied = copy_step(&mut tx, base.kb, 2_000, || async move {
            late.commit().await?;
            Ok(())
        })
        .await?;
        tx.commit().await?;
        assert_eq!(copied, Some(1));
        assert_eq!(evidence_chunks(&pool, typed_b).await?, sorted(vec![c0, c1]));
        assert_eq!(evidence_chunks(&pool, typed_a).await?, vec![c0]);

        let left: Vec<Uuid> =
            sqlx::query_scalar("SELECT statement_id FROM provenance_marks WHERE kb_id = $1")
                .bind(base.kb)
                .fetch_all(&pool)
                .await?;
        assert!(left.contains(&says_a), "A's mark is left for the next copy");
        copy_provenance(&pool, base.kb, 2_000).await?;
        assert_eq!(evidence_chunks(&pool, typed_a).await?, sorted(vec![c0, c1]));
        anyhow::Ok(())
    }
    .await;
    drop_base(&pool, &base).await?;
    run
}

/// Rollout: marks exist only from migration 9026 on, so a base that has not finished a full walk
/// since then walks every typed row once, and gets the evidence its rows lacked from before. A walk
/// stopped by a busy base goes on from the last row a committed batch covered, not from the start.
#[tokio::test]
async fn a_base_without_a_finished_walk_walks_once_and_goes_on_where_it_stopped(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-walk", 3).await?;
    let run = async {
        let [c0, _, _] = base.chunks;
        let mut typed: Vec<Uuid> = base.pairs.iter().map(|(_, t)| *t).collect();
        typed.sort();
        // The base as it was before the deploy: no walk, no mark, and typed rows without the
        // evidence their statements hold
        sqlx::raw_sql(&format!(
            "DELETE FROM typed_provenance_walks WHERE kb_id = '{kb}';
             DELETE FROM fact_evidence WHERE fact_id IN ('{}', '{}', '{}');
             DELETE FROM provenance_marks WHERE kb_id = '{kb}';",
            typed[0],
            typed[1],
            typed[2],
            kb = base.kb
        ))
        .execute(&pool)
        .await?;

        // After its first batch, another run takes the base: the walk stops
        let holder: std::sync::Arc<tokio::sync::Mutex<Option<sqlx::Transaction<'static, sqlx::Postgres>>>> =
            Default::default();
        let stopped = copy_provenance_between(&pool, base.kb, 1, || {
            let (pool, holder, kb) = (pool.clone(), holder.clone(), base.kb);
            async move {
                let mut guard = holder.lock().await;
                if guard.is_none() {
                    let mut other = pool.begin().await?;
                    sqlx::query(
                        "SELECT pg_advisory_xact_lock(hashtext('typed_materialize'), hashtext($1))",
                    )
                    .bind(kb.to_string())
                    .execute(&mut *other)
                    .await?;
                    *guard = Some(other);
                }
                Ok(())
            }
        })
        .await?;
        assert_eq!(stopped, None);
        if let Some(other) = holder.lock().await.take() {
            other.rollback().await?;
        }
        let walk: (Uuid, bool) = sqlx::query_as(
            "SELECT walked_to, completed_at IS NOT NULL FROM typed_provenance_walks WHERE kb_id = $1",
        )
        .bind(base.kb)
        .fetch_one(&pool)
        .await?;
        assert_eq!(walk, (typed[0], false), "the walk stopped after the first row");
        assert_eq!(evidence_chunks(&pool, typed[0]).await?, vec![c0]);

        // The first row loses its copy again. The walk goes on after it, so it stays without; a
        // walk started over would give it back
        sqlx::query("DELETE FROM fact_evidence WHERE fact_id = $1")
            .bind(typed[0])
            .execute(&pool)
            .await?;
        assert_eq!(copy_provenance(&pool, base.kb, 1).await?, Some(2));
        assert_eq!(evidence_chunks(&pool, typed[0]).await?, Vec::<Uuid>::new());
        assert_eq!(evidence_chunks(&pool, typed[1]).await?, vec![c0]);
        assert_eq!(evidence_chunks(&pool, typed[2]).await?, vec![c0]);
        let finished: bool = sqlx::query_scalar(
            "SELECT completed_at IS NOT NULL FROM typed_provenance_walks WHERE kb_id = $1",
        )
        .bind(base.kb)
        .fetch_one(&pool)
        .await?;
        assert!(finished);
        anyhow::Ok(())
    }
    .await;
    drop_base(&pool, &base).await?;
    run
}
