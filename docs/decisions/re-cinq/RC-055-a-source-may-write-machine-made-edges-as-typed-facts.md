# RC-055 · A source may write machine-made edges as typed facts

> re:cinq fork only. Status: proposed (draft, not built). Upstream: not yet proposed.
> Revision 2 (10 Dec 2026): reshaped after review on re-cinq/utopia#212. One request is one whole set, edges carry optional line ranges, names are resolved before the transaction, no job follows a write, and edges are read by name. Two points wait for agreement: the relation rule and the node level (below).

## Context

Lore pushes test coverage to a `statements` source ([0054](../0054-a-source-may-push-statements-in-the-open-contract.md)): which test covers which definition or file, and the line ranges it ran. Every item is a document. It is stored, parsed, chunked and indexed (`process_document`), then extracted (`extract_statements`), then its phrases are aligned, and a bound phrase is projected into typed rows by a recompute ([RC-054](RC-054-a-recompute-commits-in-bounded-runs-and-a-large-binding-is-a-persons.md)).

None of that adds anything to coverage. It is machine-made and exact: the names are identities ([0071](../0071-a-source-may-declare-its-names-identities.md)), the predicates are declared by the imported ontology, and the kind words are bound. On the internal cluster on 10 Dec 2026 one coverage import queued about 45,000 document jobs, and the recompute of one signature (`ranges`, 3.6 million rows) held a base's lock for hours.

The goal on both sides: a link is only an edge that says which lines of one file relate to which lines of another, stored in Utopia, and writing it starts no processing.

## Decision (proposed)

### The write

**`PUT /sources/{source_id}/edge-sets` replaces one whole set under the source's own push key.** Only a `statements` source with `names: identity` takes it; any other is `404`.

```json
{
  "set": "test:src/a.test.ts>src/add.ts",
  "revision": "9f2c…",
  "edges": [
    {
      "subject": { "name": "o/r:src/a.test.ts", "kind": "SourceFile" },
      "predicate": "covers",
      "object": { "name": "o/r:src/add.ts", "kind": "SourceFile" },
      "object_lines": [12, 40]
    }
  ]
}
```

`subject_lines` and `object_lines` are optional, each `[start, end]`, 1-based and inclusive, `start <= end`. Two edges between the same two entities with the same predicate and different ranges are one fact with two member rows.

**Bounds at the door, no parts.** At most 2,000 edges and 256 KiB per request, else `422` with `too_many_edges` or `payload_too_large`. A caller with more splits its data into more set keys; nothing is staged, so no half-written set, interleaved parts or disagreeing `total` can exist. A predicate that fails the relation rule (below) or a kind word not bound to a class is `422` naming it.

**Names are resolved before the transaction.** One query finds the names the base already holds (exact `canonical_name`, the class the kind word is bound to, `merged_into IS NULL`). Each missing name is created through the existing creation path (`resolution::create_entity`, its own short transaction and its own advisory lock per name). The review measured about 25 ms per new name on that path; a first import pays it once per name, outside the replacing transaction. The pushed name's `known_as` fact is marked in `identity_names` when it is written or found unmarked, since an edge name has no evidence and the 0129 trigger, which fires on `fact_evidence`, never sees it. Only that name is marked, not the entity's other names.

**One bounded transaction replaces the set.**

1. `pg_advisory_xact_lock(hashtext('edge-set:' || source_id), hashtext(set))`, so two writers of one set queue.
2. If `edge_sets` records this revision for the set and the set's member rows whose fact is live number `edge_count`, answer `unchanged` and write nothing. A set damaged from outside (a fact voided by another engine) is written again on its next push.
3. For each distinct `(subject, predicate, object)`: the live typed fact of the triple that no statement made (`from_statement_id IS NULL`, not `implied`), else a new one (`layer = 'typed'`, `confidence = 1`, no dates: the relation is `eternal`). A row a statement made is never adopted.
4. Replace the set's rows in `edge_set_members (source_id, set_key, fact_id, subject_lines, object_lines)`.
5. Retract each fact that lost its last member row: `invalidated_at = now()` only when no member row of any set holds it, and it has no `fact_evidence`, no `typed_fact_sources` and no `implied_fact_sources` row.
6. Record `edge_sets (source_id, set_key, revision, edge_count, written_at)`.

The answer is `created`, `updated` or `unchanged`. With names resolved, the review's spike wrote 2,000 edges in about 0.5 s (debug build, local Postgres).

**The revision is equality, not order.** It names the set's content (the caller's hash, ranges included). A request that lands late overwrites a newer set with an older one; the caller serializes its writes of one set (Lore writes a test file under its write lock) and does not retry across a newer write.

**No job follows a write.** No document, chunk, extraction, alignment, recompute or derivation run. A derivation run reads every live typed fact of the base ([RC-037](RC-037-a-cleanup-queues-its-derivation-run.md)); a full import would queue it once per debounce window. If a base wants rules over edge facts, that is a later opt-in per base, not part of this route.

### Delete and read

**`DELETE /sources/{source_id}/edge-sets?set=<key>`** is the same as writing the set with no edges. The set key is a query parameter because it holds `/`, as the read by external id does.

**`GET /kbs/{kb}/sources/{source_id}/edges?name=<entity name>`** answers every live edge of the source that touches the entity at either end: `{ "edges": [{ "set", "subject", "predicate", "object", "subject_lines", "object_lines" }] }`, at most 1,000 a page with a cursor, under the reader rule of `entity_neighbours` ([RC-043](RC-043-an-entitys-neighbours-over-one-predicate-are-read-on-their-own.md)). It is "all links of this file" in one call, and how a caller finds the sets to rewrite when a file changes. `entity_neighbours` keeps answering these facts as it answers any typed fact.

