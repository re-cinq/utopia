# RC-015 · A typed row copies live provenance in batches

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

[0070](../0070-a-role-word-speaks-while-its-chunk-is-live.md) decision 4 (upstream #1544, carried in
re-cinq/utopia#125 on 2026-11-29) has `materialize` copy onto every live typed row, on every run, the
evidence and role words of its source statements that the row does not have yet. Before that, a row
took them only when it was created.

The copy ran as two statements for a whole base, inside the recompute's transaction. In a base of
mirrored statements every statement carries evidence on every superseded version of its document, so
the first run after #125 had to copy the history of the whole base at once. On the internal cluster
the recompute of `re-cinq/lore-security` did not finish once after 2026-11-29 03:34 UTC. A sample of
270 of its 2.17 million live typed rows lacked 818 evidence rows, 660 of them on superseded chunks:
about 6.6 million rows for the base, 80% of them history. On 2026-11-30 the copy filled the database
volume twice, once with temporary files (80 GiB) and once with WAL (160 GiB), and every failure rolled
the whole recompute back, so the next run started over with more to copy.

## Decision

**A typed row copies only from live chunks.** A chunk that is superseded is the past. A row takes a
chunk's evidence and role words while the chunk is live, as it did before #125, and keeps them after
the chunk is superseded. A chunk superseded before the row could copy it is not brought back.

**The copy runs after the recompute commits, a batch of typed rows per transaction.**
`copy_provenance` walks the base's live typed rows by id, 2,000 at a time, and commits each batch.
A failure keeps what earlier batches copied, and the next run continues. Running it twice copies
nothing twice.

## Consequences

- An `as_of` read of a typed row at a moment before the row's first run after this change does not
  show role words that only a chunk superseded by then carried. The open statement still shows them.
- Between the recompute's commit and its row's batch a newly created typed row has no evidence for a
  moment.
- No migration.
