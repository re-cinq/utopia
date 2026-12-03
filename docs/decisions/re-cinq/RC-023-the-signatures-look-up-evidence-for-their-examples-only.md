# RC-023 · The signatures look up evidence for their examples only

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Phrase alignment (`align_phrases`) starts by reading the signatures of a library
(`phrase_bindings::signatures`): the live open statements grouped by phrase, the classes at both
ends and whether the object is a literal, with each group's count and its three first statements
as examples (with the quote of each).

The statement looked up the evidence of every live open statement (a `LEFT JOIN LATERAL` on
`fact_evidence`, ordered, `LIMIT 1`) inside its first CTE, before it ranked the statements. Only the
three examples of a group use the result.

On the internal cluster on 2026-12-02 (re.66, read only):

- `align_phrases` for the largest base had run 1 h 54 min in this one statement (three backends and
  two parallel workers, waits on disk reads), a second run for another base 42 min. Over the three
  days before, 214 runs took 332 s on average and 13,018 s at most.
- `EXPLAIN` of the statement for that base (not run): below the window function a nested loop that
  runs an index scan of `fact_evidence_pkey` plus a sort once per statement, estimated at 5,189 per
  statement and 12.9 billion for the statement.
- Counted on the cluster (a read capped at 150 s): 5,299,285 live open statements in 34,628
  signature groups, 4,670 of them with more than three statements. The count and grouping alone,
  without evidence, took 88 s.
- The app's connection pool was at 32 of 32 active while it ran, so the pushes of the coverage mirror
  and its cleanup call waited for a connection. The statement also kept one snapshot for the whole
  time, so autovacuum could not clean what it had seen.

## Decision

**The statement ranks and counts the statements without their evidence, and looks the evidence up
for the examples only.**

- `live` keeps the narrow columns (id, normalized phrase, the classes at both ends, whether the object
  is a literal, `recorded_at`).
- `ranked` numbers each group's statements by `recorded_at`, `id` as before and also carries the
  group's size from a window over the same partition, so counting needs no second pass.
- `examples` takes the rows numbered 1 to 3 and only for them reads the statement, its two entities and
  its evidence by key, as the old statement read them for every row. The evidence lookup is keyed by
  the ranked row's id, not by the re-read statement's, so no join order can run it before the filter.
- `grouped` aggregates the examples in rank order and takes the group's size from them.

The final select and its `ORDER BY` are unchanged. The result is the same: same groups, counts,
examples, quotes, example statement ids and order. The evidence of an example is chosen as before
(a full position first, then the lowest chunk id).

## Consequences

- A plan test seeds 20,000 statements in twelve groups (with up to three pieces of evidence each)
  in temp copies of the tables and fails when the plan looks up evidence more than three times per
  group or reads more than nine evidence rows per group. With the old statement it fails (14,313
  lookups); with the evidence read by a scan of the whole table it fails too (1,080,000 rows read).
- A second test runs the old statement (kept in the test) and the new one on 400 seeded
  statements and compares everything they return, among them ties in `recorded_at`, four spellings
  of two phrases (one with inner whitespace to collapse), one phrase and subject class with two
  object classes, literal objects beside entity objects without a class, statements with no
  evidence and evidence with and without a position, and the class keys of both ends. It fails when
  the window leaves the object class or `object_is_value` out of its partition, when the class keys
  are swapped, or when the examples come in another order.
- On that base the evidence is looked up at most 103,884 times (three per group) instead of
  5,299,285 times. `EXPLAIN` of the new statement on the cluster shows the evidence lookup above the
  window's `row_number() <= 3` filter (a run condition); its estimated cost is not lower, because
  the planner assumes every row passes that filter.
- The statement still reads and sorts the narrow columns of every live open statement, so its time
  still grows with the base (88 s for the grouping alone on the cluster), no longer by a lookup per
  statement. The new statement was not run on the cluster; the number to look at after rollout is
  the duration of `align_phrases` runs and of this statement in the slow-statement log.
- The sibling statement for category words (`type_bindings::signatures`) was not changed; it
  has no lookup per statement.
- The run does not resume: reading signatures is a read, a run that stops reads them again. The ticket's
  idea of batches by key range was not needed once the per-statement lookup was gone, and merging
  per-batch counts and examples would have changed the order of ties.
