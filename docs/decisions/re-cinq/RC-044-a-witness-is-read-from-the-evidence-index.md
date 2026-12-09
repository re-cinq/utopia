# RC-044 · A witness is read from the evidence index

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

A `reattest_facts` task recomputes the witnesses (`attested_from`, `attested_by`) of a few hundred
facts (RC-010, RC-026, RC-033). Its two witness `UPDATE`s read every evidence row of those facts:
the open step for `document_id`, `doc_version`, `attested_at` and `chunk_id` (and `attested_by` of
the row it picks), the last step for `document_id`. `fact_evidence_pkey (fact_id, chunk_id)` finds the rows but holds none
of those columns, so every row was fetched from the table.

On the internal cluster on 2026-12-09 `fact_evidence` held 183 million rows in a 21 GB table, 97.6%
of its pages all-visible. One task's own-witness read was planned at about 414,000 rows; single
statements waited 4 to 6 minutes on `DataFileRead`, and tasks ran up to 22 minutes. With four
running at a time (RC-040), 410 tasks waited, the oldest for 33 minutes, after one morning of
coverage uploads.

## Decision

**`fact_evidence_witness_idx (fact_id, chunk_id) INCLUDE (document_id, doc_version, attested_at)`
(migration 9025) holds every column the two witness statements need to pick a fact's witness, so
both read a fact's evidence as an index-only scan in key order, once, and fetch no row from the
table for it.** ([validated by a_recompute_reads_its_witnesses_without_fetching_evidence_rows](crates/utopia-store/src/documents_reattest_plan_tests.rs#L67))

**`attested_by`, the name of a date, is not in the index: it is free text of any length, and a
B-tree entry, included columns too, has a size limit, so a long name would fail the build or a
later insert. The open step picks its row from the index and then reads the name of that one row
by its key.** (Codex review round 1)

**On a base of more than 5 million evidence rows (the planner's count) the migration touches no index, not even one that is not valid yet,
which may be an admin's concurrent build still running: it warns, and an admin builds it concurrently (RE-CINQ.md, Releases). Utopia runs its
migrations before it opens its port, as a role that cannot raise `temp_file_limit` (4GB), and the
internal cluster replaces its one pod, so the build would keep Utopia down or fail on the sort.
Until the admin builds it, the witness reads stay as slow as before.** ([validated by a_large_base_leaves_the_witness_index_to_an_admin](crates/utopia-store/src/documents_reattest_plan_tests.rs#L255))

A table over 1 GB on disk counts as large too, in case the planner's count is stale after a bulk load. No test covers that condition: it would need a table that large.

**A witness index that is already valid is left as it is: the migration neither drops nor builds it again.** ([validated by a_valid_witness_index_is_left_alone](crates/utopia-store/src/documents_reattest_plan_tests.rs#L300))

**An invalid `fact_evidence_witness_idx`, left by a failed concurrent build, is found through the
table whatever the search path and dropped before the build, since `IF NOT EXISTS` would skip it
and the planner never uses it.** ([validated by an_invalid_witness_index_is_built_again](crates/utopia-store/src/documents_reattest_plan_tests.rs#L225)) (Codex review rounds 2 to 4)

Both statements are named constants (`OPEN_WITNESS_SQL`, `OWN_WITNESS_SQL`) so the plan test reads
the statements the task runs. The last step's statement is unchanged; the open step's picks the same
row and writes the same witness as before.

The RC-032 count of evidence rows read turns index-only scans off: `idx_tup_fetch` counts rows
fetched from the table, which an index-only scan over all-visible pages does not do, so the count
would depend on when the table was last vacuumed (Codex review round 1). It turns merge joins off
too: weighing one, the planner reads the end of an index on `fact_id` and fetches the dead rows it
meets there, which counts as well (6 rose to 18 with dead rows other tests left).

The plan test gives every tenth evidence row of the open statements a date and a name, so the open
step's witness is a dated row and its name is read: a statement that read the name before picking the
row fetches every evidence row from the table, and the test fails (Codex review round 2).

## Consequences

- The index is about as large as `fact_evidence_pkey` (12 GB on the internal cluster), and every
  evidence insert writes one more index entry.
- The migration builds the index inside the migration transaction (not `CONCURRENTLY`, as 9013),
  which blocks writes to `fact_evidence` while it builds. On a large base an admin builds it by hand
  first with `CREATE INDEX CONCURRENTLY IF NOT EXISTS` and the same definition; the migration then
  changes nothing.
- An index-only scan reads the table for pages not yet marked all-visible, so freshly written
  evidence still costs table reads until autovacuum passes.
