# RC-054 · A recompute commits in bounded runs, and a large binding is a person's

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Binding a signature to a property queues a recompute of the base. The recompute projects every statement under the
signature, one statement at a time, in one transaction under the base's lock.

On the internal cluster on 9 Dec 2026 at 21:33 UTC the aligner bound the signature `ranges` on a test, with 3,050,352
statements, in one judgment of two agreeing votes. Measured on 10 Dec 2026:

- The recompute read 3,598,673 rows into memory at once. The application's memory rose by about 3.8 GiB in two minutes,
  the worker stopped claiming at 85 % of its 8 GiB, and for 93 minutes one job ran while 45,000 waited.
- The projection wrote about 50 statements a second, so the transaction needed about 20 hours. Every restart of the pod
  rolled it back, and the next attempt started from nothing.
- From the judgment until the binding was withdrawn 20 hours later, 23 recomputes of that base failed and none finished.
  The last one that finished, five minutes before the judgment, took 5 minutes 42 seconds.
- Nothing read the typed rows this binding would have made: the caller reads these values from the stored documents.

Reading the rows in pages (#205) bounds the memory. It does not bound the transaction.

## Decision

**A recompute writes at most 10,000 typed rows from bound statements, commits them, and queues the next run in the same
transaction (`materialize::WRITTEN_PER_RUN`).** Until it commits, the run holds row locks on the facts it touched, and
other jobs wait for them. The first limit, 100,000, was a transaction of nearly two hours at the 15 rows a second the
base wrote under load on 10 Dec 2026, and statement extractions waiting for its locks took all 44 pool connections and
stopped the worker. 10,000 rows are about ten minutes there. Nothing else is stored
to resume: a statement that has its typed row is no longer due, so the next run starts with the rest.
**The next run does not repeat the cleanup of sources and rows that no longer hold.** The stopped run did it, and on
that base it took over an hour (RC-052). A binding changed in between has queued a whole recompute of its own.
**The limit counts rows written, not statements read.** A statement that writes nothing, such as a value its datatype
cannot read, is due again on every run; a limit on statements read would stop every run at the same place.
([validated by a_recompute_stops_at_its_limit_and_queues_the_run_that_takes_the_rest](crates/utopia-store/src/materialize_unreadable_tests.rs#L206))
This holds whoever caused the work: the aligner, the ontology, a person, or a signature that grew.

**The aligner binds at most 100,000 statements in one judgment (`phrase_bindings::BIND_AT_ONCE_LIMIT`).** A bounded
recompute no longer stops anything, but three million statements are still some seventeen hours of runs and three
million typed rows, and that much is a person's decision. Two agreeing votes are recorded with the reason
`too_many_statements` and the statement count, the signature is `undecided`, and its fingerprint is stored, so an
unchanged base does not ask the model again. **A person may bind it.**
**A signature that already stands bound the same way is judged again as before, however far it has grown: that projects
nothing new.** ([validated by a_signature_too_large_for_the_aligner_is_left_to_a_person_who_may_bind_it](crates/utopia-server/src/phrase_alignment_tests.rs#L1628))

**The ontology does not bind a declared relation over the limit either. It records the signature as `undecided` with the
same reason,** so the queue shows it where no model is configured. **While the relation stays declared, neither a later
push nor the aligner judges it again.** Without the row every push would count the base's signatures to reach the same
answer (RC-011), and a vote of "none" from the aligner would take it out of the queue.
([validated by the_ontology_does_not_bind_a_declared_relation_over_the_limit](crates/utopia-server/src/phrase_alignment_declared_tests.rs#L683))

The review page shows the server's message when a binding is refused. No binding is refused for its size.

## Consequences

A base with a large backlog is recomputed over several runs. Each run reads the due statements again before it writes,
which took five minutes for 3.6 million on the internal cluster, and typed rows appear run by run.

The rows an approved rule implies are still written in one run, without a limit. The base of the incident has no
approved rule; the same limit can be applied there when a rule matches that many statements.

The limit on a judgment counts one signature. Many signatures bound in one round add up, as the 1,698 signatures with
560,273 statements bound beside `ranges` did; the bounded run is what covers that.

#206 commits a recompute page by page with a stored cursor. It bounds a run by pages rather than by rows written and is
not needed for what this decision covers.
