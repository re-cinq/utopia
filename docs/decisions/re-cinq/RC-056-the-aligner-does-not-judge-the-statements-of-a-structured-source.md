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
([validated by a_statement_only_a_statements_source_brought_is_not_judged](crates/utopia-server/src/phrase_alignment_tests.rs#L1725))

**A statement that also has evidence from a document is judged as before.**
([validated by a_statement_a_document_also_says_is_judged_as_before](crates/utopia-server/src/phrase_alignment_tests.rs#L1748))
A statement without evidence is judged as before too. Evidence that names no document says nothing either way.

**A statements source opts in with `"align_phrases": true` in its config. The default is off.** The switch lives where
`names` (0071) and `extract` live, and is set the same way: when the source is created or with an update, by a person
or a write token. Only the boolean `true` counts; any other value is unset. `Source::phrases_are_judged` and
`phrase_bindings::STRUCTURED_SOURCE_SQL` decide the same thing and change together.
([validated by a_statements_source_that_opted_in_is_judged](crates/utopia-server/src/phrase_alignment_tests.rs#L1775),
[and by only_a_base_with_a_structured_source_is_read_with_the_source_check](crates/utopia-store/src/phrase_bindings_judged_plan_tests.rs#L287))

**The ontology still binds a pushed phrase that names a declared relation (#1242), without a model.** That path reads
the signatures of the pushed document and counts every statement, as before.
([validated by a_declared_relation_from_a_statements_source_binds_and_its_other_phrases_are_not_judged](crates/utopia-server/src/phrase_alignment_declared_tests.rs#L569))

**The ontology takes back a binding it made once the relation stops declaring it.** The aligner used to judge such a
row again after the relation was renamed or its ends were narrowed. For a signature it no longer judges, the aligner's
run records `none` in the ontology's name with the reason `no_longer_declared`, and the recompute retires the typed
rows. When a relation is called the phrase again, the next push binds it again.
([validated by the_ontology_takes_back_a_binding_of_a_structured_source_it_no_longer_declares](crates/utopia-server/src/phrase_alignment_declared_tests.rs#L496))

**The limit on one judgment (RC-054) counts every statement under the signature.** A binding is by signature, so a
signature that a document and a program share projects the program's statements too when it is bound. The model is shown
the judged count and judged examples; the limit of 100,000 is checked against the whole signature.
([validated by the_size_limit_counts_the_statements_the_aligner_does_not_judge](crates/utopia-server/src/phrase_alignment_tests.rs#L1814))

**Which statements are left out is worked out as one set, not asked per statement.** The set is the statements with
evidence in a document of a structured source, except those with evidence in any other document of the base. Both
halves start from the documents and read the evidence in one pass or once per document. Asked per statement it would be
the plan RC-023 removed, on a base of 6.3 million live open statements.
([validated by the_source_check_reads_the_evidence_by_document_not_by_statement](crates/utopia-store/src/phrase_bindings_judged_plan_tests.rs#L389),
[and by a_statement_counts_unless_all_its_evidence_is_of_a_structured_source](crates/utopia-store/src/phrase_bindings_judged_plan_tests.rs#L180))
A base without a structured source is read by the statement every other caller uses, without the check.
([validated by a_base_without_a_structured_source_is_read_as_before](crates/utopia-store/src/phrase_bindings_judged_plan_tests.rs#L246))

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

On a base with a structured source the aligner's read of the signatures reads the base's evidence once more. Measured
on 11 Dec 2026 in a local Postgres 16, on the seed of the plan test with 481,606 live statements and 1,142,857 pieces of
evidence, of which 235,636 statements were left out: 2.4 seconds without the check, 4.2 seconds with it. The plan read
the evidence in one pass and once for each of the 20 documents of the structured source. The time grows with the
evidence, as the read without the check grows with the statements; it is not measured on the internal cluster yet.

The category-word aligner still judges the category words a structured source pushes. The same check can be applied
there.
