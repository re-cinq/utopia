//! RC-045: after a base's one full walk, the provenance copy reads only the typed rows that follow
//! statements marked since the last copy, and a mark it did not read stays for the next copy.
use super::{
    continuation_needed, copy_provenance, copy_provenance_between, copy_provenance_job,
    copy_provenance_within, copy_rest, copy_step, enqueue_provenance_copy, is_provenance_only,
    job_follow_up, materialize, try_materialize, CopyEnd, CopyFollowUp, CopyRun, JobRun,
    ProvenanceCopy,
};
use sqlx::PgPool;
use uuid::Uuid;

/// A base with a bound phrase, one document with three chunks (only the first carries evidence),
/// and one open statement "<person> is based in Port Ellen" per person, materialized: every
/// statement has a typed row that holds its evidence, and the base has had its full walk.
#[derive(Clone)]
pub(super) struct Base {
    pub(super) org: Uuid,
    pub(super) ws: Uuid,
    pub(super) kb: Uuid,
    pub(super) doc: Uuid,
    pub(super) chunks: [Uuid; 3],
    /// (statement, its typed row), in the order of the persons
    pub(super) pairs: Vec<(Uuid, Uuid)>,
}

pub(super) async fn seed(pool: &PgPool, name: &str, persons: usize) -> anyhow::Result<Base> {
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
        ws,
        kb,
        doc,
        chunks,
        pairs,
    })
}

pub(super) async fn drop_base(pool: &PgPool, base: &Base) -> anyhow::Result<()> {
    sqlx::raw_sql(&format!(
        "DELETE FROM jobs WHERE payload->>'kb_id' = '{kb}';
         DELETE FROM knowledge_bases WHERE id = '{kb}';
         DELETE FROM provenance_marks WHERE kb_id = '{kb}';
         DELETE FROM typed_provenance_walks WHERE kb_id = '{kb}';
         DELETE FROM organizations WHERE id = '{org}';",
        kb = base.kb,
        org = base.org
    ))
    .execute(pool)
    .await?;
    Ok(())
}

