# RC-066 · The governor keeps a pair with an identity side without asking

> re:cinq fork only. Status: proposed 2026-12-12. Upstream: not yet proposed. Changes
> [0071](../0071-a-source-may-declare-its-names-identities.md) decision 7 for a base with governance on.

## Context

[RC-065](RC-065-an-entity-with-an-identity-name-is-no-duplicate-candidate.md) stops new pairs with an identity side.
The pairs already waiting are not touched by it. Measured on the internal cluster on 2026-12-12 (re.103):

- 350,218 of 532,236 pending pairs of re-cinq/lore-security and 102,202 of 336,533 of re-cinq/lore have an identity
  side. All of them are in stage `human`, so the governor (0025) works them off, twelve pairs to a model call, and the
  first stage has no daily limit.
- Over 6 hours of lore-security the governor gave 9,310 verdicts on such pairs: 9,235 `keep` applied, no merge
  applied, 66 merge proposals and 9 others left for a person. 0071 decision 7 means a `same` verdict on such a pair is
  never applied by the machine.
- At the measured rate these pairs are about half of the governor's model calls.

## Decision

**The governor keeps a waiting pair apart without asking the model when one side holds an identity name.** In a
round, after a person's earlier ruling on the same pair and before the batch call, such a pair gets the view `keep`
with confidence 1. It is not sent to the model, gets no second look, and is closed as `kept` with the reason
`identity_name`. The ledger gets a decision `keep`, `applied`, with zero calls, and the audit log a `review.keep`
by the governor.

- A person's ruling comes first: a pair a person decided before follows that ruling.
- What stops the governor from acting by itself stops the rule (0025 decision 4): a reverted merge of either name,
  or people who ruled both ways on the pair. Such a pair goes to the model and to a person as before.
- The rule covers only the pairs the two recall channels queued that RC-065 closes: reason `contains|…` or
  `name_vector|…`. A pair held for a person (`escalate_identity`, `escalate_unsure`, `proposed`), a type-drift review
  (0071 decision 3) and a same-name tie are not covered, with or without a ledger entry.
- Closing the pair and writing its decision are one statement, and the statement checks again that the pair is
  pending, still has a covered reason and one side holds an identity name. A source that stopped declaring
  identities meanwhile leaves the pair in the queue.
- The adjudicator (governance off, or stage `adjudicating`) is unchanged: it still asks the model and holds a `same`
  verdict on an identity entity for a person.

No job and no migration: the rule works on the pairs a round reads anyway, one query per cluster to find the identity
sides. The backlog drains at the pace of the governor's rounds, without model calls for these pairs.

## Consequences

- **The merge proposals for such pairs stop** on a base with governance on: about 0.7 % of the verdicts (66 of 9,310)
  were a proposal a person could accept. A person can still merge two entities by hand.
- `kept` is remembered: recall does not propose the same pair again (`kept_apart_from`). A rule-kept pair is no
  precedent: precedents read only rulings with a person as actor.
- Undo: the rows are found by `reason = 'identity_name'` and can be set back to `pending`.

## Not decided here

- A daily limit for the governor's first stage.
- The same rule for the adjudicator. After RC-065 it rarely sees such a pair.

## Tests

- `a_pair_with_an_identity_side_is_kept_without_asking_the_model`
- `a_pair_of_two_prose_names_is_still_put_to_the_model`
- `a_pair_held_for_a_person_or_queued_for_type_drift_is_not_kept_by_the_rule`
- `a_pair_people_ruled_on_both_ways_is_not_kept_by_the_rule`
- `a_same_verdict_on_an_identity_entity_waits_for_a_person` and `an_identity_source_still_allows_a_kept_verdict` now
  cover the adjudicator only; with governance on they failed against this rule, as intended.
