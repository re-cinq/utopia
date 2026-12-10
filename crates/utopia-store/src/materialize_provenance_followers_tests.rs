//! Fewer useless marks (RC-045, migration 9028): the copy's own writes onto a typed row nothing
//! follows write no mark, every other writer marks as before, and the copy forgets marks of facts
//! nothing follows in bounded batches.

use super::provenance_marks_tests::{
    add_evidence, drop_base, evidence_chunks, link_a_new_row, seed, Base,
};
use super::{
    copy_batch, copy_provenance, copy_step, copy_step_paused, forget_marks_without_followers,
    FORGET_MARKS_DELETE_SQL, FORGET_MARKS_PICK_SQL,
};
use sqlx::PgPool;
use uuid::Uuid;

/// Marks of the base that point at `fact`.
async fn marks_of(pool: &PgPool, base: &Base, fact: Uuid) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM provenance_marks WHERE kb_id = $1 AND statement_id = $2",
    )
    .bind(base.kb)
    .bind(fact)
    .fetch_one(pool)
    .await?)
}

/// Runs `body` on a seeded base of `persons` statements under a 30 s timeout, then drops the base.
async fn with_base<F, Fut>(name: &str, persons: usize, body: F) -> anyhow::Result<()>
where
    F: FnOnce(PgPool, Base) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, name, persons).await?;
    let run = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        body(pool.clone(), base.clone()),
    )
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("the test timed out")));
    drop_base(&pool, &base).await?;
    run
}

/// A role word for `fact` on `chunk`.
async fn add_role_word(pool: &PgPool, fact: Uuid, chunk: Uuid) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO statement_qualifiers(fact_id,role,value,chunk_id) VALUES ($1,'lines','\"3-4\"',$2)",
    )
    .bind(fact)
    .bind(chunk)
    .execute(pool)
    .await?;
    Ok(())
}

/// Evidence and a role word that anyone but the copy writes onto a typed row nothing follows (a
/// person's edit, the errata agent) still write a mark: a follower may be on its way in a
/// transaction the trigger cannot see.
#[tokio::test]
async fn evidence_written_outside_the_copy_on_a_typed_row_nothing_follows_writes_a_mark(
) -> anyhow::Result<()> {
    with_base("provenance-followers-outside", 2, |pool, base| async move {
        let [_, c1, _] = base.chunks;
        let [(_, first), (_, second)] = [base.pairs[0], base.pairs[1]];
        add_evidence(&pool, &base, first, c1).await?;
        add_role_word(&pool, second, c1).await?;
        assert_eq!(marks_of(&pool, &base, first).await?, 1);
        assert_eq!(marks_of(&pool, &base, second).await?, 1);
        Ok(())
    })
    .await
}

/// The evidence and role words the copy itself writes onto a typed row nothing follows write no
/// mark.
#[tokio::test]
async fn the_copys_own_writes_on_a_typed_row_nothing_follows_write_no_mark() -> anyhow::Result<()> {
    with_base("provenance-followers-copy", 1, |pool, base| async move {
        let [_, c1, _] = base.chunks;
        let (says, typed) = base.pairs[0];
        copy_provenance(&pool, base.kb, 2_000).await?;
        add_evidence(&pool, &base, says, c1).await?;
        add_role_word(&pool, says, c1).await?;
        // One batch, looked at right after it: a later batch's cleanup would hide a stray mark
        let mut tx = pool.begin().await?;
        let copied = copy_step(&mut tx, base.kb, 2_000, &mut 0, || async { Ok(()) }).await?;
        tx.commit().await?;
        assert!(copied.is_some_and(|n| n > 0), "the batch copied");
        assert!(
            evidence_chunks(&pool, typed).await?.contains(&c1),
            "the copy wrote"
        );
        assert_eq!(marks_of(&pool, &base, typed).await?, 0);
        Ok(())
    })
    .await
}

/// The copy's own write onto a typed row that a typed row follows still marks it, so the follower
/// gets the evidence too, one batch later.
#[tokio::test]
async fn the_copys_write_on_a_typed_row_something_follows_reaches_its_follower(
) -> anyhow::Result<()> {
    with_base(
        "provenance-followers-followed",
        1,
        |pool, base| async move {
            let [_, c1, _] = base.chunks;
            let (says, typed) = base.pairs[0];
            let follower = link_a_new_row(&pool, &base, typed, false).await?;
            copy_provenance(&pool, base.kb, 2_000).await?;

            add_evidence(&pool, &base, says, c1).await?;
            copy_provenance(&pool, base.kb, 2_000).await?;
            assert!(evidence_chunks(&pool, typed).await?.contains(&c1));
            assert!(evidence_chunks(&pool, follower).await?.contains(&c1));
            Ok(())
        },
    )
    .await
}

