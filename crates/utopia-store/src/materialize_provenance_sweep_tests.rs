//! The sweep before a copy (RC-077): marks nothing follows go first, many windows in a run, and a statement keeps
//! one mark, so the copy reads its evidence once however often it was marked.

use super::provenance_marks_tests::{add_evidence, drop_base, evidence_chunks, seed, Base};
use super::{
    copy_provenance, copy_provenance_within, copy_rest, copy_step, sweep_before_copy, sweep_marks,
    try_lock_base, CopyEnd, CopyRun, MarkSweep, ProvenanceCopy, SweepEnd, MARK_CLEANUP_WINDOW,
};
use sqlx::PgPool;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use uuid::Uuid;

/// Runs `body` on a base of `persons` statements whose walk is done, under a 30 s timeout, then drops the base.
async fn with_walked_base<F, Fut>(name: &str, persons: usize, body: F) -> anyhow::Result<()>
where
    F: FnOnce(PgPool, Base) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let base = seed(&pool, name, persons).await?;
    let run = tokio::time::timeout(Duration::from_secs(30), async {
        copy_provenance(&pool, base.kb, 2_000).await?;
        body(pool.clone(), base.clone()).await
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("the test timed out")));
    drop_base(&pool, &base).await?;
    run
}

/// Writes `times` marks for `fact`, one after the other.
async fn mark(pool: &PgPool, base: &Base, fact: Uuid, times: i64) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO provenance_marks (kb_id, statement_id)
         SELECT $1, $2 FROM generate_series(1, $3)",
    )
    .bind(base.kb)
    .bind(fact)
    .bind(times)
    .execute(pool)
    .await?;
    Ok(())
}

/// The statements of the base's marks, oldest mark first.
async fn marked(pool: &PgPool, base: &Base) -> anyhow::Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT statement_id FROM provenance_marks WHERE kb_id = $1 ORDER BY seq",
    )
    .bind(base.kb)
    .fetch_all(pool)
    .await?)
}

/// One window of the sweep in a transaction of its own.
async fn sweep_window(
    pool: &PgPool,
    base: &Base,
    sweep: &mut MarkSweep,
    window: i64,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    let more = sweep_marks(&mut tx, base.kb, sweep, window).await?;
    tx.commit().await?;
    Ok(more)
}

/// Marks of facts nothing follows go, and each followed statement keeps its first mark, within a window and across
/// windows. The copy then brings everything its statement gained.
#[tokio::test]
async fn a_statement_marked_many_times_keeps_one_mark() -> anyhow::Result<()> {
    for window in [2, 100] {
        with_walked_base("provenance-sweep-once", 2, |pool, base| async move {
            let [_, c1, c2] = base.chunks;
            let [(first, first_row), (second, second_row)] = [base.pairs[0], base.pairs[1]];
            add_evidence(&pool, &base, first, c1).await?;
            mark(&pool, &base, Uuid::now_v7(), 3).await?;
            add_evidence(&pool, &base, second, c1).await?;
            mark(&pool, &base, first, 3).await?;
            add_evidence(&pool, &base, first, c2).await?;

            let mut sweep = MarkSweep::default();
            while sweep_window(&pool, &base, &mut sweep, window).await? {}
            assert_eq!((sweep.looked, sweep.deleted), (9, 7), "window {window}");
            assert_eq!(marked(&pool, &base).await?, vec![first, second]);

            copy_provenance(&pool, base.kb, 2_000).await?;
            let held = evidence_chunks(&pool, first_row).await?;
            assert!(held.contains(&c1) && held.contains(&c2));
            assert!(evidence_chunks(&pool, second_row).await?.contains(&c1));
            assert!(marked(&pool, &base).await?.is_empty());
            Ok(())
        })
        .await?;
    }
    Ok(())
}

/// A run copies a statement marked five times in one batch, not in one per mark. A batch of one row takes one mark.
#[tokio::test]
async fn a_run_reads_a_statement_once_however_often_it_is_marked() -> anyhow::Result<()> {
    with_walked_base("provenance-sweep-batches", 1, |pool, base| async move {
        let [_, c1, _] = base.chunks;
        let (says, row) = base.pairs[0];
        add_evidence(&pool, &base, says, c1).await?;
        mark(&pool, &base, says, 4).await?;
        let batches = AtomicUsize::new(0);
        let end = copy_provenance_within(&pool, base.kb, 1, None, CopyRun::Continuation, || {
            batches.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        })
        .await?;
        assert_eq!(end, CopyEnd::Finished(1));
        assert_eq!(batches.load(Ordering::SeqCst), 1);
        assert!(evidence_chunks(&pool, row).await?.contains(&c1));
        Ok(())
    })
    .await
}

