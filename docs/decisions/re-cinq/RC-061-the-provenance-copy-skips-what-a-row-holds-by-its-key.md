# RC-061 · The provenance copy skips what a row holds by its key

> re:cinq fork only. Status: proposed 2026-12-11. Upstream: not yet proposed.

## Context

The provenance copy (`copy_batch_rows`, RC-015, RC-019, RC-045) copies onto a batch of up to 2,000 typed rows the
evidence and role words of their source statements. It skipped what a typed row already held with
`NOT EXISTS (SELECT 1 FROM fact_evidence h WHERE h.fact_id = ANY($1) AND h.fact_id = src.fact_id AND h.chunk_id = …)`,
and the same for role words, and kept `ON CONFLICT DO NOTHING` behind it.

Measured on the internal cluster on 2026-12-11 (re.101), base re-cinq/lore-security:

- Two copies inside a marked recompute ran 15 and 21 minutes, one of them for 296 inserted rows. Sampled every 5 s,
  both waited on `DataFileRead` in every sample and never on a lock.
- The planner expects 2,351 evidence rows per fact: the sample of `fact_evidence` (199 M rows) counts 84,683 distinct
  facts, where most facts have one evidence row. With that estimate it planned the `NOT EXISTS` as a merge anti join
  that reads every evidence row of every typed row in the batch (`h.fact_id = ANY($1)`).
- Some typed rows hold far more evidence rows than their sources: about 5,500 live typed rows hold 1,000 or more, 44 M
  in all, and one holds 356,581 while its only source holds 2. The copy adds evidence and never takes away the evidence
  of a source the row lost.
- Read-only, for 1,999 recent typed rows plus that one row: the copy as it was read 358,645 evidence rows of the batch
  and took 126 s; with the check by each row's own key it took 0.5 s.

## Decision

**The copy checks what a typed row already holds by that row's whole primary key, one lookup per candidate.** The check
drops the bound `h.fact_id = ANY($1)` and ends in `OFFSET 0`:

```sql
WHERE NOT EXISTS (SELECT 1 FROM fact_evidence h
                   WHERE h.fact_id = src.fact_id AND h.chunk_id = e.chunk_id OFFSET 0)
```

and the same for role words over `(fact_id, role, chunk_id)`. `OFFSET 0` keeps the `NOT EXISTS` a subplan that
PostgreSQL neither turns into an anti join nor into a hashed scan, so the check is one key lookup per candidate
whatever the planner estimates. The copy reads the rows it would copy and never the rows a typed row already holds.

The check stays ahead of `ON CONFLICT DO NOTHING` and is not replaced by it. It reads in the statement's snapshot. A
key check at the insert reads the latest committed state: a row that a concurrent purge has just deleted together with
its chunk would count as missing, and the insert would then fail on the chunk's foreign key and roll the batch back.

Nothing else changes: the same rows are copied, `rows_affected` counts the same inserted rows, and the statement
triggers on `fact_evidence` and `statement_qualifiers` see the same new rows in their transition tables.

## Consequences

- A copy's reads no longer grow with the evidence a typed row has gathered. A batch reads its typed rows, their sources,
  their sources' evidence and role words, and one key per candidate.
- Read-only on the cluster with the same batch, including the row with 356,581 evidence rows: 0.9 s for the evidence
  and 0.2 s for the role words.
- The test `the_copy_does_not_read_the_rows_a_typed_row_already_holds` gives the planner the cluster's estimate and
  fails for the old check (it reads the 60,000 rows of one typed row) and passes for this one.
- Not addressed here: the evidence a typed row keeps from sources it lost. It is a matter of what the row means and of
  space, not of the copy's speed, and needs its own decision.
