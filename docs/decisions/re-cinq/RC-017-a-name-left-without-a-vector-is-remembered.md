# RC-017 · A name left without a vector is remembered

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

The `embed_names` job fills name vectors one batch at a time (#1296). It asks
`name_vectors::pending` for the next names of the base that have no vector, and that query leaves
out every name with identity evidence: such a name gets no vector (0071 decisions 4, 5). Leaving a
name out wrote nothing down, so the next batch met the same names again and checked their
evidence again.

Measured on the internal cluster on 2026-12-01: lore-security held 133,351 live names and 30,493
vectors. About 100,000 names come from its identity source (test-coverage) and stay without a
vector for good. The first 2,000 of them carried 675,492 evidence rows, one name 173,288. The
planner turned the "no identity evidence" condition into an anti-join over every identity
evidence row of the base, compared row by row and spilled to temp files. A run took about two
hours (2 running, average 7,905 s), and Otto's base behaved the same. A run holds its snapshot all
that time, which also holds back vacuum, so the rows RC-016 deletes stayed on disk longer.

## Decision

**The backfill writes down a name it skips for identity evidence, with the evidence row that showed
it, and passes the name over while that row still shows it.**

- Migration 9020 adds `name_vector_skips (fact_id, kb_id, chunk_id)`. `chunk_id` names the witness:
  the evidence row `(fact_id, chunk_id)` whose document belonged to an identity source of the base.
  An operational record: not exported, outside 0070's semantic ledger, no foreign key (a row whose
  fact is gone matches no candidate).
- `name_vectors::next_batch` takes the next names with no vector and no standing skip. A skip
  stands while its witness does: the evidence row exists, its document is in the base, and the
  document's source is an identity source. That is three key lookups per skipped name instead of
  reading its whole evidence. For each candidate it looks up one identity evidence row in the
  select list (a lookup by the name's key, not an anti-join), records the ones that have one as
  skipped in the same statement (replacing a lost witness), and returns the others to embed.
- `embed_names` uses it. A batch counts as progress when it embedded or skipped anything, so a
  batch of only skipped names queues the next one.
- `name_vectors::pending` is unchanged. It still answers "which names need a vector" from the
  evidence itself, and the tests that read it keep meaning what they meant.

**Nothing has to tell the table about a change.** Evidence deleted or moved to another fact or
document, a document purged or moved off its source, a source switched off identity or deleted:
each breaks the witness, and the next batch checks the name in full. There is no trigger and no
lock, so no ordering with other writers to get right. A batch that reads while such a change is in
flight may record a witness that is gone a moment later; the next batch sees that and checks again.

An earlier draft of this record kept the table exact with triggers on `fact_evidence` and `sources`
and a per-base advisory lock between them and the batch. Every ordering of that lock against row
locks held by purges, merge reverts, source deletes and base deletes left a deadlock somewhere; the
witness needs none of it.

## Consequences

- Measured read-only on the cluster (2,000 of lore-security's identity names, JIT off): finding a
  witness took 0.72 ms per name, checking a standing one 0.016 ms. The first pass over the backlog
  (about 103,000 names, some 400 batches) finds about 75 s of witnesses; a batch walks past the
  skips before it, which adds up to a few minutes over that pass. After it, a run checks about
  100,000 standing skips in about 2 s warm, plus the names written since. A run took about two
  hours before.
- No model calls are added. The batches of skipped names call no embedding at all.
- A skip row whose witness is gone stays in the table until its name is checked again, which
  replaces or ignores it; a row of a fact that was deleted stays for good. Both are a few dozen
  bytes and match nothing.
