# RC-015 · A typed row copies its provenance in batches

> re:cinq fork only. Status: proposed, revised by [RC-019](RC-019-the-provenance-copy-commits-batch-by-batch.md) (the batches now commit after the recompute). Upstream: not yet proposed.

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

**What is copied, and when it becomes visible, is unchanged; the copy runs a batch of typed rows per
statement.** `copy_provenance` walks the base's live typed rows by id, 2,000 at a time, inside the
recompute's transaction, where the two whole-base statements stood. A batch reads its sources and
their evidence through their keys, so it needs no join over the whole base and no temporary file.

Two earlier shapes were dropped:

- **Copying from live chunks only** changed more than the volume: the review queue
  (`review::unconfirmed_fact`) and the `described_evidence` check of the timelines read a typed row's
  own evidence.
- **Committing each batch after the recompute** let a row be visible, and reconciled, before its
  evidence arrived, let an overlapping run retire a row before its batch, and lost the run's outcome
  when a batch failed.

## Consequences

- The first run on a base that has not been copied since #125 still writes the whole backlog in one
  transaction: on `re-cinq/lore-security` an estimated 6.6 million evidence rows. It no longer needs
  temporary files for it, and with compressed WAL and rarer checkpoints (re-cinq/utopia#136) it writes
  far less WAL. If that run fails, it starts over.
- No migration.
