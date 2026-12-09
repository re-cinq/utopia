# RC-046 · A re-push moves the evidence of what it did not change

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

A `statements` item ([0054](../0054-a-source-may-push-statements-in-the-open-contract.md)) is stored as one chunk: the payload is the contract, and splitting it would make it unparseable. Any change to the item, one line among two hundred, supersedes that chunk and writes a new one. The extraction of the new version then carries over every statement it did not change ([RC-016](RC-016-a-re-push-forgets-the-memos-before-its-previous-version.md), `pushed_memo::carry_over`): it reuses the fact, and **copied** the statement's evidence row and role words onto the new chunk. The named things it carried over wrote their name evidence onto the new chunk as well (`names::record`), and the next materialization copied each new statement row onto the typed rows that follow the statement (`materialize::copy_provenance`). The rows on the old chunk stayed.

Measured read-only on the internal cluster on 2026-12-09, in a base that mirrors test coverage (source kind `statements`, one item per test file, statements such as `test X covers file Y`):

- Every coverage upload gives about 8,600 known items a new version. Usually only a few lines changed; one example gained one `covers` line for a newly merged file.
- One item (a test file) holds `fact_evidence` rows of 322 at document version 1, 325 at version 2 and 322 at version 3. Versions 2 and 3 attest the same 322 facts; 3 facts were only in version 2.
- Per upload that is roughly 4 to 5 million new `fact_evidence` rows for facts that did not change. The table is at 183 million rows.
- `reattest_facts` tasks follow for those facts, and about 17,000 lane-1 jobs (`process_document`, `extract_statements` at about 5.7 s each, `resolve_time`) pile up per upload.

## Decision

**When a re-push carries a statement over, its evidence row moves from the previous version's chunk to the new one; no second row is written.** ([validated by a_repush_writes_evidence_only_for_the_statement_it_added](crates/utopia-server/src/api/sources_repush_evidence_tests.rs#L172)) ([validated by a_repush_moves_the_evidence_of_what_it_kept_onto_its_new_chunk](crates/utopia-server/src/api/sources_repush_evidence_tests.rs#L189))

