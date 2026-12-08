# RC-024 · An unfinished cleanup goes on in a task

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Since RC-022 a cleanup request deletes what its budget allows and answers `more` when documents
are still marked missing; "a caller that wants the rest calls again".

On the internal cluster on 2026-12-02 (re.67):

- The requests no longer time out: three cleanups ran after 10:05 UTC and deleted 70 documents,
  about 2 seconds a document.
- The caller that marks the documents only calls the cleanup after a test report that dropped
  something. The source `test-coverage` of the largest repository holds 17,497 marked documents,
  the old items of tests whose items were renamed once (created 27 Nov to 1 Dec; nothing was
  marked after the reports stopped at 10:16 UTC). No further report has to drop anything, so no
  one calls again, and at about 20 documents a call the backlog would need some 875 calls.
- The facts of a marked document stand until it is deleted, so the graph keeps the old items
  beside the new ones for as long as the backlog stands.

## Decision

**A cleanup that leaves documents behind queues a task that goes on until none is marked.**

- When a request's batch ends with `more`, it queues one `cleanup_missing` task for the source
  (not a second one while one is queued). The reply is unchanged.
- A run of the task is one batch like the request's (same budget and size, deletes by the
  engine), and it queues the next run while documents are still marked. Before it says that none
  is left it looks once more, so documents marked while it ran are not missed.
- A cleanup deletes a document only while it is still marked missing under the source, decided
  inside the delete's transaction (`documents::delete_marked_missing`). A document a push or sync
  found again after the batch listed it is left alone, and so is one another run deleted first,
  so two runs of one source that overlap do not fail each other.
- A push that restores a document from the trash clears its missing mark in the restore's own
  transaction (`restore_queueing_reattest`), so a cleanup running beside the push never finds it
  live and still marked.
- A run that deletes nothing while documents are left fails, so the task's bounded retries apply
  and a source that cannot be cleaned shows as a failed task.

## Consequences

- A backlog drains without its caller: 17,497 documents at about 2 seconds each is about ten
  hours of one worker slot, in runs of 45 seconds.
- The task takes a regular worker slot and competes with the other tasks of its priority; it was
  not given a lane of its own.
- Each run ends with the batch's derivation run (bounded at 60 seconds, RC-022) and leaves one
  `reattest_facts` task per deleted document with facts.
- A task whose source or base is gone fails its three attempts and stays as failed.

## Amendments

- 2026-12-08: [RC-037](RC-037-a-cleanup-queues-its-derivation-run.md). A run ends by queuing one `materialize_inferences` run of the base instead of running the derivation itself. ([validated by a_cleanup_left_unfinished_goes_on_in_a_task](crates/utopia-server/src/api/sources_cleanup_tests.rs#L450))