/// The chunks a fact's evidence rows point at, sorted.
pub(super) async fn evidence_chunks(pool: &PgPool, fact: Uuid) -> anyhow::Result<Vec<Uuid>> {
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

pub(super) async fn add_evidence<'e, E: sqlx::PgExecutor<'e>>(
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
        // A fresh database has no statistics on these tables yet; without any, the planner joined
        // the one followed row by reading all of `facts`
        sqlx::query("ANALYZE facts, typed_fact_sources, implied_fact_sources, fact_evidence")
            .execute(&pool)
            .await?;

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
        let copied = copy_step(&mut tx, base.kb, 2_000, &mut 0, || async { Ok(()) }).await?;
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
        let copied = copy_step(&mut tx, base.kb, 2_000, &mut 0, || async move {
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
/// The walk leaves the marks written before it for the copy after it; its first batch does not
/// delete the base's backlog under the base's lock.
#[tokio::test]
async fn a_base_without_a_finished_walk_walks_once_and_goes_on_where_it_stopped(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-walk", 3).await?;
    let run = async {
        let [c0, c1, _] = base.chunks;
        let mut typed: Vec<Uuid> = base.pairs.iter().map(|(_, t)| *t).collect();
        typed.sort();
        let says_second = base.pairs.iter().find(|(_, t)| *t == typed[1]).unwrap().0;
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
        // A mark written before the walk starts
        add_evidence(&pool, &base, says_second, c1).await?;

        // After its first batch, another run takes the base: the walk stops
        let holder: std::sync::Arc<tokio::sync::Mutex<Option<sqlx::Transaction<'static, sqlx::Postgres>>>> =
            Default::default();
        let stopped = copy_provenance_between(&pool, base.kb, 1, || {
            let (pool, holder, kb) = (pool.clone(), holder.clone(), base.kb);
            async move {
                let mut guard = holder.lock().await;
                if guard.is_none() {
                    let kept: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM provenance_marks
                                         WHERE kb_id = $1 AND statement_id = $2)",
                    )
                    .bind(kb)
                    .bind(says_second)
                    .fetch_one(&pool)
                    .await?;
                    assert!(kept, "the walk's first batch left the mark written before it");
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
        assert_eq!(copy_provenance(&pool, base.kb, 1).await?, Some(3));
        assert_eq!(evidence_chunks(&pool, typed[0]).await?, Vec::<Uuid>::new());
        assert_eq!(evidence_chunks(&pool, typed[1]).await?, sorted(vec![c0, c1]));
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

/// A typed row that a copy passed over while it was void (its document deleted after the
/// recompute) gets the evidence its statement gained once it comes back to life: a document
/// restore or a merge retraction sets `invalidated_at` back to NULL, and that marks the row's
/// sources.
#[tokio::test]
async fn a_row_that_comes_back_to_life_gets_what_its_statement_gained_meanwhile(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-revive", 1).await?;
    let run = async {
        let [c0, c1, _] = base.chunks;
        let (says, typed) = base.pairs[0];
        add_evidence(&pool, &base, says, c1).await?;
        sqlx::query("UPDATE facts SET invalidated_at = now() WHERE id = $1")
            .bind(typed)
            .execute(&pool)
            .await?;
        // The copy passes the void row over and consumes the statement's mark
        copy_provenance(&pool, base.kb, 2_000).await?;
        assert_eq!(evidence_chunks(&pool, typed).await?, vec![c0]);

        // The same statement as `documents::restore` and the merge retraction run
        sqlx::query("UPDATE facts SET invalidated_at = NULL WHERE id = ANY($1)")
            .bind(vec![typed])
            .execute(&pool)
            .await?;
        copy_provenance(&pool, base.kb, 2_000).await?;
        assert_eq!(evidence_chunks(&pool, typed).await?, sorted(vec![c0, c1]));
        anyhow::Ok(())
    }
    .await;
    drop_base(&pool, &base).await?;
    run
}

/// Deleting a base while a writer adds evidence to one of its facts does not deadlock. The writer
/// already holds its fact, chunk and document (as the foreign keys of its insert lock them) when
/// the delete locks the base row and its cascade waits for the writer; the writer's insert then
/// writes a mark, which must not wait for the base row.
#[tokio::test]
async fn deleting_a_base_while_evidence_is_added_does_not_deadlock() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-delete", 1).await?;
    let run = async {
        let [_, c1, _] = base.chunks;
        let (says, _) = base.pairs[0];
        let mut writer = pool.begin().await?;
        sqlx::raw_sql(&format!(
            "SELECT 1 FROM facts WHERE id = '{says}' FOR KEY SHARE;
             SELECT 1 FROM chunks WHERE id = '{c1}' FOR KEY SHARE;
             SELECT 1 FROM documents WHERE id = '{doc}' FOR KEY SHARE;",
            doc = base.doc
        ))
        .execute(&mut *writer)
        .await?;

        let delete = tokio::spawn({
            let (pool, kb) = (pool.clone(), base.kb);
            async move { crate::kbs::delete(&pool, kb).await }
        });
        // Wait until the delete holds the base row and waits for the writer
        let mut waiting = false;
        for _ in 0..100 {
            waiting = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                                 WHERE query LIKE 'DELETE FROM knowledge_bases%'
                                   AND wait_event_type = 'Lock')",
            )
            .fetch_one(&pool)
            .await?;
            if waiting {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(waiting, "the delete waits for the writer");

        let written = add_evidence(&mut *writer, &base, says, c1).await;
        let committed = match written {
            Ok(()) => writer.commit().await.map_err(anyhow::Error::from),
            Err(e) => {
                writer.rollback().await.ok();
                Err(e)
            }
        };
        let deleted = delete.await?;
        assert!(committed.is_ok(), "the writer: {committed:?}");
        assert!(deleted.is_ok(), "the delete: {deleted:?}");
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM provenance_marks WHERE kb_id = $1)
                  + (SELECT count(*) FROM typed_provenance_walks WHERE kb_id = $1)",
        )
        .bind(base.kb)
        .fetch_one(&pool)
        .await?;
        assert_eq!(left, 0, "the base's marks and walk went with it");
        anyhow::Ok(())
    }
    .await;
    drop_base(&pool, &base).await?;
    run
}

/// A batch holds at most `batch` typed rows, also when one statement has more followers than that:
/// its mark is worked off over several transactions and deleted only once every follower was
/// copied.
#[tokio::test]
async fn a_statement_with_more_rows_than_a_batch_is_copied_over_several_batches(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-bounded", 1).await?;
    let run = async {
        let [_, c1, _] = base.chunks;
        let (says, _) = base.pairs[0];
        // Four more typed rows follow the same statement
        sqlx::raw_sql(&format!(
            "WITH town AS (SELECT type_id FROM entities WHERE kb_id = '{kb}' AND canonical_name = 'Port Ellen'),
                  places AS (
                      INSERT INTO entities(id,kb_id,type_id,canonical_name)
                      SELECT gen_random_uuid(), '{kb}', town.type_id, 'place ' || g
                        FROM town, generate_series(1, 4) g
                      RETURNING id),
                  added AS (
                      INSERT INTO facts(id,kb_id,subject_id,object_id,predicate_id,layer)
                      SELECT gen_random_uuid(), '{kb}', s.subject_id, p.id, r.id, 'typed'
                        FROM places p, facts s, relation_types r
                       WHERE s.id = '{says}' AND r.kb_id = '{kb}' AND r.key = 'based_in'
                      RETURNING id)
             INSERT INTO typed_fact_sources(fact_id, statement_id) SELECT id, '{says}' FROM added;",
            kb = base.kb
        ))
        .execute(&pool)
        .await?;
        copy_provenance(&pool, base.kb, 2_000).await?;
        let followers: Vec<Uuid> =
            sqlx::query_scalar("SELECT fact_id FROM typed_fact_sources WHERE statement_id = $1")
                .bind(says)
                .fetch_all(&pool)
                .await?;
        assert_eq!(followers.len(), 5);

        add_evidence(&pool, &base, says, c1).await?;
        // After each committed batch: how many followers hold the new evidence, and whether the
        // statement's mark is still there
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(i64, bool)>::new()));
        copy_provenance_between(&pool, base.kb, 2, || {
            let (pool, seen, followers, kb) =
                (pool.clone(), seen.clone(), followers.clone(), base.kb);
            async move {
                let (copied, marked): (i64, bool) = sqlx::query_as(
                    "SELECT (SELECT count(*) FROM fact_evidence
                              WHERE fact_id = ANY($1) AND chunk_id = $2),
                            EXISTS (SELECT 1 FROM provenance_marks
                                     WHERE kb_id = $3 AND statement_id = $4)",
                )
                .bind(&followers)
                .bind(c1)
                .bind(kb)
                .bind(says)
                .fetch_one(&pool)
                .await?;
                seen.lock().unwrap().push((copied, marked));
                Ok(())
            }
        })
        .await?;
        let seen = seen.lock().unwrap().clone();
        let mut before = 0;
        for &(copied, marked) in &seen {
            assert!(copied - before <= 2, "one batch copied {} rows: {seen:?}", copied - before);
            assert_eq!(marked, copied < 5, "the mark stays until every row is copied: {seen:?}");
            before = copied;
        }
        assert_eq!(before, 5);
        anyhow::Ok(())
    }
    .await;
    drop_base(&pool, &base).await?;
    run
}

/// Rows of the provenance marks and walk of a base.
async fn provenance_rows(pool: &PgPool, kb: Uuid) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM provenance_marks WHERE kb_id = $1)
              + (SELECT count(*) FROM typed_provenance_walks WHERE kb_id = $1)",
    )
    .bind(kb)
    .fetch_one(pool)
    .await?)
}

