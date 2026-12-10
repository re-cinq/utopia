# RC-055 · A source may write machine-made edges as typed facts

> re:cinq fork only. Status: proposed (draft, not built). Upstream: not yet proposed.

## Context

Lore pushes test coverage to a `statements` source ([0054](../0054-a-source-may-push-statements-in-the-open-contract.md)): which test covers which definition or file, and the line ranges it ran. Every item is a document. It is stored, parsed, chunked and indexed (`process_document`), then extracted (`extract_statements`), then its phrases are aligned, and a bound phrase is projected into typed rows by a recompute ([RC-054](RC-054-a-recompute-commits-in-bounded-runs-and-a-large-binding-is-a-persons.md)).

None of that adds anything to coverage. It is machine-made and exact: the names are identities ([0071](../0071-a-source-may-declare-its-names-identities.md)), the predicates are declared by the imported ontology, and the kind words are bound. On the internal cluster on 10 Dec 2026 one coverage import queued about 45,000 document jobs, and the recompute of one signature (`ranges`, 3.6 million rows) held a base's lock for hours. [RC-047](RC-047-a-re-push-does-only-the-work-its-new-version-changed.md) left open whether a version should be compared before it is processed at all; for this kind of data the answer is that it should not be a document.

The reader already accepts a typed fact without a statement behind it: `entity_neighbours` ([RC-043](RC-043-an-entitys-neighbours-over-one-predicate-are-read-on-their-own.md)) answers a fact whose `predicate_id` names a relation with the asked key, with or without `typed_fact_sources`.

## Decision (proposed)

**`PUT /sources/{source_id}/edge-sets` writes one part of an edge set under the source's own push key.** Only a `statements` source with `names: identity` takes it; any other is `404`.

```json
{
  "set": "test:src/a.test.ts",
  "revision": "9f2c…",
  "part": { "seq": 1, "total": 3 },
  "edges": [
    ["o/r:src/a.test.ts::adds", "Test", "covers", "o/r:src/add.ts#add", "CodeDefinition"],
    ["o/r:src/add.ts", "SourceFile", "defines", "o/r:src/add.ts#add", "CodeDefinition"]
  ]
}
```

**Bounds at the door.** At most 2,000 edges and 256 KiB per part, and at most 25 parts per revision, so at most 50,000 edges per set; past either the part is `422` with `too_many_edges` or `payload_too_large`. A predicate that is no relation of the base's ontology, or a kind word that is not bound to a class, is `422` naming it: nothing is guessed, nothing goes to review.

**A set is replaced whole, once its last part is in.** Parts of one `(source, set, revision)` are staged (`edge_set_parts`, one row per part, a re-sent part overwrites itself) and answered `staged`. The part that completes the revision runs one transaction:

1. Find each named entity by its exact name in the base, or create it with the class its kind word is bound to (identity names: no name vector, no duplicate pair).
2. For each edge, find the live typed fact `(kb, subject, predicate_id, object)`, or insert one with `confidence = 1`, `attested_by = 'edge-set'`, no `from_statement_id`.
3. Replace the set's members (`edge_set_members (source_id, set_key, fact_id)`) with the edges of this revision.
4. Invalidate (`invalidated_at = now()`) each fact that was a member of this set before, is not now, and is a member of no other set and has no evidence row.
5. Record the revision on `edge_sets (source_id, set_key, revision, edge_count, written_at)` and drop the staged parts.

The answer is `created`, `updated`, or `unchanged` when the revision is the one recorded, which writes nothing. The transaction touches at most 50,000 members and the facts they name, and takes no base-wide lock.

**`DELETE /sources/{source_id}/edge-sets/{set}`** is the same as writing the set with no edges. Deleting the source deletes its sets, and invalidates their facts by the same rule as step 4.

**No document, chunk, job, extraction, phrase alignment or recompute.** The fact is typed when it is written. A derivation run is queued for the base after a set changed, debounced as a cleanup's is ([RC-037](RC-037-a-cleanup-queues-its-derivation-run.md)), since rules may read typed facts.

**Sweeps leave edge facts alone.** An edge fact has no evidence row, so it is never unconfirmed ([RC-004](RC-004-a-source-closes-its-unconfirmed-facts.md), [RC-005](RC-005-a-typed-fact-is-as-confirmed-as-its-statement.md)); the missing-document cleanup has no document of it to delete; decay ([RC-003](RC-003-a-source-may-decay.md)) counts documents. The entity panel lists the fact with its source as `edge-set <set>` where it would list evidence.

## Consequences

- A full coverage import of a large repository is a few hundred requests of bounded transactions, instead of tens of thousands of document jobs and a recompute.
- Line ranges are not an edge and are not sent. Lore keeps them in its own index.
- Readers that read evidence (search, chat citations) do not see edge facts as quotes. The graph, the neighbours read and the entity detail do.

## Open questions

- Whether `edge_set_members` should hold an edge two sets both state once per set (as above) or once per fact with a count.
- Whether the derivation run after a set needs to wait for the whole report rather than each test file.
- Whether `attested_by` is the right column for the marker, or a new `origin` column is clearer.
