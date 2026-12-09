# RC-048 · A re-push that drops nothing runs no close

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

[RC-006](RC-006-a-pushed-item-closes-what-its-new-version-stopped-stating.md) closes what a pushed item's new version stopped stating: after every extraction of a pushed item, `unconfirmed::close_of_document` reads all of the document's evidence, and runs two `NOT EXISTS` per fact, to find statements whose evidence rests only on superseded chunks. After [RC-047](RC-047-a-re-push-does-only-the-work-its-new-version-changed.md), it is the largest single cost of `extract_statements` on the internal cluster (4.35 s on average with re.85, the database at its CPU limit). Nearly every re-push of a coverage item only adds statements, so the close nearly always finds nothing (15 of 1,246 extractions closed anything in a quarter of an hour on our cluster, as `unconfirmed::close_in` records).

## Decision

**A re-push that carried over every live statement of its previous version runs no close.** The carry-over already reads the previous version's remembered statements (`pushed_statement_writes` of the previous chunk, live facts only); `pushed_memo::carry_over_counted` answers that count beside what it carried. When every chunk the extraction wrote carried over as many statements as its previous version remembered, the close is skipped. No query is added. ([validated by a_repush_that_only_adds_statements_runs_no_close](crates/utopia-server/src/api/sources_repush_work_tests.rs#L220))

A re-push that drops a statement still closes it, and so do a first push (there is no previous version) and an extraction that wrote no chunk. ([validated by a_repush_that_drops_a_statement_closes_it](crates/utopia-server/src/api/sources_repush_work_tests.rs#L241)) ([validated by a_repush_that_only_adds_statements_runs_no_close](crates/utopia-server/src/api/sources_repush_work_tests.rs#L220))

Why nothing can be left to close: a fact becomes a candidate when all of its evidence rests on superseded chunks of the document. The new version supersedes the previous chunk; every live statement remembered there was carried, and its evidence (and that of the typed rows following it, RC-046) moved onto the new chunk. A remembered statement that was voided while it was carried is not counted as carried, so the close runs. Name facts and typed rows following a statement are not candidates in the first place.

The extraction's `OpenWork` tally says whether the close ran (`close_ran`), and the log line "open graph extraction complete" carries it.

No migration, no model call.

## Consequences

- A re-push that only adds or keeps statements skips the read of all of its document's evidence.
- **What an earlier close left behind waits.** A candidate an earlier version left is not looked for again until a re-push of the same item drops something, or a caller sweeps the source (`POST .../close-unconfirmed`, RC-004). This covers a close that stopped after `MAX_DOCUMENT_ROUNDS` (50 rounds of 1,000; a version states at most 200 statements, so a single version cannot reach it), a candidate whose start is later than its end (left for a person anyway, `skipped`), and statements dropped before RC-006 was deployed. Nothing is built for them here.

## Open questions

- None for this change. Whether the close itself should be cheaper (it reads the document's every evidence row) matters only for re-pushes that drop statements.