/// A typed row the copy gave evidence while nothing followed it (so it got no mark) gains its first
/// follower later: the link marks it, and the next copy gives the follower that evidence. No needed
/// mark is lost.
#[tokio::test]
async fn a_row_that_gains_its_first_follower_later_gets_marked_by_the_link() -> anyhow::Result<()> {
    with_base("provenance-followers-later", 1, |pool, base| async move {
        let [_, c1, _] = base.chunks;
        let (says, typed) = base.pairs[0];
        copy_provenance(&pool, base.kb, 2_000).await?;
        add_evidence(&pool, &base, says, c1).await?;
        copy_provenance(&pool, base.kb, 2_000).await?;
        assert!(evidence_chunks(&pool, typed).await?.contains(&c1));
        assert_eq!(marks_of(&pool, &base, typed).await?, 0);

        let follower = link_a_new_row(&pool, &base, typed, false).await?;
        assert_eq!(
            marks_of(&pool, &base, typed).await?,
            1,
            "the link marked it"
        );
        copy_provenance(&pool, base.kb, 2_000).await?;
        assert!(evidence_chunks(&pool, follower).await?.contains(&c1));
        Ok(())
    })
    .await
}

/// A typed row that only an implied row follows: the copy's write onto it marks it, so the implied
/// row gets the evidence; a mark written on it from outside the copy survives the cleanup until the
/// copy works it off.
#[tokio::test]
async fn a_typed_row_only_an_implied_row_follows_is_marked_and_kept_until_copied(
) -> anyhow::Result<()> {
    with_base("provenance-followers-implied", 1, |pool, base| async move {
        let [_, c1, c2] = base.chunks;
        let (says, typed) = base.pairs[0];
        let implied = link_a_new_row(&pool, &base, typed, true).await?;
        copy_provenance(&pool, base.kb, 2_000).await?;

        add_evidence(&pool, &base, says, c1).await?;
        copy_provenance(&pool, base.kb, 2_000).await?;
        assert!(
            evidence_chunks(&pool, implied).await?.contains(&c1),
            "the copy's write marked the typed row"
        );

        add_evidence(&pool, &base, typed, c2).await?;
        assert_eq!(marks_of(&pool, &base, typed).await?, 1);
        let mut tx = pool.begin().await?;
        forget_marks_without_followers(&mut tx, base.kb, &mut 0, 10_000).await?;
        tx.commit().await?;
        assert_eq!(
            marks_of(&pool, &base, typed).await?,
            1,
            "the cleanup keeps it"
        );
        copy_provenance(&pool, base.kb, 2_000).await?;
        assert_eq!(marks_of(&pool, &base, typed).await?, 0);
        assert!(evidence_chunks(&pool, implied).await?.contains(&c2));
        Ok(())
    })
    .await
}

/// A statement is marked even while nothing follows it: a recompute may give it its first follower
/// in a transaction the trigger cannot see. The copy then forgets the mark, since nothing follows.
#[tokio::test]
async fn a_statement_nothing_follows_is_still_marked_and_the_copy_forgets_it() -> anyhow::Result<()>
{
    with_base(
        "provenance-followers-statement",
        1,
        |pool, base| async move {
            let [_, c1, _] = base.chunks;
            let (says, _) = base.pairs[0];
            // A statement with a phrase nothing is bound to: nothing follows it
            let alone: Uuid = sqlx::query_scalar(
                "INSERT INTO facts(id,kb_id,subject_id,object_id,layer,phrase,confidence)
             SELECT gen_random_uuid(), kb_id, subject_id, object_id, 'open', 'once visited', 0.9
               FROM facts WHERE id = $1
             RETURNING id",
            )
            .bind(says)
            .fetch_one(&pool)
            .await?;
            add_evidence(&pool, &base, alone, c1).await?;
            assert_eq!(marks_of(&pool, &base, alone).await?, 1);

            copy_provenance(&pool, base.kb, 2_000).await?;
            assert_eq!(marks_of(&pool, &base, alone).await?, 0);
            Ok(())
        },
    )
    .await
}