/// A base that goes with its workspace's cascade, not through `kbs::delete`, leaves no mark and
/// no walk behind: the trigger on `knowledge_bases` deletes them for every deleted base.
#[tokio::test]
async fn a_base_deleted_with_its_workspace_leaves_no_marks_or_walk() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-workspace", 1).await?;
    let run = async {
        let [_, c1, _] = base.chunks;
        let (says, _) = base.pairs[0];
        add_evidence(&pool, &base, says, c1).await?;
        assert!(
            provenance_rows(&pool, base.kb).await? >= 2,
            "a mark and a walk"
        );

        crate::workspaces::delete(&pool, base.ws).await?;
        assert_eq!(provenance_rows(&pool, base.kb).await?, 0);
        anyhow::Ok(())
    }
    .await;
    drop_base(&pool, &base).await?;
    run
}

/// A copy for a base that was deleted (between two batches, or before a queued job started) writes
/// no walk for it and copies nothing.
#[tokio::test]
async fn a_copy_for_a_deleted_base_writes_no_walk() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-gone", 1).await?;
    let run = async {
        crate::kbs::delete(&pool, base.kb).await?;
        assert_eq!(copy_provenance(&pool, base.kb, 2_000).await?, Some(0));
        assert_eq!(provenance_rows(&pool, base.kb).await?, 0);
        anyhow::Ok(())
    }
    .await;
    drop_base(&pool, &base).await?;
    run
}

