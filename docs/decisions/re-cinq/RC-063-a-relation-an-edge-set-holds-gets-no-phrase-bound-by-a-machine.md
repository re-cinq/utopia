# RC-063 · A relation an edge set holds gets no phrase bound by a machine

> re:cinq fork only. Status: proposed 2026-12-12. Upstream: not yet proposed.

## Context

RC-055 lets a source write machine-made edges as typed facts. A set accepts a predicate only while no
phrase binding with status `bound` points at it, so that edges and statements never share a fact
(`edge_sets::check_relation_rule`, answer `422 predicate_phrase_bound`).

A caller that moves a relation from statement items to edges (Lore, for test coverage and document links)
therefore takes the relation's phrase off it first: a person's judgment `none` on each signature that was
bound to it. That judgment holds, since an agent or the ontology never overwrites a person's.

It does not hold for a signature that did not exist yet. A new ontology version that widens a relation's
domain (Lore's version 13 lets a `Spec` or a `SourceFile` be `validated_by` a file), or statements between
two classes that had none before, bring new signatures of the same phrase. The ontology import binds a
declared relation's signatures (`decided_by = 'ontology'`, reason `declared_relation`), and the aligner may
bind it by vote. The first such binding makes the next write of every set of that relation fail, and someone
has to find and undo it by hand.

## Decision

**Neither the ontology nor the aligner binds a phrase to a relation an edge set of the base holds.**
`phrase_bindings::decide_on`, the one writer of a judgment, checks whether any `edge_set_members` row of a
source in the base stands on a fact of the relation. If one does and the judgment is not a person's, it is
written as `none` instead, with the reason `relation_written_as_edges`, the relation it proposed and the
votes it came with, and with its basis, so the aligner does not ask again.
([validated by neither_the_ontology_nor_the_aligner_binds_a_phrase_to_a_relation_a_set_holds](../../../crates/utopia-store/tests/store/a_source_writes_its_edge_sets.rs))

**A person still may.** A person who binds such a signature does it on purpose; the next write of a set of that
relation is then refused, as before.

**A first set and a machine's binding do not both win.** A machine's binding takes one lock per base and relation
(`edge_sets::lock_relation`) exclusive, a set write takes it shared, both to the end of their transaction, and the
write checks the relation rule again under it. Whichever comes second sees what the first committed: the binding is
kept off, or the set is refused. Writes of different sets of one relation do not wait for each other. A write
refused under the lock has already resolved its names; the entities it created stay for its next write.
([validated by a_first_set_written_while_a_machine_binds_the_relation_waits_and_is_refused](../../../crates/utopia-store/tests/store/a_source_writes_its_edge_sets.rs))

**The ontology does not propose it again.** A signature the ontology was kept from binding counts as settled while the
relation still declares that same relation, so the next push does not count the base's signatures to reach the same
answer; once another relation is declared for it, it is judged again.
([validated by a_signature_kept_off_a_relation_an_edge_set_holds_is_not_proposed_again](../../../crates/utopia-server/src/phrase_alignment_declared_tests.rs)) The ontology agent does not propose a shape for it either: the signature has its relation.

## Consequences

- After a relation's first set, an ontology import or an alignment round leaves its phrase unbound, and the
  caller has nothing to undo. Only the first unbinding, before the first set, stays the caller's step.
- A base whose relation has no edge set is judged as before: the check reads the base's member rows once per judgment that
  proposes a relation.
- Statements of that phrase stay untyped (`none`) while the relation is written as edges. That is the point:
  the edges are the relation's facts.
- The row carries its reason in `votes`, so anyone reading the binding sees why it was not bound.

## What this does not decide

- How a caller unbinds a relation's existing signatures before its first set. Lore does it through
  `POST /kbs/{kb}/review/alignment/phrases/{binding_id}` as a person's judgment.
- What happens once a relation's last set is deleted. New signatures are judged as before again, since the check
  reads live member rows; a signature kept off before stays `none` until a person or a change of the relation sends it
  back to the aligner.
- Showing these rows in the review queue. The queue lists no `none` row today, so a person finds them only through the
  binding itself.
- The cost of the check on a base with many edge rows: for a relation no set holds it reads the base's member rows.
- A merge that turns a relation's last edge into a self-loop removes its member row, a machine may then bind the
  phrase, and the undo gives the edge back without the lock or the check; the next set write is then refused.
- Over `BIND_AT_ONCE_LIMIT`, the ontology and the aligner write `undecided` with no relation before this check sees
  the relation, so such a signature goes to a person instead of being kept off.
- A judgment kept off still makes `decide` answer `true`, so the aligner counts it as bound in its tally and log.
