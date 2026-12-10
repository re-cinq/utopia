# RC-052 · One judgment binds at most 100,000 statements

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

Reading the rows in pages (#205) bounds the memory. It does not bound the transaction.

## Decision

**One judgment binds at most 100,000 statements (`phrase_bindings::BIND_AT_ONCE_LIMIT`).** At 50 statements a second
that is about half an hour of projection. The largest signature bound on that base before the incident had 41,573.

**The aligner leaves a larger signature to a person.** Two agreeing votes are recorded with the reason
`too_many_statements` and the statement count, the signature is `undecided`, and its fingerprint is stored, so an
unchanged base does not ask the model again.
**A person who binds it is refused with the count and the limit, by every path that writes a binding.**
**A signature that already stands bound the same way may be judged again, however far it has grown: that projects nothing
new.** ([validated by a_signature_too_large_to_bind_at_once_is_left_to_a_person_who_is_told_why](crates/utopia-server/src/phrase_alignment_tests.rs#L1629))

**The ontology does not bind a declared relation over the limit either.** It writes no row, and the aligner records the
signature for a person on its next round. ([validated by the_ontology_does_not_bind_a_declared_relation_over_the_limit](crates/utopia-server/src/phrase_alignment_declared_tests.rs#L526))

## Consequences

A signature over the limit is not projected into typed rows until the recompute commits its work in pieces and resumes
after a stop (#206). Its statements stay in the open graph and in the stored documents. The limit can be raised, or
dropped for a person, once that is in.

A signature bound below the limit keeps growing with every push. That is safe: each recompute projects only the
statements that arrived since the last one.

The limit counts one signature. Many signatures bound in one round can still add up to a long recompute: the round of
9 Dec bound 1,698 signatures with 560,273 statements besides `ranges`.