/// Between two windows another run may take the base and work off the mark the sweep kept. Evidence that came after
/// that copy has only its own mark, so the sweep must not take it for a second one.
#[tokio::test]
async fn a_mark_whose_kept_twin_another_run_consumed_stays() -> anyhow::Result<()> {
    with_walked_base("provenance-sweep-race", 1, |pool, base| async move {
        let [_, c1, c2] = base.chunks;
        let (says, row) = base.pairs[0];
        add_evidence(&pool, &base, says, c1).await?;
        let mut sweep = MarkSweep::default();
        assert!(sweep_window(&pool, &base, &mut sweep, 1).await?);

        let mut tx = pool.begin().await?;
        copy_step(&mut tx, base.kb, 2_000, &mut 0, || async { Ok(()) }).await?;
        tx.commit().await?;
        assert!(
            marked(&pool, &base).await?.is_empty(),
            "the other run took the kept mark"
        );

        add_evidence(&pool, &base, says, c2).await?;
        mark(&pool, &base, says, 1).await?;
        sweep_window(&pool, &base, &mut sweep, 1).await?;
        assert_eq!(sweep.deleted, 0);
        // The mark that stayed is the kept one now: the next one is a second
        sweep_window(&pool, &base, &mut sweep, 1).await?;
        assert_eq!(sweep.deleted, 1);
        assert_eq!(marked(&pool, &base).await?, vec![says]);

        copy_provenance(&pool, base.kb, 2_000).await?;
        assert!(evidence_chunks(&pool, row).await?.contains(&c2));
        Ok(())
    })
    .await
}

/// A mark the copy has begun covered its first rows before later evidence came, so it does not stand in for a later
/// mark, whether the sweep meets it begun or it was begun after the sweep kept it. It keeps its own place too.
#[tokio::test]
async fn a_mark_the_copy_has_begun_does_not_stand_in_for_a_later_one() -> anyhow::Result<()> {
    with_walked_base("provenance-sweep-begun", 1, |pool, base| async move {
        let (says, row) = base.pairs[0];
        let begin = || {
            sqlx::query("UPDATE provenance_marks SET copied_to = $2 WHERE kb_id = $1")
                .bind(base.kb)
                .bind(row)
                .execute(&pool)
        };
        mark(&pool, &base, says, 1).await?;
        begin().await?;
        mark(&pool, &base, says, 2).await?;
        let mut sweep = MarkSweep::default();
        sweep_window(&pool, &base, &mut sweep, 100).await?;
        assert_eq!(sweep.deleted, 1, "of the two later marks one goes");
        assert_eq!(marked(&pool, &base).await?.len(), 2);

        // The kept one is begun as well before the next window
        begin().await?;
        mark(&pool, &base, says, 1).await?;
        sweep_window(&pool, &base, &mut sweep, 100).await?;
        assert_eq!(sweep.deleted, 1);
        assert_eq!(marked(&pool, &base).await?.len(), 3);
        Ok(())
    })
    .await
}

/// The sweep stops when its time is up, and the run copies a batch all the same: a base whose marks come faster than a
/// sweep looks at them would never copy otherwise. The followed mark is the oldest, so the first batch takes it.
#[tokio::test]
async fn a_run_copies_a_batch_even_when_the_sweep_ran_out_of_time() -> anyhow::Result<()> {
    with_walked_base("provenance-sweep-budget", 1, |pool, base| async move {
        let [_, c1, _] = base.chunks;
        let (says, row) = base.pairs[0];
        add_evidence(&pool, &base, says, c1).await?;
        mark(&pool, &base, Uuid::now_v7(), 3 * MARK_CLEANUP_WINDOW).await?;
        let end = copy_rest(&pool, base.kb, 1, Duration::ZERO, CopyRun::Continuation).await;
        assert_eq!(end, ProvenanceCopy::More);
        assert!(evidence_chunks(&pool, row).await?.contains(&c1));
        // One window went with the sweep (the followed mark is in it) and one with the batch's own cleanup
        let left = marked(&pool, &base).await?.len() as i64;
        assert_eq!(left, MARK_CLEANUP_WINDOW + 1);
        Ok(())
    })
    .await
}

/// A run in which the walk ends sweeps before its next batch, so marks from before the walk's end are not read one by
/// one. The batch that ends the walk takes no mark, the sweep leaves one of the five, a second batch takes it.
#[tokio::test]
async fn a_run_that_ends_the_walk_sweeps_before_its_next_batch() -> anyhow::Result<()> {
    with_walked_base("provenance-sweep-walk", 1, |pool, base| async move {
        let [_, c1, _] = base.chunks;
        let (says, row) = base.pairs[0];
        add_evidence(&pool, &base, says, c1).await?;
        mark(&pool, &base, says, 4).await?;
        sqlx::query("UPDATE typed_provenance_walks SET completed_at = NULL WHERE kb_id = $1")
            .bind(base.kb)
            .execute(&pool)
            .await?;
        let batches = AtomicUsize::new(0);
        copy_provenance_within(&pool, base.kb, 1, None, CopyRun::Continuation, || {
            batches.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        })
        .await?;
        assert_eq!(batches.load(Ordering::SeqCst), 2);
        assert!(evidence_chunks(&pool, row).await?.contains(&c1));
        assert!(marked(&pool, &base).await?.is_empty());
        Ok(())
    })
    .await
}