/// Adds a typed row (for a new place) that follows `says` by a link only, in one transaction: a
/// `typed_fact_sources` link, or with `implied` an `implied_fact_sources` link through a rule. No
/// evidence or role word is added anywhere, so only the link can mark the statement.
pub(super) async fn link_a_new_row(
    pool: &PgPool,
    base: &Base,
    says: Uuid,
    implied: bool,
) -> anyhow::Result<Uuid> {
    let [place, row, rule] = std::array::from_fn(|_| Uuid::now_v7());
    let link = if implied {
        format!(
            "INSERT INTO implication_rules
                  (id,kb_id,trigger,phrase,subject_type_id,object_type_id,object_is_value,
                   conclude_property_id,status,decided_by)
             SELECT '{rule}', '{kb}', 'phrase', 'is based in', p.id, t.id, false, r.id,
                    'approved', 'person'
               FROM entity_types p, entity_types t, relation_types r
              WHERE p.kb_id = '{kb}' AND p.key = 'person' AND t.kb_id = '{kb}' AND t.key = 'town'
                AND r.kb_id = '{kb}' AND r.key = 'based_in';
             INSERT INTO implied_fact_sources(fact_id,rule_id,statement_id)
                  VALUES ('{row}','{rule}','{says}');",
            kb = base.kb
        )
    } else {
        format!("INSERT INTO typed_fact_sources(fact_id,statement_id) VALUES ('{row}','{says}');")
    };
    sqlx::raw_sql(&format!(
        "BEGIN;
         INSERT INTO entities(id,kb_id,type_id,canonical_name)
              SELECT '{place}', '{kb}', type_id, 'new place' FROM entities
               WHERE kb_id = '{kb}' AND canonical_name = 'Port Ellen';
         INSERT INTO facts(id,kb_id,subject_id,object_id,predicate_id,layer,implied)
              SELECT '{row}', '{kb}', s.subject_id, '{place}', r.id, 'typed', {implied}
                FROM facts s, relation_types r
               WHERE s.id = '{says}' AND r.kb_id = '{kb}' AND r.key = 'based_in';
         {link}
         COMMIT;",
        kb = base.kb
    ))
    .execute(pool)
    .await?;
    Ok(row)
}

/// A typed row linked to a statement after the base's walk finished gets the evidence the
/// statement already had: the new `typed_fact_sources` link alone marks the statement.
#[tokio::test]
async fn a_typed_row_linked_after_the_walk_gets_its_statements_evidence() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-typed-link", 1).await?;
    let run = async {
        let [c0, _, _] = base.chunks;
        let (says, _) = base.pairs[0];
        link_after_the_walk_copies(&pool, &base, says, false, c0).await
    }
    .await;
    drop_base(&pool, &base).await?;
    run
}

/// The same for a row a rule implied: the new `implied_fact_sources` link alone marks the
/// statement.
#[tokio::test]
async fn an_implied_row_linked_after_the_walk_gets_its_statements_evidence() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-implied-link", 1).await?;
    let run = async {
        let [c0, _, _] = base.chunks;
        let (says, _) = base.pairs[0];
        link_after_the_walk_copies(&pool, &base, says, true, c0).await
    }
    .await;
    drop_base(&pool, &base).await?;
    run
}

/// Finishes the base's walk, links a new row to `says` (which has evidence on `chunk`) and checks
/// that the next copy gives the row that evidence.
async fn link_after_the_walk_copies(
    pool: &PgPool,
    base: &Base,
    says: Uuid,
    implied: bool,
    chunk: Uuid,
) -> anyhow::Result<()> {
    copy_provenance(pool, base.kb, 2_000).await?;
    let walked: bool = sqlx::query_scalar(
        "SELECT completed_at IS NOT NULL FROM typed_provenance_walks WHERE kb_id = $1",
    )
    .bind(base.kb)
    .fetch_one(pool)
    .await?;
    assert!(walked, "the walk is finished before the link");
    assert_eq!(evidence_chunks(pool, says).await?, vec![chunk]);

    let row = link_a_new_row(pool, base, says, implied).await?;
    assert_eq!(evidence_chunks(pool, row).await?, Vec::<Uuid>::new());
    assert_eq!(copy_provenance(pool, base.kb, 2_000).await?, Some(1));
    assert_eq!(evidence_chunks(pool, row).await?, vec![chunk]);
    Ok(())
}

/// Adds `n` typed rows (for new places) that follow `says` through `typed_fact_sources`.
async fn add_followers(pool: &PgPool, base: &Base, says: Uuid, n: i32) -> anyhow::Result<()> {
    sqlx::raw_sql(&format!(
        "WITH town AS (SELECT type_id FROM entities WHERE kb_id = '{kb}' AND canonical_name = 'Port Ellen'),
              places AS (
                  INSERT INTO entities(id,kb_id,type_id,canonical_name)
                  SELECT gen_random_uuid(), '{kb}', town.type_id, 'place {says} ' || g
                    FROM town, generate_series(1, {n}) g
                  RETURNING id),
              added AS (
                  INSERT INTO facts(id,kb_id,subject_id,object_id,predicate_id,layer)
                  SELECT gen_random_uuid(), '{kb}', s.subject_id, p.id, r.id, 'typed'
                    FROM places p, facts s, relation_types r
                   WHERE s.id = '{says}' AND r.kb_id = '{kb}' AND r.key = 'based_in'
                  RETURNING id)
         INSERT INTO typed_fact_sources(fact_id, statement_id) SELECT id, '{says}' FROM added;",
        kb = base.kb
    ))
    .execute(pool)
    .await?;
    Ok(())
}

