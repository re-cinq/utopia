# RC-072 · A token can move a relation from statements to edge sets

> re:cinq fork only. Status: proposed 2026-12-13. Upstream: not yet proposed.

## Context

A relation moves from statement items to edge sets in the order RC-055 gives: the caller stops pushing the relation
in statement items and tombstones them; the recompute settles and retires the typed rows; the relation's phrase is
unbound; then the first set is written. RC-063 keeps the phrase unbound afterwards. Lore is to do this per
repository in a job of its own, and a job holds a personal token (0014), not a person's session.

Three steps of that order could not be done with a token in `0.1.0-re.104`:

1. **Unbinding the phrase.** `POST /kbs/{kb}/review/alignment/phrases/{binding_id}` took a session only. Finding
   the `binding_id` was not possible for anyone: the alignment queue (`GET /kbs/{kb}/review?queue=alignment`, session
   only) lists the signatures that wait for a person (`alignment_queue::WAITING_PHRASE`), and a signature the ontology
   bound to an `eternal` relation does not wait.
2. **Knowing that the recompute has settled.** `GET /kbs/{kb}/readiness` took a session only and counts documents
   being parsed or extracted. `GET /kbs/{kb}/jobs/{job_id}` (session only) answers for one job, not for the jobs
   that job queues after itself. The store counts queued and running jobs per base for the queue gauge
   (`jobs::queue_depth_by_base`), and no route served it.
3. **Knowing that the typed rows are retired.** `GET /kbs/{kb}/ontology/relation-types/{type_id}/facts` answers
   `total` for every fact of the relation. Once the relation has its first edge, the total no longer says whether a
   statement still projects into it.

## Decision

### A write token decides where a phrase binds

`POST /kbs/{kb}/review/alignment/phrases/{binding_id}` takes a personal token with `write` scope on the terms of
0014 decision 6, as the kind-word decision beside it already does: the owner needs the Editor role on the base, a
read-only token is `403 token_read_only`, a token whose `kb_ids` leave the base out is `403 token_kb_out_of_scope`,
and the audit row `alignment.phrase_decided` carries `detail.token_id`. The request and the answer are unchanged
(`202` with the id of the recompute job).

The judgment is written as a person's (`decided_by = 'person'`), the token's owner. That is what the move needs:
an agent or an ontology import never overwrites a person's judgment, so the unbinding holds (RC-063, context).

- **Why this route and not a narrower one.** A route "keep this relation's phrase unbound" would give a token the
  unbinding only. The move also has to be taken back (bind the phrase again and push statements), and RC-063 already
  names this route as the caller's step. A second route would repeat the decision, its recompute job and its audit
  row for one of the two directions. A write token of an Editor already decides kind words and imports an ontology,
  which binds phrases; deciding one phrase is the same kind of act.

**A token binds no phrase to a relation an edge set of the base holds.** A token's judgment is a person's, but a
service holds the token, and RC-063 keeps a machine from this binding: it would project statements into the relation
the sets write, and the next write of each set would be refused. Through a token the binding is refused with
`422 relation_written_as_edges` and nothing is written. It is not turned into `none`, as a machine's is: the caller
asked for a binding and has to learn that it did not get one. A session binds it as before, on purpose. A token's
unbinding is never refused. A reviewer may loosen this; the safe rule is the default.

- "Holds" is what RC-063 checks (`phrase_bindings::written_as_edges`): a row of `edge_set_members`, of a source of
  the base, on a fact of the relation, whether that fact is live or voided. A set's rows go when the set is written
  again without them or deleted, and with their source. So on the way back the phrase is bound after every set of the
  relation was written again without it; a set whose rewrite or delete did not land keeps the relation held, and the
  binding is refused until it has.
- The check runs under the relation's lock (`edge_sets::lock_relation`) in the transaction of the judgment, as a
  machine's does, so a first set and a token's binding do not both win.