/// A continuation gives the base to a queued recompute before it sweeps; a base another run holds is not swept; a
/// base that still walks keeps its marks.
#[tokio::test]
async fn the_sweep_stops_for_a_recompute_a_busy_base_and_an_unfinished_walk() -> anyhow::Result<()>
{
    with_walked_base("provenance-sweep-stops", 1, |pool, base| async move {
        mark(&pool, &base, Uuid::now_v7(), 2).await?;
        let sweep = |run| {
            let (pool, kb) = (pool.clone(), base.kb);
            async move {
                sweep_before_copy(&pool, kb, 100, run, &mut MarkSweep::default(), || false).await
            }
        };

        let mut holder = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('typed_materialize'), hashtext($1))")
            .bind(base.kb.to_string())
            .execute(&mut *holder)
            .await?;
        assert_eq!(sweep(CopyRun::Continuation).await?, SweepEnd::Busy);
        holder.rollback().await?;

        let payload = serde_json::json!({ "kb_id": base.kb });
        crate::jobs::enqueue(&pool, crate::phrase_bindings::MATERIALIZE_KIND, payload).await?;
        assert_eq!(sweep(CopyRun::Continuation).await?, SweepEnd::Yielded);

        sqlx::query("UPDATE typed_provenance_walks SET completed_at = NULL WHERE kb_id = $1")
            .bind(base.kb)
            .execute(&pool)
            .await?;
        assert_eq!(sweep(CopyRun::AfterRecompute).await?, SweepEnd::Walking);
        assert_eq!(
            marked(&pool, &base).await?.len(),
            2,
            "no mark was touched so far"
        );

        sqlx::query("UPDATE typed_provenance_walks SET completed_at = now() WHERE kb_id = $1")
            .bind(base.kb)
            .execute(&pool)
            .await?;
        assert_eq!(sweep(CopyRun::AfterRecompute).await?, SweepEnd::Swept);
        assert!(marked(&pool, &base).await?.is_empty());
        Ok(())
    })
    .await
}

/// Two writers add evidence to the same statements while one run sweeps three marks at a time and another copies one
/// typed row at a time, each taking the base whenever it is free. In the end every typed row holds all evidence of its
/// statement: no deleted mark was the only trace of an evidence row.
#[tokio::test]
async fn no_evidence_is_lost_while_writers_sweeps_and_copies_overlap() -> anyhow::Result<()> {
    with_walked_base("provenance-sweep-overlap", 6, |pool, base| async move {
        let chunks: Vec<Uuid> = sqlx::query_scalar(
            "INSERT INTO chunks(id,kb_id,document_id,seq,text)
             SELECT gen_random_uuid(), $1, $2, 100 + g, 'v' FROM generate_series(1, 80) g
             RETURNING id",
        )
        .bind(base.kb)
        .bind(base.doc)
        .fetch_all(&pool)
        .await?;
        let writing = AtomicUsize::new(2);
        let swept = AtomicUsize::new(0);
        let writer = |first: usize| {
            let (pool, base, chunks, writing) = (&pool, &base, &chunks, &writing);
            async move {
                let mut done = Ok(());
                'chunks: for chunk in chunks.iter().skip(first).step_by(2) {
                    for (says, _) in &base.pairs {
                        done = add_evidence(pool, base, *says, *chunk).await;
                        if done.is_err() {
                            break 'chunks;
                        }
                    }
                }
                writing.fetch_sub(1, Ordering::SeqCst);
                done
            }
        };
        let sweeper = async {
            while writing.load(Ordering::SeqCst) > 0 {
                let mut sweep = MarkSweep::default();
                let run = CopyRun::AfterRecompute;
                sweep_before_copy(&pool, base.kb, 3, run, &mut sweep, || false).await?;
                swept.fetch_add(sweep.deleted as usize, Ordering::SeqCst);
                tokio::task::yield_now().await;
            }
            anyhow::Ok(())
        };
        let copier = async {
            while writing.load(Ordering::SeqCst) > 0 {
                let mut tx = pool.begin().await?;
                if try_lock_base(&mut tx, base.kb).await? {
                    copy_step(&mut tx, base.kb, 1, &mut 0, || async { Ok(()) }).await?;
                }
                tx.commit().await?;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            anyhow::Ok(())
        };
        let (one, two, sweeps, copies) = tokio::join!(writer(0), writer(1), sweeper, copier);
        one.and(two).and(sweeps).and(copies)?;
        assert!(
            swept.load(Ordering::SeqCst) > 0,
            "the sweep met second marks"
        );

        copy_provenance(&pool, base.kb, 2_000).await?;
        for (says, row) in &base.pairs {
            let held = evidence_chunks(&pool, *row).await?;
            assert_eq!(held, evidence_chunks(&pool, *says).await?);
            assert_eq!(held.len(), 81);
        }
        assert!(marked(&pool, &base).await?.is_empty());
        Ok(())
    })
    .await
}
