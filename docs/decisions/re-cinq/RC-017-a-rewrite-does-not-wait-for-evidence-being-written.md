# RC-017 · A rewrite does not wait for evidence being written

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Every rewrite of a fact row (closing it, stating or correcting its end, rehoming it, deciding a
conflict, reconciling a timeline) first locked the row `FOR UPDATE`. `FOR UPDATE` also conflicts with
the `FOR KEY SHARE` that a foreign key check takes on the referenced row, so a rewrite waited for every
open transaction that had written a child row (evidence, role words, sources) for that fact.

Since [RC-015](RC-015-a-typed-row-copies-its-provenance-in-batches.md) a `materialize` run copies
evidence and role words onto every live typed row of its base inside the recompute's transaction. On
a large base that transaction holds `FOR KEY SHARE` on every typed row for hours. Measured read-only on
the internal cluster on 2026-12-01 at 09:35 UTC: one recompute of `re-cinq/lore-security` had been open
for 2 h 03 min, 27 connections waited behind it for up to 55 minutes (closing rows during extraction),
the worker's pool reported 3,885 `pool timed out while waiting for an open connection` in 30 minutes,
and `extract_statements` finished 320 jobs an hour while 1,505 arrived.

## Decision

**A rewrite locks its row `FOR NO KEY UPDATE`.** Every row lock on `facts` in `temporal` (and the pair
lock in `temporal::conflicts`) uses it. A rewrite changes neither `id` nor `kb_id` (the only key
columns of `facts`) and deletes no row, so it never needs the stronger lock.

What the stronger lock gave stays:

- Two rewrites of the same row still exclude each other: `FOR NO KEY UPDATE` conflicts with itself.
- `graph::add_evidence` locks the row `FOR SHARE`, which conflicts with `FOR NO KEY UPDATE`, so it
  still waits for a rewrite in progress and then follows `supersedes` to the live row.
- `documents::replace_chunks` made the same choice for documents for the same reason.

## Consequences

- A rewrite no longer waits for a recompute's provenance copy. If the copy's transaction writes
  evidence onto a row that a rewrite voided in the meantime, that evidence stays on the voided row and
  the correction row lacks it until the next `materialize` run of the base, which copies missing
  evidence from the row's source statements again (0070 decision 4). Before, the rewrite waited and
  carried it over itself.
- Test: `a_rewrite_does_not_wait_for_evidence_being_written` (store tests).
- No migration.