/// The cleanup looks at the oldest `window` marks only, deletes those whose fact nothing follows,
/// and leaves a mark whose fact something follows. Marks, oldest first: nothing follows, follows,
/// nothing follows, nothing follows; window 2.
#[tokio::test]
async fn the_cleanup_forgets_only_marks_nothing_follows_a_window_at_a_time() -> anyhow::Result<()> {
    with_base("provenance-followers-cleanup", 1, |pool, base| async move {
        let (says, _) = base.pairs[0];
        copy_provenance(&pool, base.kb, 2_000).await?;
        let [lone_1, lone_2, lone_3] = std::array::from_fn(|_| Uuid::now_v7());
        for fact in [lone_1, says, lone_2, lone_3] {
            sqlx::query("INSERT INTO provenance_marks (kb_id, statement_id) VALUES ($1, $2)")
                .bind(base.kb)
                .bind(fact)
                .execute(&pool)
                .await?;
        }
        let mut deleted = Vec::new();
        for _ in 0..4 {
            let mut tx = pool.begin().await?;
            deleted.push(forget_marks_without_followers(&mut tx, base.kb, &mut 0, 2).await?);
            tx.commit().await?;
        }
        assert_eq!(deleted, vec![1, 1, 1, 0]);
        let left: Vec<Uuid> =
            sqlx::query_scalar("SELECT statement_id FROM provenance_marks WHERE kb_id = $1")
                .bind(base.kb)
                .fetch_all(&pool)
                .await?;
        assert_eq!(left, vec![says]);
        Ok(())
    })
    .await
}

/// A base deleted while a copy batch with a cleanup runs: the batch holds the base row before it
/// touches a mark, so the delete waits for the batch instead of the two waiting for each other. The
/// delete is started once the batch's cleanup has deleted a mark, and goes on once it waits on the
/// batch.
#[tokio::test]
async fn deleting_a_base_while_a_copy_batch_cleans_up_does_not_deadlock() -> anyhow::Result<()> {
    with_base("provenance-followers-delete", 1, |pool, base| async move {
        let [_, c1, _] = base.chunks;
        let (says, _) = base.pairs[0];
        copy_provenance(&pool, base.kb, 2_000).await?;
        // A mark nothing follows, for the cleanup, and a statement's mark, for the copy
        sqlx::query("INSERT INTO provenance_marks (kb_id, statement_id) VALUES ($1, $2)")
            .bind(base.kb)
            .bind(Uuid::now_v7())
            .execute(&pool)
            .await?;
        add_evidence(&pool, &base, says, c1).await?;

        let mut tx = pool.begin().await?;
        let batch_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await?;
        let delete = std::sync::Arc::new(std::sync::Mutex::new(None));
        let copied = copy_step_paused(
            &mut tx,
            base.kb,
            2_000,
            &mut 0,
            || {
                let (pool, delete, kb) = (pool.clone(), delete.clone(), base.kb);
                async move {
                    let running = tokio::spawn({
                        let pool = pool.clone();
                        async move { crate::kbs::delete(&pool, kb).await }
                    });
                    *delete.lock().unwrap() = Some(running);
                    // Until the delete waits on this batch
                    for _ in 0..200 {
                        let waits: bool = sqlx::query_scalar(
                            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                                             WHERE $1 = ANY(pg_blocking_pids(pid)))",
                        )
                        .bind(batch_pid)
                        .fetch_one(&pool)
                        .await?;
                        if waits {
                            return Ok(());
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                    Err(utopia_core::AppError::Validation(
                        "the delete never waited".into(),
                    ))
                }
            },
            || async { Ok(()) },
        )
        .await;
        let copied = match copied {
            Ok(copied) => {
                tx.commit().await?;
                copied
            }
            Err(e) => {
                let _ = tx.rollback().await;
                return Err(anyhow::anyhow!("the copy batch failed: {e}"));
            }
        };
        assert!(copied.is_some(), "the batch ran before the delete");
        let running = delete
            .lock()
            .unwrap()
            .take()
            .expect("the delete was started");
        running
            .await?
            .map_err(|e| anyhow::anyhow!("the delete failed: {e}"))?;
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM knowledge_bases WHERE id = $1)
                  + (SELECT count(*) FROM provenance_marks WHERE kb_id = $1)",
        )
        .bind(base.kb)
        .fetch_one(&pool)
        .await?;
        assert_eq!(left, 0);
        Ok(())
    })
    .await
}