/// One batch takes the oldest marks while the rows that follow their statements fit, counts a
/// statement marked twice once, deletes exactly the marks it took, and leaves the first mark whose
/// rows would overflow the batch for the next one. Statements A (1 row, marked twice), B (2 rows),
/// C (2 rows) and D (4 rows), marked in that order, batch 3: the first batch copies A and B and
/// deletes 3 marks; the second copies C and leaves D; D is then worked off over two batches.
#[tokio::test]
async fn a_batch_takes_the_oldest_marks_whose_rows_fit() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-batch-loop", 4).await?;
    let run = async {
        let [_, c1, c2] = base.chunks;
        let [a, b, c, d] = [0, 1, 2, 3].map(|i| base.pairs[i].0);
        for (statement, more) in [(b, 1), (c, 1), (d, 3)] {
            add_followers(&pool, &base, statement, more).await?;
        }
        // The walk and the marks of the new links are done before the marks under test
        copy_provenance(&pool, base.kb, 2_000).await?;
        let followers: Vec<Uuid> = sqlx::query_scalar(
            "SELECT src.fact_id FROM typed_fact_sources src JOIN facts s ON s.id = src.statement_id
              WHERE s.kb_id = $1",
        )
        .bind(base.kb)
        .fetch_all(&pool)
        .await?;
        assert_eq!(followers.len(), 9);
        let mark_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM provenance_marks WHERE kb_id = $1")
                .bind(base.kb)
                .fetch_one(&pool)
                .await?;
        assert_eq!(mark_count, 0);

        for (statement, chunk) in [(a, c1), (a, c2), (b, c1), (c, c1), (d, c1)] {
            add_evidence(&pool, &base, statement, chunk).await?;
        }
        // After each batch: followers holding c1, and which of A to D are still marked, oldest
        // first. (The evidence a batch copies marks the typed rows too; nothing follows them, so
        // later batches delete those marks without copying.)
        let mut seen = Vec::new();
        loop {
            let mut tx = pool.begin().await?;
            let step = copy_step(&mut tx, base.kb, 3, &mut 0, || async { Ok(()) }).await?;
            tx.commit().await?;
            if step.is_none() {
                break;
            }
            let holding: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM fact_evidence WHERE fact_id = ANY($1) AND chunk_id = $2",
            )
            .bind(&followers)
            .bind(c1)
            .fetch_one(&pool)
            .await?;
            let marked: Vec<Uuid> = sqlx::query_scalar(
                "SELECT statement_id FROM provenance_marks
                  WHERE kb_id = $1 AND statement_id = ANY($2) ORDER BY seq",
            )
            .bind(base.kb)
            .bind([a, b, c, d])
            .fetch_all(&pool)
            .await?;
            seen.push((holding, marked));
            assert!(seen.len() <= 10, "the copy ends");
        }
        let rest = seen.split_off(4.min(seen.len()));
        assert!(rest.iter().all(|step| *step == (9, vec![])), "{rest:?}");
        assert_eq!(
            seen,
            vec![(3, vec![c, d]), (5, vec![d]), (8, vec![d]), (9, vec![]),]
        );
        let (_, typed_a) = base.pairs[0];
        assert!(evidence_chunks(&pool, typed_a).await?.contains(&c2));
        anyhow::Ok(())
    }
    .await;
    drop_base(&pool, &base).await?;
    run
}

/// Live typed rows of the base, by id (the walk's order).
async fn typed_rows(pool: &PgPool, kb: Uuid) -> anyhow::Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM facts WHERE kb_id = $1 AND layer = 'typed' AND invalidated_at IS NULL
          ORDER BY id",
    )
    .bind(kb)
    .fetch_all(pool)
    .await?)
}

/// Where the base's walk stands: the last row a committed batch covered, and whether it finished.
async fn walk_state(pool: &PgPool, kb: Uuid) -> anyhow::Result<Option<(Uuid, bool)>> {
    Ok(sqlx::query_as(
        "SELECT walked_to, completed_at IS NOT NULL FROM typed_provenance_walks WHERE kb_id = $1",
    )
    .bind(kb)
    .fetch_optional(pool)
    .await?)
}

/// Forgets the walk so the next copy walks the base again, and takes the c1 evidence of the
/// statements so the walk has something to copy: c1 is added to every statement, without marks.
async fn restart_the_walk_with_c1(pool: &PgPool, base: &Base) -> anyhow::Result<()> {
    let [_, c1, _] = base.chunks;
    for &(says, _) in &base.pairs {
        add_evidence(pool, base, says, c1).await?;
    }
    sqlx::query("DELETE FROM provenance_marks WHERE kb_id = $1")
        .bind(base.kb)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM typed_provenance_walks WHERE kb_id = $1")
        .bind(base.kb)
        .execute(pool)
        .await?;
    Ok(())
}

