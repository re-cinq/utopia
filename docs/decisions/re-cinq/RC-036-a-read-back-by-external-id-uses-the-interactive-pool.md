# RC-036 · A read back by external id uses the interactive pool

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Lore traces which tests cover a file through the code graph, then reads the mirrored test items of
every covering test file back by their external id:
`GET /kbs/{kb}/sources/{source}/documents/by-external-id`. For one source file that is hundreds to
thousands of reads; Lore keeps at most 8 of one trace call in flight, and several trace calls and
other Lore reads can run at once.

That route queried through the main pool, which background work holds: extraction, reattestation and
source syncs. On the internal cluster on 2026-12-07 (re.77) Lore's 10 s limit for a trace read was
missed on every manual `testsCovering` read, and no statement serving those reads ran for longer than
1 s in that window. The reads waited for a connection; they did not run slowly.

## Decision

**The route runs its queries on the interactive pool: the base and source lookups, the document
lookup, the locked read of the retained original and its version list.** ([validated by reading_back_by_external_id_waits_on_the_interactive_pool](crates/utopia-server/src/api/sources_statements_tests.rs#L972))

**Before its first query a read takes a slot, and there are half as many slots as interactive
connections, at least one.** ([validated by reads_by_external_id_get_half_of_the_interactive_pool](crates/utopia-server/src/state_tests.rs#L52))

**A read that gets no slot within 10 s answers 503 with `Retry-After: 1`, as long as the pool's own
wait for a connection.** ([validated by reading_back_by_external_id_answers_503_while_every_slot_is_taken](crates/utopia-server/src/api/sources_statements_tests.rs#L1017))

A read can hold its connection for a while: it locks the document row, waits if a writer holds
it, and reads the original from storage before it commits. Without the slots, the reads of one or
two trace calls could take every interactive connection, and graph, chat and MCP reads would fail
after the 10 s connection wait although the main pool was free.

## Consequences

- These reads no longer queue behind background work, and they run without JIT and under the
  interactive statement timeout (RC-034).
- The interactive pool is a quarter of the main pool: 8 connections with the default of 32, so
  4 reads by external id run at a time and the rest wait for a slot. Lore's reads for one file now
  queue on those 4.
- Authentication still runs on the main pool. Each request with a personal token updates that
  token's `last_used_at`, so many parallel requests with one token also wait on that row's lock.
  That is a separate change.
