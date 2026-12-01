# RC-020 · A restore finds its facts by key

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Restoring a deleted document (`documents::restore_tx`) revives the facts its delete voided. A push
that names a tombstoned document goes through the same restore. The restore first locks the row of
the document's source `FOR UPDATE` (the lock order RSS hydration needs: source, then document), and
holds it until it commits.

The statement that revives the facts had no condition the planner could use an index for: its
`WHERE` was `invalidated_at IS NOT NULL AND ((id = ANY($1) AND …) OR (id, invalidated_at) IN
(SELECT … unnest(…)))`, an `OR` with a subquery on one side. PostgreSQL answered it with a
sequential scan of `facts`, every base's rows.

On the internal cluster on 2026-12-01 (re.64, `facts` 17.9 million rows, 4.1 GB):

- `EXPLAIN` of the statement: `Seq Scan on facts`, cost 900,169. In the slow-statement log of
  15:28–15:40 UTC it ran 8 times, 22.1 s on average, 29.5 s at most; live samples showed it at 7 to
  57 s.
- Every api and statements push starts by inserting its run into `source_sync_runs`, whose foreign
  key needs a key share lock on the source row. While a restore held that row, every push to the
  same source waited: 36 such inserts in the same 12 minutes took 21.8 s on average and 30.0 s at
  most, and up to 12 waited at once, the oldest for 47.5 s.
- The caller gives one pushed item 30 seconds and does not retry a timeout. Its coverage mirror
  counts a test report as mirrored only when no item failed, so for the largest repository no
  report was ever mirrored whole: 15 parts in 37 minutes, each with 1 to 8 failed items.

## Decision

**The statement names every fact it may revive, so the rows are found by primary key.**

`REVIVE_FACTS_SQL` adds `id = ANY($5)`, where `$5` is the delete's own list and the shared list
together. The two conditions that decide whether a candidate is revived (voided at the delete's
time, or at the time the delete it is shared with left) are unchanged, so the same rows are
revived as before.

Before the update, the restore locks its candidates `FOR UPDATE` in id order, after its timeline
locks, as `temporal::conflicts` does. With the key lookup the update locks rows in the order the
plan visits them (the candidate list's order, or the table's order for a bitmap scan), so two
restores of documents in different sources that share facts could take them in opposite orders and
deadlock. A sequential scan visited them in one order.

The lock on the source row stays as it is. With the scan gone a restore holds it for the time its
own rows take, not for the size of the store.

## Consequences

- On the cluster the same statement with the added condition plans as a nested loop over
  `facts_pkey`, cost 17 (read with `EXPLAIN`, not run).
- A plan test seeds 200,000 facts, a tenth of them voided, and fails when the statement reads more
  than 100 of them; without the added condition it reads all 20,003 voided ones.
- A restore of a document with very many facts still holds its source's row for as long as it
  runs, and pushes to that source still wait for it. Taking the source row with a weaker lock, or
  only for RSS sources, was left out: a push also writes the source row at the end
  (`finish_sync`), so a weaker lock alone would move the wait, and the order of deletes within one
  source would change.
- The delete path was not looked at for the same pattern.
