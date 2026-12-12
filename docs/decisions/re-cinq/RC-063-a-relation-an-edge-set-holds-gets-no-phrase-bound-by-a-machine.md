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

## Consequences

- After a relation's first set, an ontology import or an alignment round leaves its phrase unbound, and the
  caller has nothing to undo. Only the first unbinding, before the first set, stays the caller's step.
- A base whose relation has no edge set is judged as before: the check reads the base's member rows once per judgment that
  proposes a relation.
- Statements of that phrase stay untyped (`none`) while the relation is written as edges. That is the point:
  the edges are the relation's facts.
- The review queue shows the signature as `none` with its reason, so a person sees why it was not bound.

## What this does not decide

- How a caller unbinds a relation's existing signatures before its first set. Lore does it through
  `POST /kbs/{kb}/review/alignment/phrases/{binding_id}` as a person's judgment.
- Whether a relation should stop being written as edges once its last set is deleted. The check reads live
  member rows, so a relation with no set left is judged as before again.
