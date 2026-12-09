# RC-045 · The provenance copy reads only the rows that changed

> re:cinq fork only. Status: proposed. Upstream: not yet proposed. Revises
> [RC-019](RC-019-the-provenance-copy-commits-batch-by-batch.md).

## Context

After every `materialize_typed` recompute, RC-019's copy walked every live typed row of the base,
2,000 per batch, each batch its own transaction holding the base's `typed_materialize` lock, and
inserted the evidence and role words each row lacked from its source statements. Measured read-only
on the internal cluster on 2026-12-09 (Utopia re.84): `re-cinq/lore-security` holds about 3.2 million
typed rows, a batch took 10–25 s and a pass 4–10 hours, even when only a few statements had gained
evidence. While a batch runs, every other `materialize_typed` job of the base finds the lock taken and
is deferred for ten seconds; a pass that a recompute interrupted started again from the first row.
The reads land on `fact_evidence` (183 million rows, 21 GB heap), on the same disk the trace reads
and context search wait on.

A row only needs a copy when one of its source statements gained an evidence row or a role word
after the row's last copy, or when the row gained a source. Both are inserts, and inserts can be
recorded as they happen.

## Decision

**A fact that gains an evidence row or a role word, and the source of a typed row that gains a
source, is marked in `provenance_marks` (migration 9026) by a statement-level trigger, in the
writer's transaction. After a recompute, the copy reads the oldest marks of the base, a batch at a
time, and copies only onto the live typed rows that follow the marked statements, through their
`typed_fact_sources` and `implied_fact_sources` links.** ([validated by a_row_whose_statement_gained_evidence_or_a_role_word_gets_it_from_the_copy](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L124), [the_provenance_copy_holds_no_lock_between_its_batches](crates/utopia-store/src/materialize_provenance_tests.rs#L146))

**A batch of the copy reads the typed rows that follow its marks and none of the base's other typed
rows.** ([validated by an_untouched_typed_row_is_not_read_by_the_copy](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L174))

**A batch deletes exactly the marks it read, by their sequence value, in the transaction that
copied for them. A mark it did not read stays for the next copy, even one with a lower sequence
value that commits while the batch runs.** ([validated by a_mark_written_while_a_batch_runs_is_not_lost](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L227))

**Marks exist only from migration 9026 on, so a base walks every live typed row once, as RC-019 did,
before it copies by marks. The walk stores the last row a committed batch covered
(`typed_provenance_walks`), so a walk stopped by a busy base goes on from there; the batch that finds
no row left records that the walk is finished.** ([validated by a_base_without_a_finished_walk_walks_once_and_goes_on_where_it_stopped](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L277), [a_typed_row_copies_its_statements_evidence_in_batches](crates/utopia-store/src/materialize_provenance_tests.rs#L8))

RC-019 holds otherwise: the rows a run writes get their copy inside the run, every batch is its own
transaction, tries the base's lock first and stops (`Busy`) instead of waiting.

Why these choices:

- *Every fact is marked, not only statements.* A typed row is marked when the copy gives it
  evidence, so a row that follows a typed row would be reached in the same run. Today's rules imply
  rows only from open statements and entities, so these marks find no row; they cost one key lookup
  each and keep the copy right if that changes.
- *Gaining a source marks the source.* A timeline correction (`temporal::copy_materialization_links`)
  and a merge (`resolution`) give a new row the sources of an old one and copy the old row's
  evidence. A batch that copied onto the old row while that transaction ran is not seen by it, and
  the walk that used to repair this is gone; the mark written with the new link brings the copy.
- *Exact sequence values, not `seq <= max`.* Identity values are taken at insert and commit later,
  in any order. A mark with a lower value than one a batch read can commit after the batch's copy
  read the evidence: `seq <= max` would delete it with nothing copied.
- *Marks are append-only, one per insert statement and fact,* not one row per statement kept by
  upsert. An upsert locks the row it updates, so two writers marking the same statements in
  different orders could deadlock, and a writer would wait on the copy's delete. A statement marked
  twice is looked up twice; its copy is skipped the second time.
- *The trigger looks each fact up in a `LATERAL` subquery with `LIMIT`.* PL/pgSQL plans the
  statement once per connection, with the size of the first call's transition table; written as
  `IN (SELECT … FROM new_rows)` it was planned as a hash join over all of `facts` and kept that plan
  for every later insert on the connection (seen in the read test).
- *A walk's first batch deletes the base's marks.* Their evidence was committed before the walk
  started, so every batch of the walk sees it.

Queued jobs of one base are already one: every caller queues `materialize_typed` through
`enqueue_unless_queued` or `enqueue_queued_once_tx`, which find a queued twin by payload
ignoring `deferred_since`, so a deferred job absorbs new ones. Nothing is added for that. ([validated by a_materialize_enqueue_is_absorbed_by_a_deferred_job_queued_for_the_same_base](crates/utopia-store/src/jobs_claim_tests.rs#L616), [a_queued_once_enqueue_returns_the_id_of_a_deferred_queued_job_of_the_same_base](crates/utopia-store/src/jobs_claim_tests.rs#L709))

## Consequences

- After its one walk, a recompute's copy reads the marks written since the last copy and a few key
  lookups per marked statement, not every typed row of the base. The walk runs once per base after
  the deploy; on `re-cinq/lore-security` that is one more pass of 4–10 hours, resumable across
  interruptions.
- Every insert statement on `fact_evidence`, `statement_qualifiers`, `typed_fact_sources` and
  `implied_fact_sources` runs one more trigger statement: one key lookup on `facts` per distinct
  fact inserted and one row in `provenance_marks` (with its key-share check on the base's
  `knowledge_bases` row). No model call.
- Marks of a base whose recompute never runs (a base without bindings and without pushed documents)
  stay until one runs or the base is deleted (the marks go with it).
- Evidence deleted from a typed row on purpose (a merge retraction deletes what the merge copied)
  is no longer copied back by the next walk; only a new mark brings a copy.
- Migration 9026: two tables and four triggers.
