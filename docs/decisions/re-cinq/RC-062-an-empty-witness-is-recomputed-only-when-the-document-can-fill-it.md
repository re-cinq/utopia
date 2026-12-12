# RC-062 · An open statement's empty witness is recomputed only when the document can fill it

> re:cinq fork only. Status: proposed 2026-12-12. Upstream: not yet proposed.

## Context

When a document is deleted or restored, the narrowing (`witnesses_that_can_move_tx`, RC-026) picks the facts citing it
whose witness the change can move, and one `reattest_facts` task recomputes those. RC-026 recomputes every fact whose
witness is empty, whatever the document says.

Measured on the internal cluster, base re-cinq/lore-security (re.101):

- The open step of the recompute (`OPEN_WITNESS_SQL`) ran 19,852 times between 2026-12-09 22:29 UTC and 2026-12-11
  23:40 UTC, 115,435 s in all (mean 5.8 s, longest 287 s), read 282 M blocks from disk, and wrote **no row**. It is the
  statement with the most execution time in `pg_stat_statements`.
- In the last 300 `reattest_facts` tasks, 19,418 of the 19,457 distinct live open statements had an empty witness. A
  sample of 1,500 of them holds 362,408 evidence rows; the 39 with a witness hold 17,137. About 99.6 % of the evidence
  the open step read belonged to statements with an empty witness.
- All evidence of a sample of 400 such statements (54,798 rows) is on documents of the source `test-coverage` with
  `doc_time_source = 'none'`, and none carries a section date. The base holds 286,826 live documents of that source
  without a date and 21,834 with one.
- In a 1 % sample of `facts`, 93 % of the live open statements have an empty witness.
- A narrowing reads 385 citing facts on average.

A witness is a minimum over the dates of a fact's evidence, or over the witnesses of a typed row's source statements.
An empty witness is the minimum over no date.

## Decision

**An open statement whose witness is empty is recomputed only when one of its evidence rows on this document carries a
date** (its section's, its version's or its document's, the same reading the narrowing uses for a dated witness), or
when the change voided or revived it (`always`).

- Taking a document away removes evidence. It cannot give a date to a statement that has none.
- Giving a document back adds its evidence. It can fill an empty witness only with a date that evidence carries.
- An open statement with an empty witness that the document cannot fill is left out of the recompute, and is not looked
  for among the facts whose witness needs a carrying piece: an empty witness has no piece to carry it.

**Typed rows with an empty witness are recomputed as before.** Two things a recompute does for them do not follow from
their own evidence here:

- A typed row's copied evidence keeps no section date. Its evidence on an undated document shows no date even when the
  statement it follows is dated by its section.
- `reattest_facts` also tidies the uniqueness timelines of the facts it is given. A typed row can sit on one. An open
  statement has no relation type and sits on none.

The open step is where the work was: it reads all evidence of each statement, a typed row that follows statements is
read from its sources.

The other writers of a witness are unchanged. New dated evidence moves the witness when it is written
(`attest_earlier`). A document that takes a new date recomputes the rows dated by their documents and queues the ones
with an empty witness itself (`queue_redated_tx`, RC-028); it leaves open statements to the dating pass, as before.

## Consequences

- Deleting or restoring an undated document no longer reads all evidence of the statements it cites. On lore-security
  that is nearly all of the open step's work.
- A `reattest_facts` task holds fewer facts, and a narrowing that leaves none queues no task. The typed rows with an
  empty witness are still in it.
- An open statement's empty witness that is wrong, with dated live evidence on another document, was repaired before
  whenever one of its documents was deleted or restored. It is no longer repaired by an undated document. No such row was written in
  19,852 runs, so none was repaired in that time either.
- The test `an_empty_witness_is_recomputed_only_when_the_document_can_fill_it` deletes and restores an undated and a
  dated document, checks which facts are queued, and checks after each step that recomputing every fact moves nothing.
  `a_typed_row_with_an_empty_witness_follows_its_restored_statement` restores an undated document whose section dates
  a statement, and checks that the typed row following it is dated again.