/// The cleanup checks each mark's followers by a key lookup and reaches `provenance_marks` only by
/// its primary key: no anti-join over every base's links, no join or scan over the base's marks.
/// Nested loops and sequential scans are off, so the planner shows what it would do without them,
/// and the tiny test tables do not hide the plan.
#[tokio::test]
async fn the_cleanup_checks_followers_by_key_lookups_not_a_join() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let mut tx = pool.begin().await?;
        sqlx::raw_sql("SET LOCAL enable_nestloop = off; SET LOCAL enable_seqscan = off")
            .execute(&mut *tx)
            .await?;
        let kb = format!("'{}'", Uuid::nil());
        let mut plans = Vec::new();
        for sql in [
            FORGET_MARKS_PICK_SQL
                .replace("$1", &kb)
                .replace("$2", "10000")
                .replace("$3", "0"),
            FORGET_MARKS_DELETE_SQL
                .replace("$1", &kb)
                .replace("$2", "ARRAY[1, 2, 3]::bigint[]"),
        ] {
            let plan: Vec<String> = sqlx::query_scalar(&format!("EXPLAIN {sql}"))
                .fetch_all(&mut *tx)
                .await?;
            plans.push(plan.join("\n"));
        }
        tx.rollback().await?;
        for plan in &plans {
            for shape in ["Anti Join", "Hash Join", "Merge Join", "Seq Scan"] {
                assert!(!plan.contains(shape), "{shape}:\n{plan}");
            }
            assert!(plan.contains("provenance_marks_pkey"), "{plan}");
        }
        assert!(plans[0].contains("SubPlan"), "{}", plans[0]);
        anyhow::Ok(())
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("the test timed out")))
}

/// While the base walks, a copy batch runs no cleanup: a walk batch consumes no mark, so the cleanup
/// would look at the same oldest marks in every batch. A mark nothing follows stays until the walk
/// is done, and the first batch after it deletes the mark.
#[tokio::test]
async fn the_cleanup_waits_until_the_walk_is_done() -> anyhow::Result<()> {
    with_base("provenance-followers-walk", 2, |pool, base| async move {
        let lone = Uuid::now_v7();
        sqlx::query("INSERT INTO provenance_marks (kb_id, statement_id) VALUES ($1, $2)")
            .bind(base.kb)
            .bind(lone)
            .execute(&pool)
            .await?;
        // The seed's recompute walked the base: forget the walk, so it walks again, one row a batch
        sqlx::query("DELETE FROM typed_provenance_walks WHERE kb_id = $1")
            .bind(base.kb)
            .execute(&pool)
            .await?;
        let mut tx = pool.begin().await?;
        let walked = copy_step(&mut tx, base.kb, 1, &mut 0, || async { Ok(()) }).await?;
        tx.commit().await?;
        assert!(walked.is_some(), "a walk batch ran");
        let done: bool = sqlx::query_scalar(
            "SELECT completed_at IS NOT NULL FROM typed_provenance_walks WHERE kb_id = $1",
        )
        .bind(base.kb)
        .fetch_one(&pool)
        .await?;
        assert!(!done, "the walk goes on");
        assert_eq!(
            marks_of(&pool, &base, lone).await?,
            1,
            "no cleanup during the walk"
        );

        copy_provenance(&pool, base.kb, 2_000).await?;
        assert_eq!(marks_of(&pool, &base, lone).await?, 0);
        Ok(())
    })
    .await
}

/// A failing insert in the copy reports its own error, not the aborted transaction's: the flag is
/// reset only after the inserts succeeded. A read-only transaction makes the first insert fail.
#[tokio::test]
async fn a_failing_copy_insert_reports_its_own_error() -> anyhow::Result<()> {
    with_base("provenance-followers-error", 1, |pool, base| async move {
        let (_, typed) = base.pairs[0];
        let mut tx = pool.begin().await?;
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await?;
        let failed = copy_batch(&mut tx, &[typed]).await;
        tx.rollback().await?;
        let code = match failed {
            Err(utopia_core::AppError::Db(sqlx::Error::Database(e))) => {
                e.code().map(|c| c.into_owned())
            }
            other => panic!("expected a database error, got {other:?}"),
        };
        // 25006: read-only transaction (the insert); 25P02 would be the aborted transaction
        assert_eq!(code.as_deref(), Some("25006"));
        Ok(())
    })
    .await
}

