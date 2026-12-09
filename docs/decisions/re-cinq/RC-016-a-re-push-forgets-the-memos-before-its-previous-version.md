# RC-016 · A re-push forgets the memos before its previous version

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

A pushed statements item remembers, per chunk, which fact each statement wrote and which entity each
name resolved to (migration 9012, `pushed_statement_writes` and `pushed_entity_handles`). A re-push reads that memo to carry unchanged statements over.

It reads the memo of **one** chunk: `pushed_memo::PREVIOUS_CHUNK_SQL` picks the most recently
superseded chunk of the document that was extracted and had statements recorded. `carry_over` copies
what it reuses onto the new chunk, so the new chunk's memo is complete and the next re-push reads
that one. The memos of every version before the previous one are read by nothing, and nothing
deleted them short of purging the whole document.

Measured on the internal cluster on 2026-11-30 (samples of 1%): `pushed_statement_writes` held
29.1 million rows in 12 GB and `pushed_entity_handles` 10.9 million rows in 4.7 GB, and about 87%
and 92% of those rows belonged to superseded chunks, nearly all in one base whose test items carry
up to 200 statements and get a new version whenever a covered line moves. One item of that base had
26 versions in seven days, each a full copy of its memo.

## Decision

**A document keeps the memos of its live chunks and of its previous version, and no others.**

- `pushed_memo::forget_older(document)` deletes the memo rows of every superseded
  chunk that has a later superseded chunk which was extracted and had statements recorded. That later
  chunk is the only one `PREVIOUS_CHUNK_SQL` can pick, so the next carry-over reads what it read before.
- The extraction of a pushed item calls it after its writes, so the lock never holds them back past
  a concurrent delete. A failure there is logged and does not fail the extraction.
- The daily `prune_superseded` job calls `forget_older_in_base` for its base: one pass over the
  base's superseded chunks, oldest first, a document at a time. It runs after the blob cleanup, and a
  failure is logged, so it never holds back or skips that cleanup. It reaches the documents no push
  reaches any more, and clears what was written before this change.
- **A deleted document is left whole.** A restore makes its chunks live again, and RC-007 leaves it
  whole for the same reason.
- **Evidence, role words and the chunk row stay.** RC-004 and RC-006 close a fact on the evidence a
  superseded chunk still holds, and RC-007 keeps the row for it. Only the memo goes.

It runs in a transaction of its own. It locks the document `FOR SHARE` first, so it waits for a
soft delete (which supersedes the live chunks and would make the previous version look older) and
for a purge (instead of meeting it halfway through its cascade). It picks only chunks that still
hold a memo, so a re-push does not hand the already forgotten versions to the deletes again, and
deletes from the two tables in the order a chunk's deletion cascades into them.

A re-push picks the previous version and reads its memo in one statement, so a forget that
commits meanwhile cannot empty what it read.

No migration. Nothing is rewritten: a row is deleted or left as it was.

## Consequences

- The memo tables stop growing with the number of versions: they hold at most two versions per document.
- Deleting does not shrink the tables on disk. The space is reused by later writes; returning it to
  the volume takes `VACUUM FULL` or `pg_repack`.
- The first daily pass on a base with a large backlog deletes many rows, a document per
  transaction. On the base measured above that is about 35 million rows.
- If every fact of the previous version's statements is deleted, `PREVIOUS_CHUNK_SQL` falls back to an
  older version, whose memo is now gone. The re-push then carries nothing over and writes its
  statements as new ones. Before this change it would have reused the older version's facts, where
  they still lived.
- The daily pass reads every superseded chunk of the base once, also when there is nothing to forget.
- The daily pass rides on `prune_superseded`, which is only queued where `UTOPIA_SUPERSEDED_VECTOR_DAYS`
  is set. The internal cluster sets it (7 days); a deployment without it forgets only on re-push.
- A version whose push recorded names but no statements is never a "later previous", so a chain of
  such versions keeps its entity memos. They are small next to the statement memos.

## Open questions

- Whether `fact_evidence` and `statement_qualifiers` on superseded chunks of a statements source
  need the same treatment. About 78% of the 70.7 million evidence rows pointed at superseded chunks
  in the same measurement. RC-007's open question covers the same ground.

*Revised 2026-12-09 by [RC-046](RC-046-a-re-push-moves-the-evidence-of-what-it-did-not-change.md).* A re-push now moves the evidence and role words of what it carries over off the previous version's chunk. "Evidence, role words and the chunk row stay" still holds for what this record deletes: forgetting a memo removes no evidence. But a superseded chunk now keeps only the evidence of the facts its next version stopped stating, so the open question on evidence of superseded chunks is answered for the facts a re-push carries over.
