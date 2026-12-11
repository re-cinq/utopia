# RC-050 · A deletion releases its source before narrowing

> re:cinq fork only. Status: proposed 2026-12-10. Upstream: to be proposed as an issue first.

## Context

RC-010 took the recompute of attestations out of the transaction that locks a document's `sources` row. RC-026 then added the narrowing, `witnesses_that_can_move_tx`, which picks the facts whose witness a delete or a restore can move, and it ran in that same transaction.

On the internal cluster on 2026-12-09 a cleanup of missing documents was deleting them one after another. In 25 samples of the lock queue, every time a push's `start_run` or `finish_sync` waited, the transaction at the head of the queue was running the narrowing, open for up to 21 seconds. In 24 minutes `pg_stat_statements` counted 48 minutes spent in those two statements, which read almost nothing from disk.

## Decision

**The narrowing leaves the transaction that holds the source row.** A delete, and a restore that narrows, queue one `narrow_reattest` task in the same commit, holding the document, the cited facts, the facts voided or revived, and whether a derivation is owed. They queue no `reattest_facts` themselves. ([validated by a_cleanup_delete_queues_one_narrowing_and_no_recompute](crates/utopia-store/tests/store/a_delete_narrows_after_its_source.rs#L174), [validated by a_cleanup_delete_that_voids_a_fact_queues_it_as_always_and_owes_a_derivation](crates/utopia-store/tests/store/a_delete_narrows_after_its_source.rs#L213), [validated by a_push_restore_queues_one_narrowing_and_no_recompute](crates/utopia-store/tests/store/a_delete_narrows_after_its_source.rs#L249))

**The task narrows in a transaction of its own.** It locks the facts' timelines, as the delete did, narrows, and queues the `reattest_facts` task the single transaction used to queue. It never locks a `sources` row. ([validated by the_narrowing_queues_the_recompute_the_single_transaction_queued](crates/utopia-store/tests/store/a_delete_narrows_after_its_source.rs#L317), [validated by a_narrowing_finishes_while_another_connection_holds_the_source_row](crates/utopia-store/tests/store/a_delete_narrows_after_its_source.rs#L341))

**The lists travel in the task.** The cited facts are read while the document's evidence is still there, so a purge between the delete and the narrowing loses no recompute. ([validated by a_purge_between_the_delete_and_the_narrowing_still_queues_the_recompute](crates/utopia-store/tests/store/a_delete_narrows_after_its_source.rs#L380))

**A caller that settles runs both steps after its commit.** `delete` and `restore` narrow, recompute and remove both tasks before they return, so attestations are as current as before. ([validated by a_person_s_delete_and_undo_return_attested_with_no_task_left](crates/utopia-store/tests/store/a_delete_narrows_after_its_source.rs#L406))

**A restore whose content or date changes is unchanged.** It queues the recompute of every touched fact directly, as before. ([validated by a_push_restore_with_new_content_queues_the_recompute_and_no_narrowing](crates/utopia-store/tests/store/a_delete_narrows_after_its_source.rs#L286))

## Consequences

- A push waits on a deletion for the invalidation only, no longer for the narrowing.
- A cleanup's or a push restore's recompute now takes two worker passes, the narrowing and then the recompute, so a fact can carry the date of evidence just deleted for one pass longer than under RC-010.
- `narrow_reattest` is claimed in lane 2 with `reattest_facts`, and counts toward the same limit of four at a time (RC-040): a cleanup queues one narrowing per deleted document, and without the limit they could fill every regular slot while they wait on one another's timelines. ([validated by reattest_runs_a_few_at_a_time_and_other_work_takes_the_free_slots](crates/utopia-store/tests/reattest_runs_a_few_at_a_time.rs#L13))
- A push still waits on a narrowing when a second delete of the same source invalidates a fact the narrowing holds `FOR SHARE`: that delete holds the source row while it waits. It waited the same way before, for the whole narrowing inside the delete; now only when two deleted documents share a fact.
- An image rolled back to a release before this one does not know `narrow_reattest`: the tasks still queued then fail after their attempts and their recompute is lost. Let the queue drain of `narrow_reattest` before such a rollback.
- `delete` and `restore` may narrow twice when a worker claims the task between the commit and the caller's own narrowing. The recompute only writes values that differ, so this costs time, not correctness.
- The waiting `reattest_facts` task a narrowing leaves its facts to (RC-027) is held until the narrowing's commit, where it was held until the push's. The test that held a push open to prove no worker claims it in between is removed; the narrowing has no step a test can hold open.