`carry_over` deletes the row on the previous chunk and inserts it on the new chunk in the same statement, under the `FOR SHARE` lock it already took on the statement (RC-018). The row keeps its quote, wording, offsets and witness (`attested_at`, `attested_by`), and takes the new chunk's document version. An insert that finds the row already there (an interrupted attempt, or a materialization that copied it first) keeps that row and takes the moved row's witness if it has none; the old one goes either way. ([validated by a_move_onto_a_chunk_that_already_has_the_row_keeps_the_witness](crates/utopia-store/tests/store/a_re_push_moves_the_evidence_it_carries_over.rs#L286))

**The role words of the statement move with it, and so do the copies the typed rows that follow it took of its evidence and role words.** ([validated by a_repush_moves_the_role_word_of_a_statement_it_kept](crates/utopia-server/src/api/sources_repush_evidence_tests.rs#L207)) ([validated by carrying_a_statement_over_moves_its_evidence_and_its_typed_rows_copies](crates/utopia-store/tests/store/a_re_push_moves_the_evidence_it_carries_over.rs#L25)) A typed row's rows on a statement's chunk are its copies of that statement's rows (`materialize::copy_provenance`), so moving them keeps the typed row where its statement is, and the next copy finds nothing to add.

**A fact a statement implies (`implied_fact_sources`) moves its copies with the statement the same way.** ([validated by carrying_a_statement_over_also_moves_the_evidence_of_the_fact_it_implies](crates/utopia-store/tests/store/a_re_push_moves_the_evidence_it_carries_over.rs#L147))

**A named thing the re-push carried over moves the evidence of its name the same way** (`names::record_carried`, `graph::move_evidence`). ([validated by a_repush_moves_the_evidence_of_what_it_kept_onto_its_new_chunk](crates/utopia-server/src/api/sources_repush_evidence_tests.rs#L189))

**Without a row on the previous chunk, the move writes one plain row on the new chunk, as before.** ([validated by moving_evidence_with_nothing_on_the_previous_chunk_writes_one_plain_row](crates/utopia-store/tests/store/a_re_push_moves_the_evidence_it_carries_over.rs#L245))

**The facts it kept stay live, unclosed and attested as before, and no reattest is queued for them.** ([validated by what_a_repush_kept_stays_live_and_attested_as_before](crates/utopia-server/src/api/sources_repush_evidence_tests.rs#L242)) ([validated by a_repush_queues_no_reattest_for_what_it_kept](crates/utopia-server/src/api/sources_repush_evidence_tests.rs#L229))

**A statement the new version adds is written as before, and one it dropped is closed as before (RC-006), on the evidence it left on the old chunk.** ([validated by a_repush_gives_its_new_statement_evidence_on_the_live_chunk](crates/utopia-server/src/api/sources_repush_evidence_tests.rs#L262)) ([validated by a_repush_closes_the_statement_it_dropped_on_its_old_evidence](crates/utopia-server/src/api/sources_repush_evidence_tests.rs#L276))

No model is asked: the push path never asked one, and this changes only which rows the carry-over writes. No migration.

### Why move rather than keep the old rows valid

The other way was to write nothing and let the row on the superseded chunk keep counting. Every reader that decides whether a fact is still stated asks whether its evidence sits on a live chunk: the close of RC-006 and RC-004 (`unconfirmed::candidates`), the Review queue's unconfirmed facts, the "waits for its new version" mark (`review::awaits_a_new_version`), the dating pass of `resolve_time` (`attest_statements` reads only live chunks), and the evidence a fact cites now (`record_axis::chunk_live_at`). Keeping old rows valid would mean teaching each of them that a superseded chunk of a pushed item still speaks for some facts and not for others, which is the information the move writes down in one place.

A move leaves the live-chunk rule as it is. A kept fact has its row on the live chunk, exactly as after the copy; a dropped fact has its rows only on superseded chunks, exactly as before. The witness travels with the row, so nothing a recompute reads changes and nothing needs to be recomputed: `carry_over` queues nothing, and the dating pass that follows writes the same witness it wrote before.

## Consequences

- An item re-pushed with a few changed lines adds evidence rows only for the statements it added, and the copy a dropped statement's closed row takes (RC-006). In the test item (three statements and three names, one statement swapped for another) the second version takes the document from 6 evidence rows to 8. ([validated by a_repush_writes_evidence_only_for_the_statement_it_added](crates/utopia-server/src/api/sources_repush_evidence_tests.rs#L172)) The code before this change took it to 13, measured once on that code; no test keeps the old code.
- The superseded chunk of the previous version loses the rows of the facts that moved. An as-of read for a moment before the re-push (`record_axis::chunk_live_at`) no longer finds that fact's evidence on the old chunk, and the new chunk was not live yet: for that window the fact still exists on the record axis, but its evidence card for that moment is empty. Before, the old row kept that history. The pushed item is a contract that is re-pushed whole, and RC-007 already took the old versions' vectors away; this takes the history of unchanged rows too.
- A move is a delete and an insert, so it still writes as many index entries as the copy did; what stops is the growth of the table, and the dead rows are `VACUUM`'s.
- A typed row that follows two statements of the same item, one kept and one dropped, holds one row on the old chunk, and it moves with the kept statement: the dropped statement keeps its own row there, but the typed row's goes. The old chunk is superseded, so only an as-of read for a moment before the re-push misses it. ([validated by a_typed_row_of_a_kept_and_a_dropped_statement_leaves_the_old_chunk_with_the_kept_one](crates/utopia-store/tests/store/a_re_push_moves_the_evidence_it_carries_over.rs#L193))
- Rows written before this change stay where they are. A fact carried over from such a version moves only the row on the previous chunk; the older ones remain, as they did.
- The push still supersedes the chunk, and still runs `process_document`, `extract_statements` and `resolve_time` once per new version. Skipping work for an unchanged version is a separate question.

## Open questions

- **Where the reattests come from.** In the push, process, extract and date flow no step queues a `reattest_facts` task for a statement a re-push carried over, before or after this change: the copy wrote rows, but no recompute. The test for it guards the move and passes on the old code too. One path does queue a recompute on a re-push: an item that carries a new `doc_time` re-dates its document (RC-028), and the rows dated by their documents that it cites, its name facts among them, are queued. That is the date moving, not the statements, and it is left as RC-028 decided. The other paths are a delete and a restore of the item (RC-010, RC-021, RC-026), which read every evidence row of the document: they read fewer rows now, but still run. Which of these makes the tasks on the cluster is not measured here.
- Aliases (`n`) still write a new evidence row per version. The coverage items push none.
- Whether a version that changed nothing a reader can see (only the order of its statements, say) should be extracted at all.
