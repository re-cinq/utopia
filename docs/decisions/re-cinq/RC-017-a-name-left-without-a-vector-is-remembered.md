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

**The backfill writes down a name it skips for identity evidence, and the next batch starts after it.**

- Migration 9020 adds `name_vector_skips (fact_id, kb_id)`, an operational record: `kb_id` copied
  from the fact, not exported and outside 0070's semantic ledger. It has **no foreign key to the
  fact**: the check would make a batch wait for the fact's row lock while it holds the base lock
  below, and a transaction holding that row lock (a reverted merge rehoming the name, a delete) waits
  for the base lock in its trigger, a deadlock. A skip row implies identity evidence on its fact, and
  deleting the fact cascades to that evidence, so the evidence trigger removes the row anyway.
- `name_vectors::next_batch` takes the next names with neither a vector nor a skip row, checks each
  one's identity evidence in the select list (a lookup by the name's key, not an anti-join), inserts
  the identity ones into `name_vector_skips` in the same statement, and returns the others to embed.
- `embed_names` uses it. A batch counts as progress when it embedded or skipped anything, so a
  batch of only skipped names queues the next one.
- `name_vectors::pending` is unchanged. It still answers "which names need a vector" from the
  evidence itself, and the tests that read it keep meaning what they meant.

**A skip row only says "had identity evidence when it was checked".** It is dropped where that may
stop being true, and the name is checked again by the next batch:

- evidence of the name is deleted (a purge, a reverted merge, a base reset, the fact going away) or
  an update moves it to another fact or document: statement triggers on `fact_evidence` with
  transition tables drop the rows of the facts it took evidence from (an attestation or quote edit
  forgets nothing);
- a source stops being an identity source, or an identity source is deleted: a row trigger on
  `sources` drops the skip rows of the whole base. Rebuilding them costs one pass; finding the names
  that source touched would cost the lookup this record removes.

The batch and the triggers take an advisory lock on the base (class 9020): the batch the shared
side for its transaction, taken before its query, a trigger the exclusive side before it deletes.
Deleting a source takes it in `sources::delete`, before its delete takes any row lock, not in the
trigger: a base delete cascading into its sources would otherwise hold it while still waiting for
document rows a concurrent purge holds, and the purge waits for it in its evidence trigger. A base
delete needs no lock, since its facts go and with them every name a skip row could stand for.
Whichever comes second waits for the first to commit. So a batch never records a name whose
evidence a concurrent transaction is removing (its snapshot comes after that commit), and a trigger
always sees the skip rows a running batch wrote.

Adding identity evidence needs nothing: the name had no vector to begin with, or
`drop_for_document` / `drop_for_source` / `drop_with_identity_evidence` remove it as before, and the
next batch records the skip.

## Consequences

- Measured read-only on the cluster: one batch of 256 names took 3.6 s (2.2 s of it JIT), about
  4 ms per evidence check. The first pass over lore-security's backlog is about 400 batches, some
  20 minutes; after that a run only checks names written since.
- No model calls are added. The batches of skipped names call no embedding at all.
- An evidence delete or move, or a source change, waits for a running batch of its base (a few
  seconds), and a batch waits for them. The batch takes no row lock while it holds the base lock, so
  the two cannot deadlock.
- A batch that records a fact while another transaction deletes that fact can leave a row that
  points at nothing (the deleting trigger finds no base to wait for). It matches no name and is
  harmless.
- The statement triggers on `fact_evidence` run on every delete and update of that table. Deletes
  are rare (purges, merge reverts, base resets); a purge's cascade builds one transition table and
  deletes from `name_vector_skips` by its key. Updates (attestations, quote edits) compare old and new
  rows and, keeping fact and document, forget nothing and take no lock.
