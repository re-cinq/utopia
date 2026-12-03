# RC-026 · A push recomputes only the witnesses it can move

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

On the internal cluster on 2026-12-03 the `reattest_facts` queue held 18,015 jobs and grew by
1,000 to 2,700 an hour while a test-coverage mirror pushed, against 40 to 150 finished an hour.
Read on the cluster (SELECT only):

- A delete, and a restore from the trash, queue one recompute with every live fact that cites the
  document (RC-010, RC-021): 281 facts on average in the jobs finished that morning.
- A job took 12 minutes at the median, 63 at the 90th percentile and 107 at most. About 30 recompute
  statements ran at once, all waiting on reads from disk.
- The cost sat in a few facts that thousands of documents cite. One typed fact had more than
  200,000 evidence rows and was in 10,139 of the 17,178 queued jobs for its base (59%); others
  had 17,000 to 21,000. Each job read all of their evidence again, while their witness (the earliest
  date among it, April 2026) was older than anything the pushed documents (December 2026) could say.

## Decision

**A delete or a restore queues the recompute only for the facts whose witness it can move, and
skips a fact only while a live piece elsewhere still carries that witness.**

A witness is a minimum: the earliest date among a fact's evidence (open statements, and rows dated
by their documents), or the earliest witness among a typed row's source statements.
`documents::witnesses_that_can_move_tx` recomputes, of the facts that cite the document:

- the facts the delete voided, or the restore revived: their timelines change with them;
- a fact with an empty witness;
- a fact with an evidence row here dated no later than its witness, each row read by the earliest
  date it could stand for (its section's, its version's, its document's): taking it away or giving it
  back can move the minimum;
- a typed row (materialized or implied) that follows a statement recomputed above, when that
  statement's witness, or its evidence here, is no later than the row's;
- every other fact unless a live piece elsewhere proves its stored witness, date and name: an
  evidence row of another live document whose date, and for a statement its section's name, are
  exactly the stored ones, or for a typed row a live source statement with that witness that is not
  recomputed here;
- a typed row following a statement that the step above adds, whatever proved the row: its proof
  may have been that statement.

The stored witness is not trusted on its own. An earlier dating pass can leave it too early
(attestation only moves a witness earlier), a row a person wrote keeps its date when its dated
documents are gone, and a recompute running beside this one may be about to replace it. None of
these has a live piece carrying the stored date, so such a fact is recomputed as before.

The fact and its piece (the evidence row and its document, or the source statement) are locked
`FOR SHARE` until the delete or restore commits, and the piece is checked again on the rows as
locked: a delete or new date of that piece waits, and then finds this fact through its own evidence.
A row another transaction is changing right now is skipped (`SKIP LOCKED`) and proves nothing, so
the check never waits and cannot deadlock with a push.

A restore that its caller follows with new content or a new date in the same transaction (an upload
that matches a deleted document, an RSS item that comes back, a push whose bytes differ) does not
narrow: the witnesses would be read against a date that is about to change, so every citing fact is
recomputed as before. The search is bounded: the fact's first 200 evidence rows or sources, and the base's live
documents of that date through `documents_kb_doc_time_live_idx` (migration 9021); a fact cited by
tens of thousands of documents is found by its date, not by walking its evidence. Not found means
recomputed.

The recompute itself (`reattest_facts`) is unchanged, and so is the inline settle of a direct delete
or restore; both get the shorter list. After any delete or restore of any one document, recomputing
every fact of the base moves nothing (`a_push_again_reattests_only_what_can_move`).

## Consequences

- The fact with 200,000 evidence rows drops out of the pushes that cannot move it: five live April
  documents carry its witness. A push of a December document recomputes the facts it alone says, the
  ones whose witness it holds or that nothing else proves, and the ones it voids or revives.
- A delete or restore runs two more queries inside its transaction, after the timelines are locked:
  one over the document's own evidence (`fact_evidence_document_idx`) and the source links of the
  recomputed statements, one bounded lookup per remaining fact.
- Migration 9021 builds one partial index on `documents` (`CURRENT_SCHEMA_VERSION` 135); like 9019 it is not built concurrently and
  holds writes to `documents` while it builds. Rolling back means a forward migration that drops it.
- A fact whose stored witness is too late because another document was dated earlier without a
  recompute (a content replacement that brings an earlier date) is no longer corrected as a side
  effect of deleting or restoring an unrelated document: a live piece with the stored date still
  proves it. Recomputing the facts of a document whose date moves is a separate change (RC-028).
- No model calls.
