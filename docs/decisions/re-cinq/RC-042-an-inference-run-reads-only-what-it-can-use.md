# RC-042 · An inference run reads only what it can use

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

`reasoning::materialize` and `reasoning::run` read every asserted relation fact of a base into memory: about 2.5 million on the
internal cluster. From those rows a run builds the edge list, a span map and a precision map, the set of asserted ids, and the
rules' edge pool. Each check round copied the edge list again. With the 8 GiB limit on the internal cluster, one run alone was
enough to OOM-kill the process: at 12:32:55 UTC on 8 Dec on re.81, and on re.82 at 17:52:44 UTC, right after the full read
ended. [RC-041](RC-041-an-inference-run-leaves-the-runtime-free.md) stops a second run from adding to that peak, but not the
peak of one run.

Most of those facts are of no use to the run. `derive` and the checks skip a fact whose predicate has no axiom, and a rule reads
only the edges of the predicate it joins over. On the internal cluster the largest base has no axiom and no rule at all, and none
of the 82 most common predicates carries an axiom.

## Decision

**A run reads only the relation facts of a predicate that has an axiom, that an axiom lands on (an inverse or a super-property),
or that an enabled rule joins over or concludes.** ([validated by a_run_leaves_facts_no_axiom_or_rule_can_use_unread](crates/utopia-store/tests/store/an_inference_run_reads_only_what_it_can_use.rs#L133))

A base with no axiom and no enabled rule reads no fact at all. ([validated by a_base_with_no_axiom_and_no_rule_reads_no_facts](crates/utopia-store/tests/store/an_inference_run_reads_only_what_it_can_use.rs#L171))

A predicate an axiom lands on is read even without an axiom of its own: an assertion there stops the run from storing a derived
copy of it. ([validated by an_assertion_on_an_inverse_still_blocks_its_derivation](crates/utopia-store/tests/store/an_inference_run_reads_only_what_it_can_use.rs#L196)) ([validated by an_assertion_on_a_super_property_still_blocks_its_derivation](crates/utopia-store/tests/store/an_inference_run_reads_only_what_it_can_use.rs#L236))

A rule's join predicate is read, so the rule still sees its edges. ([validated by a_joined_rule_reads_the_other_side_of_a_declared_edge](crates/utopia-store/tests/a_rule_concludes_a_relation.rs#L552))
A rule's conclusion predicate is read too, so an assertion there stops a derived copy; once the rule is disabled, neither is
read. ([validated by an_overlapping_assertion_on_the_concluded_predicate_stops_its_copy](crates/utopia-store/tests/a_rule_concludes_a_relation.rs#L773))

The predicates come from the axioms and rules the run evaluates, loaded once, and each fact is read together with its predicate's
temporal semantics, so a rule or ontology edit during a run cannot mix two states.

## How it is read

The facts are streamed: each row becomes its edge as it arrives, so the raw rows are not all held next to the edges. A check round
copies the edges only when rule-derived relation edges join them. These two lower the peak further but change no result; they
were measured, not tested: one run over 2.3 million usable facts peaked at 2,354 MiB instead of 2,565 MiB.

## Consequences

- A run's memory and read time grow with the facts it can use, not with the whole base. Measured locally on 2.0 million facts
  without an axiom and 0.3 million with one: 2,585 MiB and 12.1 s before, 307 MiB and 1.6 s after.
- The report's `edges` now counts the facts the run read, not all relation facts of the base. ([validated by a_run_leaves_facts_no_axiom_or_rule_can_use_unread](crates/utopia-store/tests/store/an_inference_run_reads_only_what_it_can_use.rs#L133))
- A new axiom on a predicate makes the next run read that predicate's facts; nothing else needs to change. ([validated by a_run_leaves_facts_no_axiom_or_rule_can_use_unread](crates/utopia-store/tests/store/an_inference_run_reads_only_what_it_can_use.rs#L133))
- A run still reads the whole usable part on every run. An axiom on a very large predicate would bring the peak back; a guard for
  that, or deriving only what changed facts touch, is a separate step.
