# RC-023 · An unfinished cleanup goes on in a task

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
  engine), and it queues the next run while documents are still marked. Runs of one source follow
  each other; they do not overlap unless a request arrives meanwhile, which a delete of an already
  deleted document survives (the batch stops with the error and the task is retried).

## Consequences

- A backlog drains without its caller: 17,497 documents at about 2 seconds each is about ten
  hours of one worker slot, in runs of 45 seconds.
- The task takes a regular worker slot and competes with the other tasks of its priority; it was
  not given a lane of its own.
- Each run ends with the batch's derivation run (bounded at 60 seconds, RC-022) and leaves one
  `reattest_facts` task per deleted document with facts.
- A task whose source or base is gone fails its three attempts and stays as failed.
