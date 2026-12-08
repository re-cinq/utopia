# RC-039 · Pushed documents are read back in batches

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Lore reads the mirrored test items of every covering test file back by their external id, one
`GET /kbs/{kb}/sources/{source}/documents/by-external-id` per item. For one source file that is
hundreds to thousands of requests. Each one authenticates its token, takes a slot (RC-036), runs
about six queries and answers the item's whole version list, which Lore does not use. Lore's
coverage reads time out on that.

## Decision

**`POST /kbs/{id}/sources/{source_id}/documents/by-external-ids` with `{"external_ids": [...]}`
reads up to 500 pushed documents in one request. Each live id is answered once, in the order
asked, with `external_id`, `id`, `sha256`, `version`, `updated_at` and its current version's
`content`; every other id is listed under `missing`. An empty list answers empty lists.** ([validated by a_batch_reads_live_items_back_once_in_the_order_asked](crates/utopia-server/src/api/sources_statements_tests.rs#L1118), [a_batch_lists_trashed_purged_tombstoned_and_unknown_ids_as_missing](crates/utopia-server/src/api/sources_statements_tests.rs#L1168))

**It keeps the rules of the single read: live means not purged, not in the trash and not
tombstoned, and the content is the newest ledger version with the document's current digest.
A non-push source is 404 for the whole request, and so is a reader without access.** ([validated by a_batch_on_a_source_that_takes_no_push_is_404](crates/utopia-server/src/api/sources_statements_tests.rs#L1238), [a_batch_is_refused_to_a_reader_without_access](crates/utopia-server/src/api/sources_statements_tests.rs#L1258))

**More than 500 ids is 400 and names the limit.** ([validated by a_batch_of_more_than_500_ids_is_refused_with_400](crates/utopia-server/src/api/sources_statements_tests.rs#L1217))

**A whole batch takes one slot of `reads_by_external_id` and runs on the interactive pool; with
no slot it answers 503 with `Retry-After: 1`.** ([validated by a_batch_takes_one_slot_and_answers_503_when_none_is_free](crates/utopia-server/src/api/sources_statements_tests.rs#L1281))

**Its documents are found and locked in one query through `documents_source_key_idx`, and their
current versions in a second.** ([validated by a_batch_of_500_keys_reads_only_its_rows_and_returns_the_live_ones](crates/utopia-store/src/documents_external_keys_plan_tests.rs#L14))

The rows stay locked while the originals are read, as in the single read, so a replacement or
purge cannot move a blob between the ledger and the read. The rows are locked in id order, so two
batches that share documents wait for each other instead of deadlocking.

## Consequences

- 500 items cost one authentication, one slot and about five queries instead of 500 of each.
- A batch holds its row locks while it reads up to 500 originals from storage; a push to one of
  those items waits that long.
- The single read is unchanged.
