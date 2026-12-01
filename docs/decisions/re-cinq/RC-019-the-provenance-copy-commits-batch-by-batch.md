# RC-019 · The provenance copy commits batch by batch

> re:cinq fork only. Status: proposed. Upstream: not yet proposed. Revises
> [RC-015](RC-015-a-typed-row-copies-its-provenance-in-batches.md).

## Context

RC-015 split the whole-base copy of evidence and role words into batches of 2,000 typed rows, but
kept every batch inside the recompute's transaction. On the internal cluster that transaction then
stayed open for about an hour on `re-cinq/lore-security`. Every evidence row it inserted took a key
share lock on its typed row, its chunk and its document through the foreign keys of
`fact_evidence`, and held it until commit. Anything that locks one of those rows `FOR UPDATE` waited
for the whole run:

- 2026-12-01 08:31–10:57 CET: closing statements (`close_superseded`) waited behind it; re-cinq/utopia#141
  (RC-018) took statements out of that conflict.
- 2026-12-01 12:32–13:33 CET, on re.63 with #141: re-pushing a document
  (`replace_content_and_enqueue_processing`, `SELECT … FROM documents … FOR UPDATE`) waited behind it.
  22 sessions waited for 16 minutes, the pool filled up, no job finished for 19 minutes and the API
  answered 500 until the transaction was ended by hand.

The same transaction also kept one snapshot open for the hour, which holds back vacuum for the whole
database.

## Decision

**The rows a run writes get their evidence inside the run; every other row of the base gets what it
lacks after the run commits, one transaction per batch.**

- `materialize_in_tx` copies evidence and role words onto the rows it wrote this run (newly created,
  merged and implied), so they commit, and are reconciled, together with their evidence.
- After commit and reconciliation, `copy_provenance` walks the base's live typed rows by id, 2,000
  at a time, each batch in its own transaction. A lock is held for one batch.
- Each batch first waits for the base's `typed_materialize` advisory lock, before it touches a row,
  so no recompute runs during a batch, and a batch waiting for one holds no row lock. The copy does
  not stop when another run holds the base: a row it walked past can gain evidence meanwhile, and
  only a copy that walks the whole base is sure to reach it (Codex round 1).
- Whether a typed row is described from a picture (`temporal::DESCRIBED`, ADR 0040) is read from
  the statements behind it, for rows a rule implied too, not from the copy on the row. A row the copy
  has not reached yet reads the same during reconciliation (Codex round 1).

RC-015 dropped "committing each batch after the recompute" for three reasons. Each is answered by the
split above:

- *A row visible, and reconciled, before its evidence.* A row the run writes gets its evidence in the
  run, as before. A row the copy reaches later existed before the run and was already visible; it only
  catches up on evidence its statements gained since (for example a mirrored document's new version).
  Until that batch commits it shows the evidence it had.
- *An overlapping run retiring a row before its batch.* A batch holds the base's advisory lock, so no
  recompute runs during it, and it checks every row to be live again (as before).
- *The run's outcome lost when a batch fails.* The recompute and its reconciliation have committed
  before the copy starts. A failed copy does not undo them: the job records the run's outcome as
  before and then fails with `provenance_pending`, so it is retried for the rest (Codex round 1). A
  copied batch stays copied, and the retry skips what is there.

## Consequences

- The backlog of a base that has not been copied since #125 is written in many short transactions
  instead of one. A failure no longer rolls it all back, so the copy converges across runs.
- A recompute holds row locks only for the rows it writes and their evidence. Locks the copy takes
  last one batch.
- While a copy batch runs, a recompute that tries the lock (`try_materialize`) is deferred for ten
  seconds, as when another recompute runs.
- No migration.
