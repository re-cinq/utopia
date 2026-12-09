# RC-047 · A re-push does only the work its new version changed

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

A test-coverage item ([RC-046](RC-046-a-re-push-moves-the-evidence-of-what-it-did-not-change.md)) gets a new version with every coverage upload, usually with one to three new statements (a newly covered file) among a hundred or more. About 8,600 items change per upload, and about 17,000 lane-1 jobs pile up behind them. On the internal cluster `extract_statements` took 5.7 s on average (measured 2026-12-09), for items whose statements were nearly all carried over unchanged.

The extraction already reused the fact of each unchanged statement and the entity of each unchanged name, but still did their work one at a time: one carry-over statement per statement; for every named thing a name fact upsert, a locked evidence write and a memo insert; a name vector for every named thing (an embedding call, where the base has an embedding model and its names are not identities); and it queued `resolve_time` whatever the new version said.

## Decision

**The statements a re-push carries over are moved in one statement.** `pushed_memo::carry_over` locks, moves (RC-046) and remembers all of them together, `FOR SHARE SKIP LOCKED`. A statement another transaction holds (a close, a merge) is left to the one-at-a-time step, which waits for it and then reuses it or not, as before (RC-018). ([validated by a_repush_of_113_statements_with_3_new_handles_only_the_3](crates/utopia-server/src/api/sources_repush_work_tests.rs#L76)) ([validated by a_repush_moved_in_bulk_leaves_every_row_on_the_new_chunk](crates/utopia-server/src/api/sources_repush_work_tests.rs#L102))

**The names a re-push carries over are moved in one statement, and their name facts are not written again.** `names::carry_sources` moves the evidence row each carried name has on the previous chunk onto the new one, under `FOR SHARE SKIP LOCKED` on the name fact; `pushed_memo::remember_entities` writes their memo rows in one insert. A name with no row on the previous chunk, or whose fact another transaction holds, is recorded one at a time as before. Name evidence stays best effort: when the bulk statement fails, it is logged and every carried name is recorded one at a time. ([validated by a_repush_of_113_statements_with_3_new_handles_only_the_3](crates/utopia-server/src/api/sources_repush_work_tests.rs#L76)) ([validated by a_repush_moved_in_bulk_leaves_every_row_on_the_new_chunk](crates/utopia-server/src/api/sources_repush_work_tests.rs#L102))

**A carried thing gets no name vector.** It is not resolved again, so the vector had no use; the embedding call now covers only the new names.

**`resolve_time` is not queued for a re-push whose time words did not change.** A carried statement's time mention moves to the new chunk with its reading when that reading is absolute (grade `A`, which needs no anchor). The task is left out when the extraction carried something over, every time word it met moved that way, no new statement has one, and the document has no time context (a pushed item has none: the door takes no `t`). Anything else queues it as before, and a first push always does. ([validated by a_repush_whose_time_words_did_not_change_queues_no_resolve_time](crates/utopia-server/src/api/sources_repush_work_tests.rs#L139)) ([validated by a_repush_whose_carried_time_word_was_not_resolved_queues_resolve_time](crates/utopia-server/src/api/sources_repush_work_tests.rs#L189)) ([validated by a_repush_with_a_new_time_word_queues_resolve_time](crates/utopia-server/src/api/sources_repush_work_tests.rs#L172)) ([validated by a_first_push_queues_resolve_time](crates/utopia-server/src/api/sources_repush_work_tests.rs#L122))

For such a version, `resolve_time` would have found no date the document states, cleared witnesses its run on the previous version had already cleared, and re-read mentions whose readings it already had: skipping it changes nothing it would have written. A `resolve_time` still queued for the previous version runs on the document, so it covers the new version too.

**`process_document` is unchanged.** A statements item is never embedded (#1375), and for every other document a chunk whose text did not change is claimed with its vector, and only chunks without one are embedded. There is nothing to skip there.

No model is asked; fewer embedding calls are made. No migration.

## Consequences

- The work of a re-push follows what its new version changed. In the test item of 113 statements with 3 new ones, the extraction writes 3 statements and records 3 names one at a time, instead of 3 and 114, and queues no `resolve_time`. Measured locally on that item (110 statements, then 113), the second extraction ran 126 SQL statements instead of 1,237 and took 0.28 s instead of 0.97 s (debug build, local Postgres).
- A carried name's fact is not written again, so a carried name no longer moves its fact's witness earlier. A version whose witness is earlier than the name fact's goes the one-at-a-time way, which still does.
- The extraction answers an `OpenWork` tally (statements written, names recorded, whether `resolve_time` was queued), which the log line "open graph extraction complete" now carries.
- The bulk statement locks every carried statement at once. `SKIP LOCKED` means it never waits, so it cannot deadlock with a merge; what it skips goes the old way.

## Open questions

- `process_document` and `extract_statements` still run once per new version, and the per-document steps after the statements (closing, alignment, materialization queueing) still run. Whether a version should be compared with its predecessor before it is processed at all is a separate question.
- The cluster's 5.7 s is not reproduced locally; the local timings above are from a debug build on a small, otherwise empty base. Most of the cluster time may be lock waits or the per-document steps after the statements, which this does not change.
