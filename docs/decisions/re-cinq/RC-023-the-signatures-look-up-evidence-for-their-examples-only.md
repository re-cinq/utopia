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
- `EXPLAIN` of the statement for that base: about 2.5 million live open statements; below the
  window function a nested loop that runs an index scan of `fact_evidence_pkey` plus a sort once per
  statement, estimated at 5,189 per statement and 12.9 billion for the statement (read with
  `EXPLAIN`, not run).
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
  its evidence by key, as the old statement read them for every row.
- `grouped` aggregates the examples in rank order and takes the group's size from them.

The final select and its `ORDER BY` are unchanged. The result is the same: same groups, counts,
examples, quotes, example statement ids and order. The evidence of an example is chosen as before
(a full position first, then the lowest chunk id).

## Consequences

- A plan test seeds 20,000 statements in eight groups (with up to three pieces of evidence each) in
  temp copies of the tables and fails when the plan looks up evidence more than three times per
  group; the old statement looked it up once per statement (14,313 times for that seed).
- A second test runs the old statement (kept in the test) and the new one on 400 seeded
  statements and compares everything they return, among them ties in `recorded_at`, three
  spellings of one phrase, literal objects, statements with no evidence and evidence with and without
  a position.
- The statement still reads and sorts the narrow columns of every live open statement, so its time
  still grows with the base, no longer by a lookup per statement. A base of 2.5 million statements
  is not measured here; the number to look at after rollout is the duration of `align_phrases` runs
  and of this statement in the slow-statement log.
- The sibling statement for category words (`type_bindings::signatures`) was not changed; it
  has no lookup per statement.
- The run does not resume: reading signatures is a read, a run that stops reads them again. The ticket's
  idea of batches by key range was not needed once the per-statement lookup was gone, and merging
  per-batch counts and examples would have changed the order of ties.
