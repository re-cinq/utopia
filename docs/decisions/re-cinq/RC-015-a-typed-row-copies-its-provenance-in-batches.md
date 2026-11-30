# RC-015 · A typed row copies its provenance in batches

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

[0070](../0070-a-role-word-speaks-while-its-chunk-is-live.md) decision 4 (upstream #1544, carried in
re-cinq/utopia#125 on 2026-11-29) has `materialize` copy onto every live typed row, on every run, the
evidence and role words of its source statements that the row does not have yet. Before that, a row
took them only when it was created.

The copy ran as two statements for a whole base, inside the recompute's transaction. In a base of
mirrored statements every statement carries evidence on every superseded version of its document, so
the first run after #125 had to copy the history of the whole base at once. On the internal cluster
the recompute of `re-cinq/lore-security` did not finish once after 2026-11-29 03:34 UTC. A sample of
270 of its 2.17 million live typed rows lacked 818 evidence rows, 660 of them on superseded chunks:
about 6.6 million rows for the base, 80% of them history. On 2026-11-30 the copy filled the database
volume twice, once with temporary files (80 GiB) and once with WAL (160 GiB), and every failure rolled
the whole recompute back, so the next run started over with more to copy.

## Decision

**What is copied is unchanged; how it is copied changes.** `copy_provenance` runs after the recompute
commits, a batch of 2,000 live typed rows per transaction, keyed by id, and commits each batch. A
failure keeps what earlier batches copied, and the next run continues. Running it twice copies nothing
twice.

**The timelines are reconciled even when a batch fails.** A retry finds the rows already written and
would not reconcile them, so `materialize` and `try_materialize` reconcile first and return the batch's
failure afterwards.

A first version of this record copied from live chunks only. That changed more than the volume: the
review queue (`review::unconfirmed_fact`) and the `described_evidence` check of the timelines read a
typed row's own evidence, so a row typed after its chunks were superseded would have left the queue,
and an implied row could have closed an older one instead of raising a conflict. The copy keeps every
chunk.

## Consequences

- The first run on a base that has not been copied since #125 writes the whole backlog, a batch at a
  time: on `re-cinq/lore-security` an estimated 6.6 million evidence rows.
- Between the recompute's commit and its row's batch a newly created typed row has no evidence for a
  moment.
- If a batch fails, the rows of the later batches are reconciled without their copied evidence; the
  next run copies it.
- No migration.