**A token's binding is not held to `BIND_AT_ONCE_LIMIT`** (RC-054). The limit counts every live statement under the
signature, and a statement a source stopped stating stays live: closing it voids the row and writes a closed one
(`temporal::close_superseded`). Only a deleted document or a rejection takes a statement out of the count. A relation
drained by pushing its items again without it therefore keeps its full count, and the limit would refuse the way
back for every signature that ever had more than 100,000 statements. The limit can come once it counts what a
binding would project now.

**The audit row commits with a token's decision.** For a token the row `alignment.phrase_decided` is written in the
transaction of the judgment and its job (`decide_with_delivery_for_token`): it is what names the token, and written
afterwards a failed write would leave a decision nobody can trace. A session's row is written after the commit, as
before.

### Any token finds the judgments on a phrase or a property

`GET /kbs/{kb}/review/alignment/phrases?phrase=<phrase>&property=<key>&limit=&offset=` answers
`{ "bindings": [...], "total" }`. `phrase` is matched after the normalization a judgment uses (case and spacing);
`property` gives the signatures bound to that property now. One of the two is required (`422 filter_required`); an
unknown key is `422 unknown_property`. Each binding carries `id` (what the decision route takes), `phrase`,
`subject_class`, `object_class`, `object_is_value`, `status`, `property`, `direction`, `marks`, `decided_by`,
`decided_at`, `statement_count` and `reason` (`votes.reason`, for example `relation_written_as_edges`). `limit` is 1
to 500, 100 by default. The phrase is folded by the chain a stored phrase went through (Postgres, then `normalize`),
and the property is found by its key alone, without the ontology listing that counts the base's facts (RC-011).

A signature keeps its id and its phrase when it is unbound, so the caller finds it by `property` before the
unbinding and by `phrase` after it.

It is a read on the terms of 0014 decision 7: a session or any live token, Viewer on the base, `404` for a base the
token's `kb_ids` leave out. Votes and example sentences are not in the answer.

### Any token reads what the base still has queued

`GET /kbs/{kb}/jobs/queue` answers the base's queued and running jobs per kind:

```json
{
  "queued": 2, "scheduled": 1, "running": 1,
  "kinds": [
    { "kind": "materialize_typed", "queued": 1, "scheduled": 0, "running": 1, "oldest": "2026-12-13T09:00:00Z" },
    { "kind": "reattest_facts", "queued": 1, "scheduled": 1, "running": 0, "oldest": "2026-12-13T09:01:00Z" }
  ]
}
```

`queued` is due now, `scheduled` is queued with a `run_at` still ahead (a retry after a failure, or work put off),
`oldest` is the earliest `run_at` of the kind. The gauge leaves scheduled jobs out; here they count, because a retry
that waits is work that is not done. Failed and finished jobs are not in the answer. The caller decides which kinds
it waits for. Same read terms as above.

A job is placed in its base by the gauge's rule (`kb_id`, `document_id` or `source_id` in its payload, each a
primary-key lookup). The query reads only queued and running rows, through the partial index
`jobs_pending_kind_stripped_payload_idx` (9015). Measured on a `jobs` table of 2,045,024 rows (2,000,000 done,
45,000 queued, 24 running; Postgres 16 in Docker): 2,655 buffers, 219 ms, most of it the payload match over the
45,000 pending rows. Its cost follows the number of pending jobs of all bases, as the gauge's does every 30 seconds,
and not the size of `jobs`.

### A relation's facts are read by what wrote them

`GET /kbs/{kb}/ontology/relation-types/{type_id}/facts` takes `origin`:

- `origin=statement`: the facts a statement is projected into (a `typed_fact_sources` row).
- `origin=edge_set`: the facts an edge set holds (an `edge_set_members` row, RC-055).

It narrows the page and `total`. Without the parameter the answer is what it was; another value, an empty one
included, is `422 unknown_origin`.

- **Why origin and not a source id.** Both conditions are one lookup per fact by `fact_id` (the primary key of
  `typed_fact_sources`, `edge_set_members_fact`), with no migration. A filter by source would be as cheap for edge
  sets, which name their source, but for statement-made facts it would go from the fact to its statements, their
  evidence, the chunks and the documents of the source, for every fact counted.
