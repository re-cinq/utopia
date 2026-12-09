# RC-048 · A re-push that drops nothing runs no close

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

[RC-006](RC-006-a-pushed-item-closes-what-its-new-version-stopped-stating.md) closes what a pushed item's new version stopped stating: after every extraction of a pushed item, `unconfirmed::close_of_document` reads all of the document's evidence, and runs two `NOT EXISTS` per fact, to find statements whose evidence rests only on superseded chunks. After [RC-047](RC-047-a-re-push-does-only-the-work-its-new-version-changed.md), it is the largest single cost of `extract_statements` on the internal cluster (4.35 s on average with re.85, the database at its CPU limit). Nearly every re-push of a coverage item only adds statements, so the close nearly always finds nothing (15 of 1,246 extractions closed anything in a quarter of an hour on our cluster, as `unconfirmed::close_in` records).

## Decision

**A re-push that carried over every fact its document's earlier versions still remember runs no close.** Once per extraction, before any chunk carries over, `pushed_memo::earlier_facts` reads the distinct facts in the memos (`pushed_statement_writes`) of all of the document's superseded chunks, live or not. The close is skipped only when the chunks the extraction wrote together carried over all of them (`pushed_memo::dropped_nothing`). ([validated by a_repush_that_only_adds_statements_runs_no_close](crates/utopia-server/src/api/sources_repush_work_tests.rs#L230))

Every earlier version, not only the previous one: a version whose close failed after it was written (its memo exists, its dropped statement is still open) is the previous version of the next re-push, which may drop nothing of it. The version before it still remembers the dropped statement, so the next re-push closes it, as it did before this record. ([validated by a_repush_after_a_version_whose_close_failed_closes_what_that_version_dropped](crates/utopia-server/src/api/sources_repush_work_tests.rs#L281))

Live or not: a remembered fact that is no longer live (a person rejected it, a close or an entity merge voided and rewrote it) is never carried, so the close runs. A rewrite can leave a successor row whose evidence rests only on superseded chunks, which only the close finds. ([validated by a_repush_whose_carried_statement_was_voided_still_closes](crates/utopia-server/src/api/sources_repush_work_tests.rs#L341))

A re-push that drops a statement still closes it, and so do a first push (there is no previous version) and an extraction that wrote no chunk. ([validated by a_repush_that_drops_a_statement_closes_it](crates/utopia-server/src/api/sources_repush_work_tests.rs#L251)) ([validated by a_repush_that_only_adds_statements_runs_no_close](crates/utopia-server/src/api/sources_repush_work_tests.rs#L230))

**The version is answered as a whole.** Each new chunk carries over from the previous version's chunk at its own position (`seq`, now part of `PREVIOUS_CHUNK_SQL`), and the earlier facts are compared with what all chunks carried together. A statement that moved to another position is not carried (the carry-over pairs by position), so the close runs. The earlier facts are not read per position: a version with fewer chunks than the one before would leave the memo of a position it no longer has unread, and its statements unclosed. A pushed item is one chunk at position 0 (`pipeline`), so on today's items this changes nothing; it keeps a document of several chunks correct. ([validated by a_re_push_of_two_chunks_that_only_adds_drops_nothing](crates/utopia-store/tests/store/a_re_push_of_several_chunks_drops_nothing_only_as_a_whole.rs#L53)) ([validated by a_re_push_of_two_chunks_that_drops_in_the_second_drops_something](crates/utopia-store/tests/store/a_re_push_of_several_chunks_drops_nothing_only_as_a_whole.rs#L71))

Why nothing can be left to close otherwise: a fact becomes a candidate when all of its evidence rests on superseded chunks of the document. Every fact an earlier version remembers was carried, and its evidence (and that of the typed rows following it, RC-046) moved onto the new chunk. Name facts and typed rows following a statement are not candidates in the first place.

**The added read is small, and runs once per extraction.** It goes through the document's chunks (`chunks_document_idx`) and each chunk's memo by its primary key. `forget_older` (RC-016) keeps memos only on the previous version and, until the re-push after it, the version before, so it returns at most two versions' statements (a version states at most 200). The close it replaces reads every evidence row of the document, with two `NOT EXISTS` per fact. Measured on a local base of 240,000 chunks and 1.8 million memo rows (30 versions per document, memos on the last three): 0.9 ms warm, 9.6 ms cold. The chunks are read in their own step (a materialized CTE): written as one join, the planner chose a parallel scan of every chunk there, 85 ms.

The extraction's `OpenWork` tally says whether the close ran (`close_ran`), and the log line "open graph extraction complete" carries it.

No migration, no model call.

## Consequences

- A re-push that drops nothing of any remembered version skips the read of all of its document's evidence. A re-push after one that dropped something runs the close once more, because the version before still remembers what was dropped (and closed); after that, the memo is forgotten.
- **What the memos no longer reach waits.** A candidate whose memo was forgotten is not looked for again until a re-push of the same item drops something, or a caller sweeps the source (`POST /kbs/{id}/sources/{source_id}/close-unconfirmed`, RC-004). This covers:
  - a dropped statement whose closes failed on two versions in a row, or on one version, with the base's memo sweep (`forget_older_in_base`) running between the next push's processing and its extraction;
  - a close that stopped after `MAX_DOCUMENT_ROUNDS` (50 rounds of 1,000; a version states at most 200 statements, so a single version cannot reach it);
  - a candidate whose start is later than its end (left for a person anyway, `skipped`);
  - statements dropped before RC-006 was deployed.

  Nothing is built for them here.

## Open questions

- None for this change. Whether the close itself should be cheaper (it reads the document's every evidence row) matters only for re-pushes that drop statements.