/// Typed rows of the base that hold c1.
async fn holding_c1(pool: &PgPool, base: &Base) -> anyhow::Result<usize> {
    let [_, c1, _] = base.chunks;
    let mut n = 0;
    for &(_, typed) in &base.pairs {
        n += usize::from(evidence_chunks(pool, typed).await?.contains(&c1));
    }
    Ok(n)
}

/// A job's copy stops after the batch in which its time ran out, with more left, and queues a
/// copy-only continuation; the continuation's runs finish the copy. The continuation is not a
/// recompute the copy would stop for.
#[tokio::test]
async fn a_copy_out_of_time_stops_and_its_continuation_finishes_it() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-budget", 3).await?;
    let run = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        copy_provenance(&pool, base.kb, 2_000).await?;
        restart_the_walk_with_c1(&pool, &base).await?;

        // No time: one batch of one row, then it stops
        assert_eq!(
            copy_rest(
                &pool,
                base.kb,
                1,
                std::time::Duration::ZERO,
                CopyRun::Continuation
            )
            .await,
            ProvenanceCopy::More
        );
        assert_eq!(holding_c1(&pool, &base).await?, 1);
        assert_eq!(
            walk_state(&pool, base.kb).await?.map(|(_, done)| done),
            Some(false)
        );

        enqueue_provenance_copy(&pool, base.kb).await?;
        enqueue_provenance_copy(&pool, base.kb).await?;
        let queued: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM jobs WHERE kind = 'materialize_typed' AND status = 'queued'
                AND payload->>'kb_id' = $1",
        )
        .bind(base.kb.to_string())
        .fetch_all(&pool)
        .await?;
        assert_eq!(queued.len(), 1, "one continuation");
        assert!(super::is_provenance_only(&queued[0]));

        // The continuation's runs, with the continuation still queued: the copy does not stop for it
        let mut runs = 0;
        loop {
            runs += 1;
            assert!(runs <= 20, "the continuation ends");
            match copy_rest(
                &pool,
                base.kb,
                1,
                std::time::Duration::ZERO,
                CopyRun::Continuation,
            )
            .await
            {
                ProvenanceCopy::More => continue,
                ProvenanceCopy::Done => break,
                other => panic!("{other:?}"),
            }
        }
        // At least two more rows and the batch that records the walk as finished, one batch per
        // run (the copied evidence also marks the typed rows, each worked off by a run of its own)
        assert!(runs >= 3, "{runs}");
        assert_eq!(holding_c1(&pool, &base).await?, 3);
        assert_eq!(
            walk_state(&pool, base.kb).await?.map(|(_, done)| done),
            Some(true)
        );
        anyhow::Ok(())
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("the test timed out")));
    drop_base(&pool, &base).await?;
    run
}

/// A recompute queued while a long copy-only continuation runs gets the base before the copy
/// finished: the continuation stops after the batch it is in, the recompute takes the lock, and its
/// own copy finishes the rest.
#[tokio::test]
async fn a_recompute_queued_during_a_long_copy_gets_its_turn() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-yield", 4).await?;
    let run = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        copy_provenance(&pool, base.kb, 2_000).await?;
        restart_the_walk_with_c1(&pool, &base).await?;

        // After the first batch a recompute of the base is queued (and deferred: the copy holds the
        // base for each batch)
        let queued = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let end = copy_provenance_within(&pool, base.kb, 1, None, CopyRun::Continuation, || {
            let (pool, kb, queued) = (pool.clone(), base.kb, queued.clone());
            async move {
                if !queued.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    crate::jobs::enqueue(
                        &pool,
                        crate::phrase_bindings::MATERIALIZE_KIND,
                        serde_json::json!({ "kb_id": kb }),
                    )
                    .await?;
                }
                Ok(())
            }
        })
        .await?;
        assert!(matches!(end, CopyEnd::Yielded(_)), "{end:?}");
        assert_eq!(holding_c1(&pool, &base).await?, 1);

        // The worker claims the recompute: it gets the lock, and its copy finishes the walk
        sqlx::query(
            "UPDATE jobs SET status = 'running', locked_at = now()
              WHERE kind = 'materialize_typed' AND payload->>'kb_id' = $1",
        )
        .bind(base.kb.to_string())
        .execute(&pool)
        .await?;
        let outcome = try_materialize(&pool, base.kb)
            .await?
            .expect("the base is free");
        assert_eq!(outcome.provenance, ProvenanceCopy::Done);
        assert_eq!(holding_c1(&pool, &base).await?, 4);
        anyhow::Ok(())
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("the test timed out")));
    drop_base(&pool, &base).await?;
    run
}

