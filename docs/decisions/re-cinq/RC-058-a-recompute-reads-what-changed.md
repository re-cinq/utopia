# RC-058 · A recompute reads what changed

> re:cinq fork only. Status: proposed 2026-12-11. Upstream: not yet proposed.

## Context

A typed recompute (`materialize_typed`) runs, on every run, two steps over its whole base: the cleanup of the sources
that no longer hold (step 1) and the sync of every typed row's witness (step 3b). Both read every live typed row and its
sources, whatever changed since the last run.

Measured on the internal cluster on 2026-12-11 (re.99), base re-cinq/lore-security, 2.9 million live typed rows and
6.5 million open statements:

- Recomputes of the base ran one after another without a pause from 07:39 UTC on, each 35 to 60 minutes, while each
  wrote between a few hundred and a few thousand typed rows.
- In 70 minutes of samples of `pg_stat_activity` taken every 10 s, the recompute's statements were seen 184 times in the
  source cleanup, 103 times in the witness sync, 46 times reading the due statements and 16 times copying evidence. 83 %
  of the cleanup's and 92 % of the sync's samples waited on `DataFileRead`.
- One sync took 367 s to move the witness of 7,192 rows; one cleanup took 77 s.

A source holds, and a witness is right, as long as nothing they depend on changes. Those changes happen in a few places
and can be recorded as they happen, as RC-045 does for the provenance copy.

## Decision

**What a source or a witness depends on is recorded as a mark when it changes (migration 9031,
`typed_recompute_marks`).** Triggers write one mark per change, in the writer's transaction:

- an open statement whose `invalidated_at`, `attested_from`, `attested_by`, subject or object changes (a merge moves its
  ends), which gains or loses a mood, or whose mood's chunk is superseded or brought back, or whose mood's document is
  deleted or restored (a mood speaks while its chunk and document are live, 0070);
- an entity whose class changes or which is merged;
- the relation of a binding that stops binding it or binds it otherwise;
- a typed row that loses a source or a rule source outside a recompute (a statement purged with its document, a rule
  deleted with its class);
- a typed row voided or brought back to life outside a recompute (a timeline rewrite, a merge, a document restore): its
  source statements, so their sources are checked again, and a revived row itself.

A recompute's own writes record nothing: it sets the transaction-local flag `utopia.typed_recompute`, and the trigger
functions return at once while it is on.

**A recompute cleans up and syncs only what the marks reach.** It reads the base's marks up to the highest one, works out
the statements they reach (the marked statements, the live statements of a marked entity, the source statements of the
live rows of a marked relation), checks the sources of those statements alone (through
`typed_fact_sources_statement_idx`), retires the reached rows left without a source, and syncs the witness of the rows
that follow those statements and of the rows it wrote. It then deletes the marks it read; a mark written meanwhile has a
`seq` it did not read and stays, even a lower one, since `seq` is assigned at insert and not at commit: the run deletes
the marks it read by their `seq`, not every mark up to the highest. A run reads at most 100,000 marks, the oldest; when it
reads that many it queues the next run for the rest, so a backlog after a large re-push is held in memory a share at a
time. The due statements (step 3) and the sources of implied rows (step 1b, which reads the base's
rules) are read as before. ([validated by a_recompute_follows_each_recorded_change_and_the_full_run_the_rest](crates/utopia-store/tests/store/a_recompute_reads_what_changed.rs#L191), [a_moved_end_and_a_mood_that_speaks_again_are_followed](crates/utopia-store/tests/store/a_recompute_reads_what_changed.rs#L368))

**Once a night, at 02:00 UTC, every base with live typed rows gets a full recompute** (`materialize_typed` with
`{"full": true}`), which runs every step over the whole base as before, including step 0, and deletes the marks it covered.
It holds the base row `FOR KEY SHARE` before it writes, so a base delete waits for it instead of deadlocking with it. A
round that cannot list the bases or queue one tries again after five minutes, for up to an hour.
It takes what no mark records. A base's first recompute after migration 9031 is a full one too, since marks exist only
from then on (`typed_recompute_full`, written only while the base row exists, held `FOR KEY SHARE`). ([validated by a_recompute_follows_each_recorded_change_and_the_full_run_the_rest](crates/utopia-store/tests/store/a_recompute_reads_what_changed.rs#L191), [the_nightly_run_waits_for_the_next_two_o_clock_utc](crates/utopia-store/tests/store/a_recompute_reads_what_changed.rs#L355))

## Consequences

- A mood can speak again without a mark when the newest evidence of a statement that has no live evidence left is purged,
  so the last superseded evidence speaks again (0070). That waits for the nightly run.
- A change no trigger records (a write that bypasses the columns above, or a code path added later) is put right by the
  next nightly run, not by the next recompute. A test that sets a typed row's witness by hand shows both.
- Every update of a watched column now writes a mark row. Open statements change their witness on every re-push that
  attests them earlier, so `typed_recompute_marks` grows with the pushes until the next recompute reads it.
- A marked entity or relation can reach many statements: a class decision that moves thousands of entities, or a binding
  of a frequent phrase, reaches about as many statements as the change touched, which can be a large part of a base. The
  run is then as long as the change is wide, and no longer than a full run.
- The due statements are still read over the whole base on every run (46 of the samples above). Reading them by marks
  needs a mark for every new statement and every new binding, and is left for later.
- Step 0 repairs rows written before #966 and now runs only at night.
- The nightly run starts at 02:00 UTC after the pod has been up; a pod that restarts after 02:00 runs it the next night.