- A fact can be in both (a statement attached to a row a set holds, RC-055 "Keeping other engines off edge facts"),
  and in neither (a rule's implied row, a row extraction wrote with evidence). The two counts do not add up to the
  total, and they are not meant to: `origin=statement` at zero says the recompute has retired the relation's
  statement-made rows, whatever the edge sets hold.

### The three reads run on the read pool

The queue read, the phrase read and the facts read narrowed by `origin` go through the interactive pool
(`AppState::interactive_pool`): few connections, and a statement timeout the server enforces. A service asks them
again and again while a backlog lasts, and on the main pool each question would take a connection from the workers
it waits for. Past the timeout, or when the pool frees no connection in time, the answer is `504` with the code
`timed_out`: ask again later. The role check stays on the main pool, as every route's does, and the facts read
without `origin` stays where it was.

### The count by origin and the write check are not the same condition

`origin=edge_set` counts **live** facts of the relation that a member row stands on. The check that refuses a
token's binding (`relation_written_as_edges`) asks for **any** member row on a fact of the relation, live or voided.
A person who voids an edge fact by hand (a rejection) leaves its member row, so the count can be 0 while the binding
is still refused. The caller's rule covers it: refused, push again, which writes the set again or deletes it and
takes the member row along, then bind.

## Consequences

- The move of RC-055 can run as a job with one write token of an Editor: find by property, unbind, wait on the queue,
  check `origin=statement` is zero, write the sets.
- Three routes changed who may call them: the phrase decision (a write token), and two new reads (any token). Every
  other route of the review queue stays session-only.
- No migration and no new index.

## Tests

`crates/utopia-server/src/api/token_edge_switch_tests.rs`:

- `a_write_token_of_an_editor_finds_a_bound_phrase_unbinds_it_and_binds_it_again`
- `a_token_without_the_scope_the_role_or_the_base_decides_no_phrase` (read scope, a viewer's write token, a token
  listing another base, a token of another workspace, the binding reached through another base, a revoked token)
- `a_token_binds_no_phrase_to_a_relation_an_edge_set_holds_and_a_session_may`
- `a_read_token_of_a_viewer_reads_the_phrases_the_queue_and_the_facts_by_origin`
- `a_token_of_another_base_or_another_workspace_gets_404_on_the_three_reads`
- `the_phrase_read_needs_a_phrase_or_a_property_it_knows`
- `the_queue_read_counts_the_base_own_jobs_per_kind`
- `a_relation_facts_are_counted_and_listed_by_what_wrote_them`

`crates/utopia-store/tests/store/a_base_says_what_it_still_has_queued.rs`:

- `a_base_counts_its_due_scheduled_and_running_jobs_per_kind`

`crates/utopia-store/tests/store/a_token_decides_where_a_phrase_binds.rs`:

- `a_token_decision_whose_audit_row_cannot_be_written_is_not_made`
- `a_binding_is_found_by_its_phrase_as_the_statement_spelled_it`
- `a_property_is_found_by_its_key_in_its_own_base_only`

## Not decided here

- A size limit on a token's binding (above), and whether a token should after all bind a relation an edge set holds.
- The other routes a token writes through (kind words, sources, the ontology import, the export) still write their
  audit row after the commit and ignore a failed write.
- A binding adds typed rows, and a recompute that added rows queues the correction agent (`errata_review`), which
  asks the model about documents of sources other than `statements`. That is so for a session's binding too.
- Unbinding every signature of a relation in one call. The caller decides them one by one.
- `GET /kbs/{kb}/readiness`, `GET /kbs/{kb}/jobs/{job_id}`, `GET /kbs/{kb}/jobs/failed` and the review queue itself
  stay session-only. Failed jobs are not in the queue answer: a recompute that failed for good shows as an empty
  queue, and the caller's check of the facts is what catches it.
- A filter of a relation's facts by source.
- A base with very many pending jobs of other bases beside it pays for them in the queue read, as the gauge does.
