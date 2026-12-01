# RC-017 · Closing a statement does not wait for a recompute

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Every rewrite of a fact row (closing it, stating its end) first locked the row `FOR UPDATE`.
`FOR UPDATE` also conflicts with the `FOR KEY SHARE` that a foreign key check takes on the referenced
row, so a rewrite waited for every open transaction that had written a row referring to that fact.

A `materialize` run links its typed rows to their statements, and copies evidence onto them, inside
one transaction ([RC-015](RC-015-a-typed-row-copies-its-provenance-in-batches.md)). On a large base
that transaction holds `FOR KEY SHARE` on the statements it links for hours. Measured read-only on the
internal cluster on 2026-12-01 at 09:35 UTC: one recompute of `re-cinq/lore-security` had been open
for 2 h 03 min; 27 connections waited behind it for up to 55 minutes, every one of them closing a
statement (`open` layer) that its source stopped stating (`unconfirmed`, RC-004); the worker's pool
reported 3,885 `pool timed out while waiting for an open connection` in 30 minutes; and
`extract_statements` finished 320 jobs an hour while 1,505 arrived.

## Decision

**A rewrite locks a statement `FOR NO KEY UPDATE`; a typed row keeps `FOR UPDATE`.**
`temporal::rewrite_lock` reads the row's `layer` (it never changes) and `close_superseded` and
`rewrite_end_tx` take the lock it names.

- A rewrite changes neither `id` nor `kb_id` (the only key columns of `facts`) and deletes no row,
  so `FOR NO KEY UPDATE` is enough, and two rewrites of one row still exclude each other.
- A recompute never writes a statement, so it never waits for that lock in turn: no deadlock.
- A typed row stays on `FOR UPDATE`. A recompute writes typed rows (witness sync) after it took
  `FOR KEY SHARE` on them; a rewrite holding one typed row and waiting for another could otherwise
  deadlock with it. Every other lock on `facts` in `temporal` stays as it was.
- Writers of evidence onto a statement outside a recompute lock it `FOR SHARE` first.
  `graph::add_evidence` did already and waits for a close in progress. `pushed_memo::carry_over`
  now locks the statements it reuses `FOR SHARE SKIP LOCKED` and reuses only those it locked and
  found live: a statement being closed or moved by an entity merge is written anew by the
  extraction instead, and the carry-over never waits while it holds another statement's lock.

## Consequences

- Closing statements no longer queues behind a recompute of the same base.
- A recompute that links a statement a close voided meanwhile keeps the link on the voided
  statement; the next `materialize` run removes sources whose statement is dead (step 1), as for any
  statement that dies.
- Test: `a_rewrite_does_not_wait_for_evidence_being_written` (store tests).
- No migration.
