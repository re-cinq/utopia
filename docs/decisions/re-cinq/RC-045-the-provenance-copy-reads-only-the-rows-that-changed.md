# RC-045 · The provenance copy reads only the rows that changed

> re:cinq fork only. Status: proposed. Upstream: not yet proposed. Revises
> [RC-019](RC-019-the-provenance-copy-commits-batch-by-batch.md). Extended by
> [RC-077](RC-077-a-statement-is-copied-once-however-often-it-is-marked.md): a run sweeps the marks before it copies.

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
after the row's last copy, when the row gained a source, or when the row comes back to life after a
copy passed it over while it was void. Each is one write, and can be recorded as it happens.

## Decision

**A fact that gains an evidence row or a role word, and the source of a typed row that gains a
source, is marked in `provenance_marks` (migration 9026) by a statement-level trigger, in the
writer's transaction. After a recompute, the copy reads the oldest marks of the base, a batch at a
time, and copies only onto the live typed rows that follow the marked statements, through their
`typed_fact_sources` and `implied_fact_sources` links.** ([validated by a_row_whose_statement_gained_evidence_or_a_role_word_gets_it_from_the_copy](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L133), [the_provenance_copy_holds_no_lock_between_its_batches](crates/utopia-store/src/materialize_provenance_tests.rs#L146), [a_typed_row_linked_after_the_walk_gets_its_statements_evidence](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L684), [an_implied_row_linked_after_the_walk_gets_its_statements_evidence](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L703))

**The evidence and role words the copy itself writes onto a typed row nothing follows write no
mark (migration 9028): the copy sets the transaction-local flag `utopia.provenance_copy` around its
inserts, and the trigger skips the mark only when the flag is on and no typed or implied row follows
the row. Every other writer marks as before, statements and typed rows alike. A typed row that gains
its first follower later is marked by the link, and the next copy gives the new follower what the
row gained meanwhile.** ([validated by the_copys_own_writes_on_a_typed_row_nothing_follows_write_no_mark](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L80), [a_failing_copy_insert_reports_its_own_error](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L435), [a_write_after_a_copy_batch_in_the_same_transaction_still_writes_a_mark](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L461), [evidence_written_outside_the_copy_on_a_typed_row_nothing_follows_writes_a_mark](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L63), [the_copys_write_on_a_typed_row_something_follows_reaches_its_follower](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L105), [a_typed_row_only_an_implied_row_follows_is_marked_and_kept_until_copied](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L157), [a_row_that_gains_its_first_follower_later_gets_marked_by_the_link](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L130), [a_statement_nothing_follows_is_still_marked_and_the_copy_forgets_it](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L193)) Most marks came from the evidence the copy writes onto typed rows, which
nothing follows: on a large base 82% of 2.78M marks pointed at a fact nothing follows.

**Every copy batch once the base's walk is done first deletes, among the base's 10,000 oldest
marks after the run's cleanup cursor, those whose fact nothing follows, and leaves the others (a walk
batch consumes no mark, so a cleanup there would look at the same marks again and again). The cursor
is the highest `seq` the run's cleanup looked at, kept in memory and shared by the run's batches, so
a followed mark that waits for the copy is checked once per run, not in every batch; a new run
starts at 0. Each follower check is one key lookup (a sublink with `OFFSET 0`,
which the planner does not turn into an anti-join over every base's links; a `LIMIT 1` it drops
and pulls up), and the picked marks are deleted by primary key (`seq = ANY`), never by a join over
the base's marks. Before the cleanup the
batch takes the base row `FOR KEY SHARE`, so a base's delete, which holds that row and then waits
for the base's marks, waits for the batch instead of deadlocking with it; once the delete
committed, the batch finds no row and ends without writing.** ([validated by the_cleanup_forgets_only_marks_nothing_follows_a_window_at_a_time](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L226), [the_cleanup_waits_until_the_walk_is_done](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L395), [the_next_batchs_cleanup_does_not_check_the_marks_already_looked_at](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L483), [a_copy_batch_on_a_deleted_base_ends_without_writing](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L531), [deleting_a_base_while_a_copy_batch_cleans_up_does_not_deadlock](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L261), [the_cleanup_checks_followers_by_key_lookups_not_a_join](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L351), [a_typed_row_only_an_implied_row_follows_is_marked_and_kept_until_copied](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L157), [a_statement_nothing_follows_is_still_marked_and_the_copy_forgets_it](crates/utopia-store/src/materialize_provenance_followers_tests.rs#L193)) It looks at no more than 10,000
marks, so a batch stays short however many marks the base holds, and the backlog of such marks goes
a window at a time.

**A typed row whose `invalidated_at` goes back to NULL (a document restore, a merge retraction)
marks its sources, by a row trigger on `facts` that fires only for that change.** A copy batch passes
a void row over and still consumes the mark that pointed at it, so without this the row would come
back without what its statements gained meanwhile. ([validated by a_row_that_comes_back_to_life_gets_what_its_statement_gained_meanwhile](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L393))

**A batch of the copy reads the typed rows that follow its marks and none of the base's other typed
rows.** ([validated by an_untouched_typed_row_is_not_read_by_the_copy](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L183))

**A batch copies onto at most 2,000 typed rows (RC-019's lock bound): it takes the oldest marks in
order while the rows that follow their statements fit. When the oldest mark alone has more rows, it
is worked off over several transactions, 2,000 rows each by id after the mark's `copied_to`, and
deleted only once every row was copied.** ([validated by a_batch_takes_the_oldest_marks_whose_rows_fit](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L774), [a_statement_with_more_rows_than_a_batch_is_copied_over_several_batches](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L501))

**A batch deletes exactly the marks it worked off, by their sequence value, in the transaction that
copied for them. A mark it did not read stays for the next copy, even one with a lower sequence
value that commits while the batch runs.** ([validated by a_mark_written_while_a_batch_runs_is_not_lost](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L241))

**Marks exist only from migration 9026 on, so a base walks every live typed row once, as RC-019 did,
before it copies by marks. The walk stores the last row a committed batch covered
(`typed_provenance_walks`), so a walk stopped by a busy base goes on from there; the batch that finds
no row left records that the walk is finished. Marks written before or during the walk stay; the
copy works them off after it, a batch per transaction. A walk starts only for a base that exists:
its first batch inserts the walk row only while the base row is there, holding it `FOR KEY SHARE`
until the batch commits, and a copy for a deleted base ends without writing.** ([validated by a_base_without_a_finished_walk_walks_once_and_goes_on_where_it_stopped](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L293), [a_typed_row_copies_its_statements_evidence_in_batches](crates/utopia-store/src/materialize_provenance_tests.rs#L8), [a_copy_for_a_deleted_base_writes_no_walk](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L619))

**Neither table has a foreign key to `knowledge_bases`. A statement-level `AFTER DELETE` trigger on
`knowledge_bases` deletes the marks and walk of every deleted base, in the deleting transaction,
after the delete's cascade has removed the base's facts, whether the base goes on its own
(`kbs::delete`) or with its workspace or organization.** ([validated by deleting_a_base_while_evidence_is_added_does_not_deadlock](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L431), [a_base_deleted_with_its_workspace_leaves_no_marks_or_walk](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L592))

**A job copies for at most 60 seconds (`PROVENANCE_BUDGET`), finishes the batch it is in, reports
`More` and queues a copy-only continuation: a `materialize_typed` job whose payload carries
`provenance_only`, which copies without recomputing. Before every batch a continuation looks whether a full
recompute of the base is queued and stops for it (`Yielded`), queuing nothing: that recompute copies
after itself. A continuation does not count as such a recompute. The decisions are pure functions: `job_follow_up`
(`More` queues the continuation, `Done` and `Yielded` end the job, `Busy` parks it for ten seconds,
`Failed` fails it for a retry) and `continuation_needed` for phrase alignment's waiting recompute
(`More`, `Busy` and `Failed` queue the continuation). A job that dies after a committed
batch loses nothing: the next copy goes on after the stored `walked_to`.** ([validated by a_copy_out_of_time_stops_and_its_continuation_finishes_it](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L903), [a_recompute_queued_during_a_long_copy_gets_its_turn](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L982), [a_walk_cut_off_by_a_restart_goes_on_after_walked_to](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L1037), [each_way_a_jobs_copy_ends_has_its_follow_up](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L1092), [a_waiting_recompute_queues_a_continuation_only_when_its_copy_is_unfinished](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L1110), [only_a_payload_marked_provenance_only_is_a_continuation](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L1120), [a_copy_only_job_runs_no_recompute](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L1134))

**The copy right after a recompute copies for its whole budget before it gives the base to a queued
recompute; only once its budget is used does it stop for one (`Yielded`) instead of queuing a
continuation. With nothing queued it reports `More`, and the job queues the continuation.** A large base nearly always has its next recompute queued, so a copy that yielded at
once copied nothing in any round. Now every recompute round copies for about a minute, and a
waiting recompute still gets the base after at most one budget. ([validated by the_copy_after_a_recompute_copies_its_budget_before_it_yields](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L1190), [the_copy_after_a_recompute_reports_more_when_no_recompute_is_queued](crates/utopia-store/src/materialize_provenance_marks_tests.rs#L1243))

RC-019 holds otherwise: the rows a run writes get their copy inside the run, every batch is its own
transaction, tries the base's lock first and stops (`Busy`) instead of waiting.

Why these choices:

- *Only the copy's own writes skip the mark.* Marking every typed row the copy gave evidence
  filled the table with marks that find no row: today's rules imply rows only from open statements
  and entities. The copy runs under the base's `typed_materialize` lock, as do the recomputes that
  give rows followers, so a follower created while the copy writes is worked off by a later batch,
  which reads what the copy wrote. Any other writer (a person's edit, the errata agent, a statement's
  new evidence) may race a transaction that is giving the row its first follower: the trigger cannot
  see that uncommitted link, the link's own mark may be worked off before the writer's evidence
  commits, and with no mark of its own the evidence would never reach the follower. So every other
  writer marks whether or not anything follows yet, and the copy deletes such marks later: their
  evidence is committed, and a later follower marks the fact again.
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
  twice would be read twice; the sweep before the copy keeps its first mark (RC-077).
- *The trigger looks each fact up in a `LATERAL` subquery with `LIMIT`.* PL/pgSQL plans the
  statement once per connection, with the size of the first call's transition table; written as
  `IN (SELECT … FROM new_rows)` it was planned as a hash join over all of `facts` and kept that plan
  for every later insert on the connection (seen in the read test).
- *No foreign key to the base.* A writer's evidence insert locks its fact (key share, through
  `fact_evidence`'s foreign key) before its statement trigger writes the mark. A foreign key on the
  mark would then take a key-share lock on the base row. Deleting a base locks the base row first and
  then waits for the facts its cascade deletes: the two orders deadlock. Without the foreign key the
  mark waits for nothing. The trigger on `knowledge_bases` removes the rows instead: it fires after
  the row-level cascade, which has waited for every writer still holding one of the base's facts,
  and it covers every way a base goes (a workspace's or organization's cascade never passes through
  `kbs::delete`). A cascade through another table would still lock the base row from the mark's
  insert.
- *The copy yields instead of running to the end.* Between two batches the base's lock is free
  for milliseconds; a queued recompute tries it every ten seconds and is deferred each time it
  misses. A walk of 2.79 million typed rows, about 8,000 a minute, shut the base's recompute out for
  about five hours, and the marks it left kept the loop going. A recompute every round would double
  the cost, so the copy only stops when one is queued. The copy after a recompute stops only
  after its budget: yielding at once let a base whose next recompute is always queued copy nothing. The continuation keeps the recompute's job
  kind, and with it its place in the claim order, without a migration.
- *A revived row marks its sources* rather than the copy keeping marks whose rows it passed over as
  void. A row retired for good would keep such a mark forever, and every copy would read it again.
- *The walk keeps the marks.* Deleting a base's backlog at the walk's start would be one unbounded
  transaction under the base's lock; the marks are worked off after the walk in bounded batches.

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
  fact inserted and one row in `provenance_marks`. Updates of `facts` pay only the trigger's `WHEN`
  test, except a typed row's revival, which marks its sources. No model call.
- Marks of a base whose recompute never runs (a base without bindings and without pushed documents)
  stay until one runs or the base is deleted.
- Evidence deleted from a typed row on purpose (a merge retraction deletes what the merge copied)
  is no longer copied back by the next walk; only a new mark brings a copy.
- Migration 9026: two tables and six triggers.
- Migration 9028: the evidence and role-word trigger function skips the mark for the copy's own
  writes onto a typed row nothing follows (one setting read, and one or two index lookups for such
  rows); the copy sets the flag around its inserts (two statements per batch).