/// A job that dies after a committed walk batch (a pod restart) loses nothing: the next copy goes on
/// after the stored `walked_to`, not from the start.
#[tokio::test]
async fn a_walk_cut_off_by_a_restart_goes_on_after_walked_to() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-restart", 4).await?;
    let run = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        // No full copy first: the walk is forgotten anyway, and every copy here stops on its own
        restart_the_walk_with_c1(&pool, &base).await?;
        let rows = typed_rows(&pool, base.kb).await?;
        assert_eq!(rows.len(), 4);

        // The job dies right after its first batch committed
        let died =
            copy_provenance_within(&pool, base.kb, 1, None, CopyRun::Continuation, || async {
                Err(utopia_core::AppError::Validation(
                    "the pod went away".into(),
                ))
            })
            .await;
        assert!(died.is_err());
        assert_eq!(walk_state(&pool, base.kb).await?, Some((rows[0], false)));

        // A new job, stopped after its first batch: where does the walk stand? (Stopping it keeps
        // the test finite when the walk ignores `walked_to` and starts at nil every batch.)
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let stopped =
            copy_provenance_within(&pool, base.kb, 1, None, CopyRun::Continuation, || {
                let (pool, seen, kb) = (pool.clone(), seen.clone(), base.kb);
                async move {
                    *seen.lock().unwrap() = walk_state(&pool, kb)
                        .await
                        .map_err(utopia_core::AppError::Other)?;
                    Err(utopia_core::AppError::Validation(
                        "stopped after one batch".into(),
                    ))
                }
            })
            .await;
        assert!(stopped.is_err());
        let after_first = *seen.lock().unwrap();
        assert_eq!(after_first, Some((rows[1], false)));
        assert_eq!(holding_c1(&pool, &base).await?, 2);
        anyhow::Ok(())
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("the test timed out")));
    drop_base(&pool, &base).await?;
    run
}

/// A job's follow-up for each way its copy ends: out of time queues a copy-only continuation, a
/// stop for a queued recompute and a finished copy end the job, a failed batch fails it for a
/// retry. A busy base ends a job whose recompute committed with a copy-only continuation, and
/// parks a copy-only job for ten seconds.
#[test]
fn each_way_a_jobs_copy_ends_has_its_follow_up() {
    use ProvenanceCopy::*;
    let ten = std::time::Duration::from_secs(10);
    assert_eq!(
        [Done, Yielded, More, Busy, Failed].map(|copy| job_follow_up(copy, JobRun::Recompute)),
        [
            CopyFollowUp::End,
            CopyFollowUp::End,
            CopyFollowUp::QueueContinuation,
            CopyFollowUp::QueueContinuation,
            CopyFollowUp::Retry,
        ]
    );
    assert_eq!(
        [Done, Yielded, More, Busy, Failed].map(|copy| job_follow_up(copy, JobRun::CopyOnly)),
        [
            CopyFollowUp::End,
            CopyFollowUp::End,
            CopyFollowUp::QueueContinuation,
            CopyFollowUp::Defer(ten),
            CopyFollowUp::Retry,
        ]
    );
}

/// Phrase alignment's recompute queues a copy-only continuation when its copy ran out of time, met
/// a busy base or failed, and nothing when it finished or stopped for a queued recompute.
#[test]
fn a_waiting_recompute_queues_a_continuation_only_when_its_copy_is_unfinished() {
    use ProvenanceCopy::*;
    assert_eq!(
        [Done, Yielded, More, Busy, Failed].map(continuation_needed),
        [false, false, true, true, true]
    );
}

/// Only a payload with `provenance_only: true` is a copy-only continuation.
#[test]
fn only_a_payload_marked_provenance_only_is_a_continuation() {
    let kb = Uuid::nil();
    assert!(is_provenance_only(
        &serde_json::json!({ "kb_id": kb, "provenance_only": true })
    ));
    assert!(!is_provenance_only(&serde_json::json!({ "kb_id": kb })));
    assert!(!is_provenance_only(
        &serde_json::json!({ "kb_id": kb, "provenance_only": false })
    ));
}