**Deleting a source runs the retraction of step 5 for each of its sets before the cascade** (`sources::delete`), so no fact stays live with no owner.

### Keeping other engines off edge facts

The other engines find facts by subject, relation and object and do not know the member table. Each case below was checked in the code at `5e694fbc`:

| Engine | What it does to a row | Decision |
| --- | --- | --- |
| Recompute, step 2 (`materialize.rs`) | voids a typed row with `from_statement_id` or `implied` and no source row | Step 3 above never adopts such a row, so an edge fact never matches. Step 2 also gains `NOT EXISTS` a member row, for a row a statement later attaches to. |
| Extraction (`insert_fact_on`) | reuses any live row of the same triple, then adds evidence | It can attach evidence to an edge fact. Document deletion then voids it: document deletion spares a fact with a member row. |
| Date rewrites (`rewrite_end_tx`, `correct_interval`, `rewrite_start`, date refinement in `insert_fact_on`) | mint a new fact id and copy evidence and sources | Not reachable for an undated `eternal` row: `insert_fact_on` normalizes `eternal` to no dates. `correct_interval` is a person's edit; it is refused on a fact with a member row. |
| Merge (`merge_entities`) and its retraction (`rehome_tx`) | voids self-loops and one of two identical rows; rehoming mints a new id | Accepted: identity names propose no duplicate pairs, so a merge of edge entities is a person's act. Member rows left on a voided id are healed by step 2's count check on the next push of the set. |
| Close unconfirmed ([RC-004](RC-004-a-source-closes-its-unconfirmed-facts.md)), decay ([RC-003](RC-003-a-source-may-decay.md)) | need evidence or documents | An edge fact has neither; nothing to do. |

Membership is the marker. `attested_by` is left alone.

### Point for agreement 1: the relation rule

**Proposal: a set accepts a predicate only when it is a relation declared `eternal` and no `phrase_bindings` row with status `bound` points at it.**

- `eternal` and undated means no timeline engine ever rewrites the row, which removes the recompute and the date-rewrite cases.
- No bound phrase means no statement of the base can be projected into the same relation, so edges and statements never share a fact. Lore's `covers`, `defines`, `references`, `contains`, `validated_by`, `violated_by` and `implemented_by` are all declared `eternal` (ontology `utopia:temporal "eternal"`), but their phrases are bound today by the ontology import (RC-054). A relation therefore moves over in this order: the caller stops pushing the relation in statement items and tombstones them; the source is swept and the recompute settles, retiring the typed rows; a person unbinds the phrase; then the first edge write.
- Alternative considered: accept any `eternal` relation and rely on "never adopt" (step 3) alone. Simpler switch-over, but a relation then has two kinds of rows for one triple while both writers are live, and readers would see both. Rejected for that.

### Point for agreement 2: the node level (to decide together)

Lore's runner measures coverage per test file: every test of a file is given the whole file's covered lines (`lore-code-trace`, `report_execution.go`). The per-test, per-definition `covers` edges of today repeat one fact once per test.

| Option | Nodes and edges | What it costs |
| --- | --- | --- |
| **A. Tests and definitions** (as today) | `<test> covers <definition>`, `<test> covers <file>` for lines outside definitions, ranges counted from the definition | The most edges: tests × definitions per file, the same coverage repeated for every test of a file. Ranges relative to definitions move when a definition moves. Needs the definitions of every covered file at write time. |
| **B. Files with ranges** | `<test file> covers <source file>`, `subject_lines` absent, `object_lines` = each merged covered range | The fewest edges: one fact per (test file, source file), one member row per range. Which *test* covers a line becomes "the tests of the test files that cover it", which is what the runner measured. Lore maps lines to definitions at read time from the `code:` items it already reads for `definitions()`. |
| **C. Files with ranges, one row per test** | as B, with `subject_lines` = the test's own lines | Keeps a test identifiable on the edge, at B's rows × tests per file, for no information the runner has. Worth it only once a runner measures coverage per test. |

`callers` reads `references` between definitions, and the code part of context assembly reads `graphContext` (derived spec documents); neither reads coverage. So the node level of coverage does not touch them. It would if `references` moved to files too: then `callers` loses its definitions, and that is the real cost of B as a rule for every relation.

**Recommendation (not decided):** B for coverage now, set key `test:<test file>><covered file>`; definitions stay the nodes of `references` and `defines` until `callers` can map lines to definitions itself; C when a runner reports per-test coverage. Numbers for re-cinq/lore-security (local full run: 2,146 test files, 18,116 tests, 2,438 covered files): per (test file, covered file) A gives p50 11, p99 191, max 873 edges, but 68 of 116,138 sets pass 256 KiB on long test names; B gives p50 3, p99 26, max 59 member rows, 494,181 in all; C gives p99 403, max 6,876, 43 sets over 2,000. Today's item route carries 4.8 million range values.

## Consequences

- A full coverage import is one bounded request per (test file, covered file) pair, a few hundred milliseconds each, with no job behind it.
- Line ranges live on the edge, in Utopia. Lore's own copy (`lore.utopia_coverage_by_file`) becomes a second store of the same data and is retired once reads move to the read by name.
- Readers that read evidence (search, chat citations) do not see edge facts as quotes. The graph, `entity_neighbours`, the entity detail and the read by name do.

## Open questions

- Whether a person's edit of an edge fact (retype, rename the entity) should be refused or allowed and healed by the next push.
- The page size and order of the read by name.
- Whether the derivation opt-in is wanted at all.
