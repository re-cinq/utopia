# RC-065 · An entity with an identity name is no duplicate candidate

> re:cinq fork only. Status: proposed 2026-12-12. Upstream: [0071](../0071-a-source-may-declare-its-names-identities.md)
> leaves this open ("Containment for identity names. `containment_reviews` still runs for them."); not yet proposed there.

## Context

A source may declare its names identities (0071): each name it pushes is one thing. 0071 took such names out of
name-vector recall (decisions 4, 5), out of the single-candidate split (decision 2) and out of the automatic merge
(decision 7: a `same` verdict on a pair with an identity side waits for a person). It left the containment search
running for them, as a separate decision.

Measured on the internal cluster on 2026-12-12 (re.103), pending pairs in `resolution_reviews`:

| base | pending | with an identity side | identity side is the new entity | of those `contains` |
| --- | --- | --- | --- | --- |
| re-cinq/lore-security | 532,236 | 350,218 (66 %) | 344,791 | 341,364 |
| re-cinq/lore | 336,533 | 102,202 (30 %) | 84,851 | 84,709 |

- Nearly all of them come from one path: an identity name that has no holder yet is created by
  `resolve_identity_name` through `resolve_type_drift`, and that path ran `containment_reviews` for the new entity.
  Each new statement, definition, test or file name was paired with up to four entities whose names contain it or
  are contained in it.
- The rest: a prose mention that spells an identity name exactly attaches to its entity and then asked for
  name-vector neighbours (about 1,800 of the newest 20,000 pending pairs of lore-security), and an identity entity
  that also carries a prose alias was returned by the alias (about 80 of them).
- The adjudicator's verdicts on pairs with an identity side, 6 hours of lore-security: 9,310 verdicts, 9,235 `keep`
  (99.2 %), no merge applied, 66 merge proposals left for a person. Decision 7 of 0071 already means none of them can
  merge by itself.
- These pairs were about half of the governance model calls after 2026-12-09, when the model moved to Vertex AI.

Why the earlier decisions did not stop it: each one closed one channel. 0071 closed the vector channel and the split
and named containment as open. RC-002 had closed containment for pushed names; it was withdrawn on 2026-10-23 when
0071 arrived, on the understanding that upstream's containment recall covered the case. It did not: upstream narrowed
what containment matches (#1331, #1357) and did not exempt identity names.

## Decision

**An entity that holds a live identity name is not offered as a duplicate candidate, and is not searched for
candidates when it is created.** The rule is stated for the entity, not for one channel:

1. `resolve_identity_name` creates a missing identity name without running `containment_reviews`; where two or
   more holders send it down the profile path, the containment pairs of the entity that path creates are dropped. The type-drift
   review of 0071 decision 3 (the same name under another class) stays.
2. `containment_reviews` does not return an entity that holds an identity name, also when the name that matched is a
   prose alias of it.
3. `name_vectors::nearest` does not return such an entity either.
4. A mention that attached to such an entity asks for no name-vector neighbours.

"Holds an identity name" is read from `identity_names` (migration 0129) through the entity's live name facts, one
probe on `facts_live_subject_idx` per candidate.

Unchanged: the exact name still attaches (0071 decisions 2, 3); `names::pair_shared_name` still pairs two entities
that share an exact alias; the same-name tie and type-drift pairs stay; two prose names meet as before; a person can
merge any two entities on the review page.

## Consequences

- A prose entity that names the same thing as an identity entity in other words (`the range reader` and
  `src/range.ts`) is no longer proposed as its duplicate. Before, such a proposal reached a person in 0.7 % of the
  verdicts and was never applied by the machine.
- Pairs already pending are not touched by this decision. They are closed by a later one.
- A missing identity name no longer costs a containment scan. Read-only on lore-security the scan took about 0.5 s
  per name, and it ran for every pushed name that was new.
- The scan that stays (a new prose name) probes each matching entity once more: 0.46 s before and 0.77 s after for a
  name that 3,155 name facts contain, 0.53 s and 0.57 s for one that 3 contain.
- `nearest` filters identity entities after it took the `k * 4` nearest vectors. Should all of those be prose aliases
  of identity entities, a prose neighbour behind them is missed.
- A new recall channel has to apply the same rule. `name_vectors::holds_identity_name` is the one place that says what
  an identity entity is for recall.

## Not decided here

- Closing the pending pairs with an identity side without a model call.
- A daily limit for the adjudicator's first stage.
- Pairs between two prose entities: 87 % of their verdicts are `keep` as well. Why is a separate measurement.
- What Lore pushes as named entities. Entities created as the ends of an edge set never ran recall
  (`edge_sets` creates them directly), so a kind Lore moves to edge ends stops producing pairs by itself.

## Tests

- `a_new_identity_name_is_not_paired_with_the_prose_names_around_it` (1).
- `an_identity_name_split_from_two_holders_is_not_paired_by_containment` (1, the path with two or more holders).
- `a_prose_name_contained_in_an_identity_name_pairs_only_with_the_prose_name_that_contains_it` (2).
- `an_identity_entity_is_not_contained_by_the_prose_alias_it_also_carries` (2).
- `an_identity_entity_is_not_a_neighbour_by_the_vector_of_its_prose_alias` (3).
- `a_prose_mention_of_an_identity_name_attaches_to_it_and_proposes_no_neighbour` (4).
- `two_prose_names_still_meet_by_their_name_vectors` (unchanged behaviour).
