# RC-019 · The provenance copy commits batch by batch

> re:cinq fork only. Status: proposed. Upstream: not yet proposed. Revises
> [RC-015](RC-015-a-typed-row-copies-its-provenance-in-batches.md). Revised by
> [RC-045](RC-045-the-provenance-copy-reads-only-the-rows-that-changed.md): after one full walk per
> base, the copy reads only the typed rows that follow statements marked since the last copy.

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
- Each batch first tries the base's `typed_materialize` advisory lock, before it touches a row, so
  no recompute runs during a batch. When another run holds the base, the copy stops and gives its
  connection back instead of waiting with it ([0051](../0051-a-human-phrase-decision-carries-its-materialization-work.md)).
  A row it walked past can gain evidence meanwhile, so a copy that did not walk the whole base is run
  again: the `materialize_typed` job parks for ten seconds as when a recompute is busy, and the
  phrase alignment queues such a job (Codex rounds 1 and 2).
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
  before the copy starts. A busy or failed copy does not undo them: the job records the run's
  outcome as before and then parks (busy) or fails (a failed batch, within the job's budget), so it
  comes back for the rest (Codex round 1). A copied batch stays copied, and the retry skips what is
  there.

## Consequences

- The backlog of a base that has not been copied since #125 is written in many short transactions
  instead of one. A failure no longer rolls it all back, so the copy converges across runs.
- A recompute holds row locks only for the rows it writes and their evidence. Locks the copy takes
  last one batch.
- While a copy batch runs, a recompute that tries the lock (`try_materialize`) is deferred for ten
  seconds, as when another recompute runs. A retried job runs the recompute again before its copy;
  with nothing due that is the cost of a busy recompute today.
- Until the copy reaches a row, the row holds only the evidence it had. Two readings still go by a
  typed row's own evidence: deleting a document voids a typed row whose own evidence came only from
  it, and an `as_of` read of a predecessor replaced by reconciliation shows what it had then. Both
  windows existed before (between a re-push and the next recompute) and are now as long as the copy
  takes; tracked in re-cinq/lore-security#3810.
- No migration.
