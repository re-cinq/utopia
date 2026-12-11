# RC-056 · The aligner does not judge the statements of a structured source

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

A base has two kinds of source. Most deliver documents, and a model extracts statements from the text. A `statements`
source pushes statements a program already made (0054): test coverage, code structure, line numbers.

The phrase aligner reads every signature of a base, a phrase with the classes at both ends, and asks a model twice which
property the phrase means. It did not look at where a statement came from.

On the internal cluster on 9 Dec 2026 one run bound about 1,700 signatures of one base. Among them were `ranges` with
3,050,352 statements and some 700 attribute signatures (`permalink`, `line_start`, `line_end`, `ordinal`, …) with
493,000 statements. All of them were pushed by statements sources. The system that pushes them reads the values back
from the stored items, not from typed rows, so nothing read the typed projection. The projection kept the base's
recompute busy for twenty hours and held up the job queue on 10 Dec (RC-054).

RC-054 bounds what a binding costs. It does not remove the judgment: every new phrase a program pushes is two model
votes, a row in the review queue when the votes differ, and typed rows nobody asked for.

## Decision

**The aligner does not count a statement whose evidence comes only from structured sources.** A structured source is a
`statements` source that has not opted in. Such a statement is not counted into a signature and is not shown as an
example. A signature made of nothing else is not judged: no model is asked and no row is written.
([validated by a_statement_only_a_statements_source_brought_is_not_judged](crates/utopia-server/src/phrase_alignment_tests.rs#L1743))

**A statement that also has evidence from a document is judged as before.**
([validated by a_statement_a_document_also_says_is_judged_as_before](crates/utopia-server/src/phrase_alignment_tests.rs#L1766))
Evidence from a document without a source counts as a document's. On a base with a structured source, a statement
without any evidence is not judged: nothing says it came from a document. Both paths that write an open statement
(extraction and a person's nod to a pending item) write its evidence with it.

**A statements source opts in with `"align_phrases": true` in its config. The default is off.** The switch lives where
`names` (0071) and `extract` live, and is set the same way: when the source is created or with an update, by a person
or a write token. Only the boolean `true` counts; any other value is unset. `Source::phrases_are_judged`,
`judged_statements::STRUCTURED_SOURCE_SQL` and the trigger of migration 9030 decide the same thing and change together.
([validated by a_statements_source_that_opted_in_is_judged](crates/utopia-server/src/phrase_alignment_tests.rs#L1793),
[and by an_opt_in_beside_another_structured_source_waits_for_its_walk](crates/utopia-server/src/phrase_alignment_tests.rs#L1944),
[and by a_source_that_changes_its_switch_has_its_statements_marked_or_unmarked](crates/utopia-store/src/judged_statements_tests.rs#L299))

**The ontology still binds a pushed phrase that names a declared relation (#1242), without a model.** That path reads
the signatures of the pushed document and counts every statement, as before.
([validated by a_declared_relation_from_a_statements_source_binds_and_its_other_phrases_are_not_judged](crates/utopia-server/src/phrase_alignment_declared_tests.rs#L590))

**The ontology takes back a binding it made once the relation stops declaring it.** The aligner used to judge such a
row again after the relation was renamed or its ends were narrowed. For a signature it no longer judges, the aligner's
run records `none` in the ontology's name with the reason `no_longer_declared`, and the recompute retires the typed
rows. When a relation is called the phrase again, the next push binds it again. Such a binding is not put to the
ontology agent either, though it is `none`: it is of statements no model is asked about. A relation renamed after a run
took the ontology's bindings back, while that run asked the model, queues the next run, which takes it back.
([validated by a_binding_the_ontology_took_back_is_not_put_to_the_agent](crates/utopia-server/src/ontology_agent_tests.rs#L1509),
[and by the_ontology_takes_back_a_binding_of_a_structured_source_it_no_longer_declares](crates/utopia-server/src/phrase_alignment_declared_tests.rs#L516))

**The limit on one judgment (RC-054) counts every statement under the signature.** A binding is by signature, so a
signature that a document and a program share projects the program's statements too when it is bound. The model is shown
the judged count and judged examples; the limit of 100,000 is checked against the whole signature. What the aligner
writes carries the whole size too: the review queue shows a person the number of statements a binding by hand would
project, not the sample the model saw.
([validated by the_size_limit_counts_the_statements_the_aligner_does_not_judge](crates/utopia-server/src/phrase_alignment_tests.rs#L1833))

**Which statements the aligner judges is recorded when their evidence is written, not worked out when the
signatures are read.** The first form of this decision worked it out as one set from the evidence when the signatures
were read. On the internal cluster on 11 Dec 2026 that part alone ran into a ten-minute timeout for
re-cinq/lore-security and wrote 4.4 GB of temporary files: it reads every evidence row of the base, and that base has
many times its 6.3 million live open statements in evidence. Where a piece of evidence comes from is known when it is
written and changes only with a source's switch, so it is recorded then, as identity names are (0129):

- `judged_statements(kb_id, fact_id)` has one row per open statement with evidence from a source the aligner reads.
  The signatures join it by key, within the base, and read no evidence but the examples' (RC-023).
  ([validated by the_signatures_to_judge_read_the_marks_once_and_no_evidence_but_the_examples](crates/utopia-store/src/phrase_bindings_judged_plan_tests.rs#L317),
  [and by a_statement_counts_unless_all_its_evidence_is_of_a_structured_source](crates/utopia-store/src/phrase_bindings_judged_plan_tests.rs#L190))
- A trigger on `fact_evidence` writes the row with the evidence. It reads the insert once and picks out the open
  statements first, each by its key; only their documents are looked up, each source once. Most evidence writes mark
  nothing: the provenance copy writes evidence from thousands of documents onto typed rows in one statement (RC-045),
  and for it the trigger looks up no document and no source: its time grows with the rows of the insert, not faster. The first version went through the documents first and
  read the whole insert again for each one, about four million rows for a copy batch of 2,000 rows from 2,000
  documents.
  ([validated by evidence_from_a_document_marks_its_statement_and_evidence_from_a_statements_source_does_not](crates/utopia-store/src/judged_statements_tests.rs#L179),
  [and by evidence_from_many_documents_on_typed_rows_costs_the_trigger_no_more_per_document](crates/utopia-store/src/judged_statements_tests.rs#L428))
- Statements written before the migration are marked by a job, `mark_judged_statements`, that walks the base's
  documents 200 at a time, commits each batch, and queues its continuation after a minute. The migration itself
  writes no row, so Utopia starts at once however large the base is. `judged_statement_backfills` records a base whose
  walk has finished.
  ([validated by a_base_is_marked_by_a_walk_in_batches_and_the_aligner_waits_for_it](crates/utopia-store/src/judged_statements_tests.rs#L228))
- A change of a source's switch queues a walk over that source's documents in the same transaction. Turned on, it
  marks their statements; turned off, it takes the marks back from statements no other judged document says. The
  change and the trigger take the same advisory lock on the source, so evidence written under the old switch is
  committed before the change, and evidence written later reads the new one. A walk that marks queues the aligner
  when it ends, so statements just opted in are judged without waiting for the next push.
  ([validated by a_source_that_changes_its_switch_has_its_statements_marked_or_unmarked](crates/utopia-store/src/judged_statements_tests.rs#L299))
- A structured source that is deleted leaves its documents without a source, and so their statements are judged from
  then on. The deletion queues a walk over the whole base in the same transaction, under the same lock.
  ([validated by the_statements_of_a_deleted_structured_source_are_judged](crates/utopia-store/src/judged_statements_tests.rs#L376))
- **While a base with a structured source has a walk queued or running, or its first walk has not finished, the
  aligner judges nothing for it.** It queues itself half a minute later, as it does while category words are being
  aligned. Judging with incomplete marks would leave document statements out, and a vote of `none` on a signature
  would stand until its inputs changed.
  ([validated by the_aligner_waits_until_the_statements_it_judges_are_marked](crates/utopia-server/src/phrase_alignment_tests.rs#L1905))
- A base without a structured source is read by the statement every other caller uses. It looks at no mark and never
  waits.
  ([validated by the_statement_for_a_base_without_a_structured_source_looks_at_no_mark](crates/utopia-store/src/phrase_bindings_judged_plan_tests.rs#L258),
  [and by a_base_of_documents_does_not_wait_for_marks](crates/utopia-store/src/judged_statements_tests.rs#L276))

**Five gaps around a switch change or a deleted source are open** (found in the reviews of re-cinq/utopia#214; the
repository has no issues, so they are listed in that PR as follow-up work):

- An opt-out walk can take back the mark of a statement that a document is writing evidence for at the same moment.
- An aligner run that a switch change overtakes reads marks the walk has only partly updated. The aligner's check that
  it may start and the marks it reads are not from one state.
- A walk for one source that runs out of attempts leaves the marks partly updated, and the aligner no longer waits.
- A source deleted before its opt-in walk has finished leaves documents without a source that the pending walk no
  longer finds. No walk is queued for them in its place.
- After an opt-out, the ontology agent is still shown the signatures that the aligner stored as `none` or `undecided`
  before, though only that source says them.

**Until they are fixed, change `align_phrases` or delete a statements source only while the base is idle**: no push,
no extraction, no alignment running.

Evidence that goes away is not followed. A statement whose document evidence is deleted stays marked until the
statement itself goes. It is judged as before until then; nothing about it is bound that was not bound before.

Deciding by signature instead, so a group is judged when any of its statements comes from a document, is not cheaper:
whether a group has such a statement is the same question asked of its statements, and the count shown to the model
and checked against the limit would be wrong.

Only the aligner reads the signatures this way. The ontology agent and the push path read all of them, as before.

## Consequences

Signatures of structured sources no longer appear in the review queue as undecided, and the ontology agent, which starts
from signatures judged `none` or `undecided`, is no longer told about them. An attribute pushed as a statement stays an
open statement: it gets no typed row unless its phrase names a declared relation, a person binds it, or the source opts
in.

A state relation is not bound by the ontology, because a binding to it must say which end a single date marks. A
structured source that pushes such a phrase gets no binding for it unless it opts in or a person binds it.

Existing bindings are not changed. A binding the aligner made on a signature of structured sources stays as it is and
is no longer judged again when its property changes; a person may withdraw it. A binding a person made stays, as always.

The read costs more than the plain `signatures` read, but not by a pass over the evidence. Measured on 11 Dec 2026
in a local Postgres 16 (Docker, default settings: `work_mem` 4 MB, no parallel workers) on the plan test's seed scaled
to 7.9 million facts, with 6,341,138 live open statements, 15,047,619 evidence rows and 2,912,147 marks:

| Read | First run | Second run |
|---|---|---|
| `signatures` (today) | 53 s | 45 s |
| `signatures_to_judge` | 65 s | 55 s |

The difference is the hash join on the marks (about 6 s) and a wider sort (about 7 s). No evidence row is read apart
from the three examples of each group. The aligner reads its signatures twice in a run, at the start and at the end.

On the internal cluster on 11 Dec 2026, for re-cinq/lore-security (6.51 million open statements, 40,048 groups; the
133,722 marks written into an unlogged table, since a temp table makes the plan serial): `signatures` 48 s (warm),
`signatures_to_judge` 67 s and 75 s. The plan is parallel (Gather Merge, two workers), with a hash left join on the
marks over a sequential scan.

Marking the 2,912,147 statements of the seed's judged documents in one statement took 140 seconds there. On the
cluster the walk's input is 321,591 evidence rows from 9,571 documents, and marking them in one piece took 50 s. The walk
does the same in batches of 200 documents.

The trigger adds one key lookup per distinct statement and document of an evidence write, and for open statements one
lookup per document and per source. A provenance-copy batch of 2,000 rows from 2,000 documents, all onto typed rows,
measured locally three times (EXPLAIN ANALYZE): 71 ms without the trigger, 74 ms with it, the trigger itself 1.6 ms.
The first version of the trigger took 98 ms of 171 ms, and grew with the square of the documents.

The category-word aligner still judges the category words a structured source pushes. The same check can be applied
there.