/// A copy-only continuation copies and recomputes nothing: a statement that became due after the
/// last recompute gets no typed row from it, and does from the next recompute.
#[tokio::test]
async fn a_copy_only_job_runs_no_recompute() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-copy-only", 1).await?;
    let run = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let [c0, _, _] = base.chunks;
        // One more person who is based in Port Ellen: a statement due for a typed row
        sqlx::raw_sql(&format!(
            "WITH person AS (SELECT type_id FROM entities e JOIN facts f ON f.subject_id = e.id
                              WHERE f.id = '{says}'),
                  added AS (
                      INSERT INTO entities(id,kb_id,type_id,canonical_name)
                      SELECT gen_random_uuid(), '{kb}', type_id, 'person late' FROM person
                      RETURNING id),
                  said AS (
                      INSERT INTO facts(id,kb_id,subject_id,object_id,layer,phrase,confidence)
                      SELECT gen_random_uuid(), '{kb}', a.id, s.object_id, 'open', 'is based in', 0.9
                        FROM added a, facts s WHERE s.id = '{says}'
                      RETURNING id)
             INSERT INTO fact_evidence(fact_id,chunk_id,document_id,quote)
             SELECT id, '{c0}', '{doc}', 'q' FROM said;",
            kb = base.kb,
            says = base.pairs[0].0,
            doc = base.doc,
        ))
        .execute(&pool)
        .await?;
        let typed = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM facts WHERE kb_id = $1 AND layer = 'typed'
                    AND invalidated_at IS NULL",
            )
            .bind(base.kb)
            .fetch_one(&pool)
            .await
        };
        assert_eq!(typed().await?, 1);

        assert_eq!(copy_provenance_job(&pool, base.kb).await, ProvenanceCopy::Done);
        assert_eq!(typed().await?, 1, "the continuation recomputed nothing");
        assert_eq!(materialize(&pool, base.kb).await?.added, 1, "the statement was due");
        anyhow::Ok(())
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("the test timed out")));
    drop_base(&pool, &base).await?;
    run
}

/// The copy right after a recompute copies even when the next recompute of the base is already
/// queued: it copies until its budget is used and only then gives the base to the queued
/// recompute, which takes the lock and finishes the copy after itself. A large base nearly always
/// has a recompute queued; a copy that yielded at once copied nothing, round after round.
#[tokio::test]
async fn the_copy_after_a_recompute_copies_its_budget_before_it_yields() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-after-recompute", 4).await?;
    let run = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        copy_provenance(&pool, base.kb, 2_000).await?;
        restart_the_walk_with_c1(&pool, &base).await?;
        crate::jobs::enqueue(
            &pool,
            crate::phrase_bindings::MATERIALIZE_KIND,
            serde_json::json!({ "kb_id": base.kb }),
        )
        .await?;

        // A budget of one batch: it copies that batch, then yields to the queued recompute
        assert_eq!(
            copy_rest(
                &pool,
                base.kb,
                1,
                std::time::Duration::ZERO,
                CopyRun::AfterRecompute
            )
            .await,
            ProvenanceCopy::Yielded
        );
        assert_eq!(holding_c1(&pool, &base).await?, 1);
        // The worker claims the queued recompute: it gets the lock, and its copy finishes the rest
        sqlx::query(
            "UPDATE jobs SET status = 'running', locked_at = now()
              WHERE kind = 'materialize_typed' AND payload->>'kb_id' = $1",
        )
        .bind(base.kb.to_string())
        .execute(&pool)
        .await?;
        let outcome = try_materialize(&pool, base.kb)
            .await?
            .expect("the base is free");
        assert_eq!(outcome.provenance, ProvenanceCopy::Done);
        assert_eq!(holding_c1(&pool, &base).await?, 4);
        anyhow::Ok(())
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("the test timed out")));
    drop_base(&pool, &base).await?;
    run
}

/// The copy right after a recompute, with its budget used, more rows left and no recompute queued,
/// reports `More`, and the job's follow-up queues the copy-only continuation.
#[tokio::test]
async fn the_copy_after_a_recompute_reports_more_when_no_recompute_is_queued() -> anyhow::Result<()>
{
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, "provenance-marks-after-recompute-more", 4).await?;
    let run = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        copy_provenance(&pool, base.kb, 2_000).await?;
        restart_the_walk_with_c1(&pool, &base).await?;

        let copy = copy_rest(
            &pool,
            base.kb,
            1,
            std::time::Duration::ZERO,
            CopyRun::AfterRecompute,
        )
        .await;
        assert_eq!(copy, ProvenanceCopy::More);
        assert_eq!(holding_c1(&pool, &base).await?, 1, "one batch, more left");

        // What the job does with it: queue the copy-only continuation
        assert_eq!(
            job_follow_up(copy, JobRun::Recompute),
            CopyFollowUp::QueueContinuation
        );
        enqueue_provenance_copy(&pool, base.kb).await?;
        let queued: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM jobs WHERE kind = 'materialize_typed' AND status = 'queued'
                AND payload->>'kb_id' = $1",
        )
        .bind(base.kb.to_string())
        .fetch_all(&pool)
        .await?;
        assert_eq!(queued.len(), 1);
        assert!(is_provenance_only(&queued[0]));
        anyhow::Ok(())
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("the test timed out")));
    drop_base(&pool, &base).await?;
    run
}