/// The recompute runs a copy batch inside its own transaction. A write after the batch in that
/// transaction is not the copy's own: the batch turned the flag off again, so evidence on a typed
/// row nothing follows still writes a mark.
#[tokio::test]
async fn a_write_after_a_copy_batch_in_the_same_transaction_still_writes_a_mark(
) -> anyhow::Result<()> {
    with_base("provenance-followers-after", 1, |pool, base| async move {
        let [_, c1, c2] = base.chunks;
        let (says, typed) = base.pairs[0];
        add_evidence(&pool, &base, says, c2).await?;
        let mut tx = pool.begin().await?;
        let copied = copy_batch(&mut tx, &[typed]).await?;
        add_evidence(&mut *tx, &base, typed, c1).await?;
        tx.commit().await?;
        assert!(copied > 0, "the batch copied");
        assert_eq!(marks_of(&pool, &base, typed).await?, 1);
        Ok(())
    })
    .await
}

/// Within a copy run the cleanup goes on after the marks it already looked at: a followed mark the
/// first batch's cleanup checked and left for the copy is not checked again by the next batch's
/// cleanup. Here that mark loses its follower between the batches; the second batch's cleanup
/// leaves it, and the copy consumes it.
#[tokio::test]
async fn the_next_batchs_cleanup_does_not_check_the_marks_already_looked_at() -> anyhow::Result<()>
{
    with_base("provenance-followers-cursor", 2, |pool, base| async move {
        let [_, c1, _] = base.chunks;
        let [(first, _), (second, second_row)] = [base.pairs[0], base.pairs[1]];
        copy_provenance(&pool, base.kb, 2_000).await?;
        add_evidence(&pool, &base, first, c1).await?;
        add_evidence(&pool, &base, second, c1).await?;
        let mut cleaned_to = 0;

        // Batch one: the cleanup looks at both followed marks; the copy takes the first (one row)
        let mut tx = pool.begin().await?;
        let one = copy_step(&mut tx, base.kb, 1, &mut cleaned_to, || async { Ok(()) }).await?;
        tx.commit().await?;
        assert!(
            one.is_some_and(|n| n > 0),
            "the first batch copied the first row"
        );
        assert_eq!(
            marks_of(&pool, &base, second).await?,
            1,
            "the second mark waits"
        );

        sqlx::query("DELETE FROM typed_fact_sources WHERE statement_id = $1 AND fact_id = $2")
            .bind(second)
            .bind(second_row)
            .execute(&pool)
            .await?;

        // Batch two: had its cleanup looked again, it would have deleted the mark and found nothing
        let mut tx = pool.begin().await?;
        let two = copy_step(&mut tx, base.kb, 1, &mut cleaned_to, || async { Ok(()) }).await?;
        tx.commit().await?;
        assert_eq!(
            two,
            Some(0),
            "the copy consumed the mark the cleanup did not look at again"
        );
        assert_eq!(marks_of(&pool, &base, second).await?, 0);
        Ok(())
    })
    .await
}

/// Once a base's delete has committed, a copy batch on it finds no base row and ends without
/// writing: no walk, no mark, no evidence.
#[tokio::test]
async fn a_copy_batch_on_a_deleted_base_ends_without_writing() -> anyhow::Result<()> {
    with_base("provenance-followers-deleted", 1, |pool, base| async move {
        crate::kbs::delete(&pool, base.kb).await?;
        let mut tx = pool.begin().await?;
        let step = copy_step(&mut tx, base.kb, 2_000, &mut 0, || async { Ok(()) }).await?;
        tx.commit().await?;
        assert_eq!(step, None);
        let written: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM typed_provenance_walks WHERE kb_id = $1),
                    (SELECT count(*) FROM provenance_marks WHERE kb_id = $1),
                    (SELECT count(*) FROM fact_evidence e JOIN facts f ON f.id = e.fact_id
                      WHERE f.kb_id = $1)",
        )
        .bind(base.kb)
        .fetch_one(&pool)
        .await?;
        assert_eq!(written, (0, 0, 0));
        Ok(())
    })
    .await
}
