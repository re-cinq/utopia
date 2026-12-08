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
`content`; every other id is listed under `missing`. Ids are trimmed, as the single read trims
them, before a repeat is dropped, and the answer names the trimmed id. An id with a NUL character
cannot be a key, so it is listed under `missing` without reaching the query. An empty list answers
empty lists.** ([validated by a_batch_reads_live_items_back_once_in_the_order_asked](crates/utopia-server/src/api/sources_statements_tests.rs#L1118), [a_batch_lists_trashed_purged_tombstoned_and_unknown_ids_as_missing](crates/utopia-server/src/api/sources_statements_tests.rs#L1168), [a_batch_trims_ids_before_it_drops_repeats](crates/utopia-server/src/api/sources_statements_tests.rs#L1354), [an_id_with_a_nul_character_is_missing](crates/utopia-server/src/api/sources_statements_tests.rs#L1379))

**It keeps the rules of the single read: live means not purged, not in the trash and not
tombstoned, and the content is the newest ledger version with the document's current digest.
A non-push source is 404 for the whole request, and so is a reader without access.** ([validated by a_batch_on_a_source_that_takes_no_push_is_404](crates/utopia-server/src/api/sources_statements_tests.rs#L1238), [a_batch_is_refused_to_a_reader_without_access](crates/utopia-server/src/api/sources_statements_tests.rs#L1258))

**More than 500 ids is 400 and names the limit.** ([validated by a_batch_of_more_than_500_ids_is_refused_with_400](crates/utopia-server/src/api/sources_statements_tests.rs#L1217))

**A batch whose current versions hold more than 32 MiB (`ReadSlots::BATCH_BYTES`) together answers
413 with `code: batch_too_large` before it reads any original, so the client splits it. A batch
with a single live document is always answered, whatever its size, so splitting down to single ids
never gets stuck.** ([validated by a_batch_over_its_byte_budget_is_413_and_a_single_document_is_answered](crates/utopia-server/src/api/sources_statements_tests.rs#L1405))

**A whole batch takes one slot of `reads_by_external_id` and runs on the interactive pool; with
no slot it answers 503 with `Retry-After: 1`.** ([validated by a_batch_takes_one_slot_and_answers_503_when_none_is_free](crates/utopia-server/src/api/sources_statements_tests.rs#L1281))

**It first takes the source row `FOR KEY SHARE`, then finds and locks its documents in one query
through `documents_source_key_idx`, and their current versions in a second: per document, the
newest ledger row with its current digest (`ORDER BY version DESC LIMIT 1`).** ([validated by a_batch_answers_the_newest_version_with_the_current_digest](crates/utopia-server/src/api/sources_statements_tests.rs#L1337)) ([validated by a_batch_of_500_keys_reads_only_its_rows_and_returns_the_live_ones](crates/utopia-store/src/documents_external_keys_plan_tests.rs#L14))

**Source before documents is the order a deletion and a purge take (`lock_document_source_tx`,
RC-010), so a batch and a parallel deletion of the same source wait for each other instead of
deadlocking. `KEY SHARE` waits for their `FOR UPDATE` on the source, but not for a push that only
updates the source row.** ([validated by a_batch_waits_for_a_deletion_that_holds_its_source_but_not_for_a_push](crates/utopia-server/src/api/sources_statements_tests.rs#L1444))

**A source deleted after the batch looked it up has no row left to lock, and the batch answers 404
as the single read does, not 200 with every id missing.** ([validated by a_batch_on_a_source_deleted_while_it_waits_is_404](crates/utopia-server/src/api/sources_statements_tests.rs#L1502))

**The documents are held `FOR KEY SHARE`, not `FOR NO KEY UPDATE` as the single read holds its one
row. Extraction locks and updates documents without touching their key (`FOR NO KEY UPDATE`, and
bulk updates in the order they scan), which `KEY SHARE` does not wait for, so a batch cannot deadlock
with queueing or running an extraction.** ([validated by a_batch_does_not_wait_for_an_extraction_that_holds_its_document](crates/utopia-server/src/api/sources_statements_tests.rs#L1533))

**The single read's promise still holds: nothing removes an original while a batch reads it.
Purge and every replacement of a document's content lock the document `FOR UPDATE`, which waits for
`KEY SHARE`. A deletion, which a purge needs first, locks the source `FOR UPDATE`, which waits for
the batch's `KEY SHARE` on the source. Retention removes only the originals of superseded versions,
never the current one a batch reads.** ([validated by a_deletion_and_a_purge_wait_for_a_batch_that_holds_the_document](crates/utopia-server/src/api/sources_statements_tests.rs#L1576))

The rows stay locked while the originals are read, as in the single read. They are taken in id
order; `KEY SHARE` locks do not conflict with each other, so two batches never wait for each other.

## Consequences

- 500 items cost one authentication, one slot and about six queries instead of 500 of each.
- At most 32 MiB of originals are held in memory per batch, plus one document of any size.
- A batch holds its row locks while it reads up to 500 originals from storage; a push that
  replaces one of those items, a deletion or a purge in that source waits that long.
- The answer is serialized from a typed struct, and each original is moved into it, so a batch holds
  its content about once plus the serialized body.
- The single read is unchanged.
