# RC-077 · A statement is copied once however often it is marked

> re:cinq fork only. Status: proposed. Upstream: not yet proposed. Extends
> [RC-045](RC-045-the-provenance-copy-reads-only-the-rows-that-changed.md).

## Context

On 23 Dec 2026 the internal cluster held 79.3 million provenance marks (11 GB), all of one base, and the copy-only
continuation of RC-045 had queued itself again without a gap for eleven hours. Measured read-only:

- 88.5% of 20,000 marks spread over the whole range named a statement nothing follows. RC-045's cleanup looks at
  10,000 marks once per copy batch. It is fast (64.8 million marks in half an hour of database time), but the copy
  batch beside it takes 64 seconds on average and had taken up to 1.9 hours, so the cleanup hardly ran.
- The other 11.5%, about 9 million marks, are spread very unevenly: 118,414 of them in a second sample of a million
  marks named 26,454 statements, and 21,466 of these were named once. A statement gets a mark for each insert that
  brings it evidence, so the ones with the most evidence have the most marks: a mark drawn at random named a statement
  with 14,211 evidence rows on average (24 drawn), against 3 for an ordinary followed statement.
- A copy reads all evidence of every statement it takes. For 39 typed rows it checked 449,535 evidence rows and 51 were
  missing. The next mark of the same statement reads all of it again.

So the work grew with marks times evidence, and both grow with every push. RC-019, RC-045 and RC-061 made a batch and
a check cheaper; none of them stopped the same statement being read once per mark.

## Decision

**Before a run copies, it sweeps the base's marks, oldest first, 10,000 at a time and each window in its own transaction
under the locks of a copy batch. It deletes the marks whose fact nothing follows, and of the marks that name the same
statement it keeps the first.** The copy then takes each statement once. ([validated by a_statement_marked_many_times_keeps_one_mark](crates/utopia-store/src/materialize_provenance_sweep_tests.rs#L75), [a_run_reads_a_statement_once_however_often_it_is_marked](crates/utopia-store/src/materialize_provenance_sweep_tests.rs#L105))

**A second mark goes only if the kept one is still there and the copy has not begun it, read again in the transaction
that deletes.** Between two windows the lock is free, and another run may take the base and work off the kept mark; a
mark committed after that copy is the only trace of its evidence. A mark with `copied_to` set covered its first rows
before later evidence came, so it neither stands in for another mark nor goes itself. ([validated by a_mark_whose_kept_twin_another_run_consumed_stays](crates/utopia-store/src/materialize_provenance_sweep_tests.rs#L128), [a_mark_the_copy_has_begun_does_not_stand_in_for_a_later_one](crates/utopia-store/src/materialize_provenance_sweep_tests.rs#L163))

**The sweep takes at most half of the run's 60 seconds (`PROVENANCE_BUDGET`), and the run copies at least one batch
after it, whether or not marks are left to look at.** ([validated by a_run_copies_a_batch_even_when_the_sweep_ran_out_of_time](crates/utopia-store/src/materialize_provenance_sweep_tests.rs#L194))

**A run in which the base's walk ends sweeps before its next batch.** ([validated by a_run_that_ends_the_walk_sweeps_before_its_next_batch](crates/utopia-store/src/materialize_provenance_sweep_tests.rs#L214))

**A continuation gives the base to a queued recompute before every window. A base another run holds, and a base that
still walks, is not swept.** ([validated by the_sweep_stops_for_a_recompute_a_busy_base_and_an_unfinished_walk](crates/utopia-store/src/materialize_provenance_sweep_tests.rs#L241))

Why these choices:

- *Deleting a second mark loses nothing.* The sweep sees only committed marks, so the evidence behind a mark it deletes
  is committed too, and the kept mark's copy starts later and reads all evidence of the statement. Only copies and
  sweeps delete marks, and both hold the base's `typed_materialize` lock.
- *The run remembers the kept marks in memory.* Finding a statement's marks in the table needs an index on
  `(kb_id, statement_id)`. Building it on 79 million rows at startup would block every writer of evidence, and every
  insert would maintain it. A run remembers at most a million statements; one past that keeps its marks.
- *One mark per statement at write time* is what RC-045 decided against: an upsert locks the row, so two writers that
  mark the same statements in a different order can deadlock.
- *A run always copies.* A run that only swept while the sweep paid off would go through a backlog faster, but a base whose marks come faster than a sweep looks at them would never copy again. With half of the time
  each, a backlog of marks that all have followers copies at no less than about half of its old pace.
- *A new run starts at the oldest mark again,* and looks once more at the marks the last one kept. On the base above
  they may reach two million, about as many as a sweep can look at in its 30 seconds; the copy works them off from the
  oldest, so the sweep gets on again. A stored cursor would need a migration.

## Consequences

- Read-only on the cluster, the sweep's query took 0.05 s for 10,000 marks (0.14 s on average for RC-045's cleanup). At
  about 0.2 s a window with its deletes, 79 million marks are about 50 runs of sweeping, and the statements left are
  copied once each. The whole is expected to take hours and has not been measured.
- Another run may take the base between two windows, as between two batches. The copy after a recompute then ends as
  `Busy`, now also before its first batch. The other run copies after itself.
- Every copy of a base whose walk is done runs one more short transaction, also when no mark is there.
- The log says how many marks a sweep looked at and deleted (`provenance marks swept`).
- No migration, no new setting, no model call.
- Still open: a statement that gains one evidence row is read whole once more after every push. About 77% of all evidence
  rows on the internal cluster belong to deleted documents, which a restore may bring back (RC-007), and they are what
  makes these statements large.
