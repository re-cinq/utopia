# RC-032 · Each recompute step reads its own kind

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

`documents::reattest_tx` recomputes a batch of facts in three steps: open statements from their
evidence, typed rows that follow statements from those statements
(`materialize::sync_typed_attestation`), and the remaining facts from the dates of their live
documents. The first and the last step each read the evidence of every fact in the batch and
dropped the other kinds only when joining back to `facts` (the plan shows an index scan on
`fact_evidence_pkey` with every id of the batch, the layer filter only on the `facts` side). So
each evidence row was read twice, and the evidence of a typed row that follows statements, which
neither step uses, was read twice for nothing.

On the internal cluster on 2026-12-04 the `reattest_facts` backlog was bound by reading
`fact_evidence` (31 GB) from disk (`DataFileRead`, `BufferIO`). In a sample of 300 facts from 40
waiting tasks, 71 were typed rows that follow statements, among them most of the facts with more
than 2,000 evidence rows.

## Decision

**Each step reads the evidence of its own kind only.** Before the open step, `reattest_tx` reads
from `facts` which ids of the batch are live open statements; before the last step, after the
typed rows were synced to their sources, which are live facts that are not open and follow no
statement (not `implied`, no `typed_fact_sources` row). Each step's statement is unchanged and is
bound to its own list; a step with an empty list does not run. The conditions after the join stay
as they were, so each step's results are unchanged.

The lists are read first rather than written into the step as `ARRAY(SELECT …)`: with the list
known only at run time, the planner of the lab database drove the last step from the base's
documents and probed the evidence once per document, 20 times slower than before. Bound as a
list, the step keeps the plan it had, with fewer ids.

## Consequences

- An evidence row is read once per recompute; a typed row that follows statements is not read at
  all. No model calls are added or removed.
- The test (`documents_reattest_read_tests.rs`) counts the evidence rows one recompute reads, by the
  transaction's own table statistics: 6 for a batch of an open statement, a row of its own and a
  row that follows the statement, 3 rows each; the old full read takes 18.
- A row that loses its last source statement to a materialization committing between the read of
  the list and the last step keeps its witness until its next recompute; the old order had the same
  kind of gap between the sync and the last step.
- Two small reads of `facts` by primary key are added per recompute, small next to the evidence.
