# RC-070 · An identity name meets the name it ends with

> re:cinq fork only. Status: proposed 2026-12-13. Narrows
> [RC-065](RC-065-an-entity-with-an-identity-name-is-no-duplicate-candidate.md) and
> [RC-066](RC-066-the-governor-keeps-a-pair-with-an-identity-side-without-asking.md). Upstream: not yet proposed.

## Context

RC-065 stops every duplicate pair with an identity side, RC-066 keeps the waiting ones apart without asking the model.
Measured on the internal cluster before re.105 (3 days, 837,813 governor decisions), pairs with an identity side:

| | pairs | model said merge |
| --- | --- | --- |
| the short name is the end of the identity name | 16,892 | 9,419 (56 %) |
| the short name is elsewhere inside it | 382,317 | 1,500 (0.4 %) |

A hand-checked sample of 35 such merges: 31 are real. Each is a mention and the identity of the same thing: `FR-105`
and `…/spec.md#s:fr-105`, a commit hash and its commit URL, `#1119` and `…/pull/1119`, a test title and
`…test.ts::<title>`, a file path and its `repo:path` name. RC-065 and RC-066 drop these too, about 3,000 links a day.

For a file the end has to be read by path segments. Of the 326 git file pairs RC-066 kept by 13 Dec, 70 end with whole
segments (`db/pg-pool.ts` and `…/outbound/db/pg-pool.ts`, the same file), 12 end inside a segment (`types.ts` and
`…/api-types.ts`, another file), 12 are a file name without its extension (`ports` and `scripts/dev/ports.ts`, not
told apart) and the rest are not related by their end.

Pairs of two different names found by their name vectors (`name_vector|…`), the same 3 days:

| score | decisions | model calls | model said merge |
| --- | --- | --- | --- |
| under 0.80 | 296,000 | 9,200 (34 % of all) | 0.4–1.8 % |
| 0.80 and up | 95,000 | 7,000 | 9–35 % |

Of 45 sampled merges under 0.80, about a third were right and 40 % wrong (`Google's snapshots` and `MongoDB snapshots`).
2,009 merges were applied by the machine in that band.

## Decision

**1. An identity name ends with another name** when, both lowercased and split into segments at `/`, `:` and `#`
(empty segments dropped), the other name's segments are the last segments of the identity name and fewer of them. A
GitHub blob URL is read as `owner/repo:path` first (`https://github.com/o/r/blob/<sha>/p.ts#L3` is `o/r:p.ts`). A name
with a space can be the last segment (a test title after `::`); a name that is a file name without its extension is
not an end. `utopia_store::names::identity_name_ends_with` is the one place that says it.

**2. Recall pairs an identity entity with a name its identity name ends with**, and with no other name:

- the containment search returns an identity entity when one of its identity names ends with the searched name;
- an identity name that is created looks up the prose entities named by one of its ends, exactly, and queues them as
  `contains|<name>`, without the containment scan RC-065 removed.

Both pass the type rules of the containment search: no class the ontology declares exclusive, no `Disjoint` type drift.
The number check (`numbers_differ`) does not apply to an end match: the end is exact, and a numbered folder
(`specs/018-x/spec.md#s:fr-105`) would otherwise keep `FR-105` from its identity.

Name vectors still never return an identity entity (RC-065 decision 3).

**3. The governor keeps a pair by the identity rule (RC-066) only when the identity name does not end with the other
name.** A pair whose identity name ends with the other name goes to the model. A `same` verdict on it still waits for a
person (0071 decision 7).

**4. Two names that differ meet by their name vectors from a similarity of 0.80.** Two names that are the same once
case and punctuation are ignored still meet from 0.60. The governor keeps a waiting `name_vector|…` pair under 0.80 of
two such different names apart without asking, with the reason `vector_floor`, under the same conditions as the
identity rule: no person ruled on it, no reverted merge.

**5. The pairs RC-066 kept are reopened** (migration 9037): status `pending`, the reason `contains|<shorter name>` when
one name contains the other and `name_vector|<score>` otherwise, the rule's ledger decision `superseded`. The next
rounds keep the ones decision 3 still covers without a model call and put the others to the model.

## Consequences

- About 5,600 pairs a day reach the model again, a fraction of what RC-065 stopped. Their merges are proposals for a
  person; the open proposals already pile up (46,776 in 30 days, none decided by a person). Pausing the governor while
  proposals wait is not decided here.
- About a third fewer model calls from name vectors. Right merges under 0.80 are lost, fewer than 2 % of the pairs
  there; most of them are references a rule could match (issue and PR numbers).
- A mention named before its identity entity existed meets it when the identity name is created; one named after
  meets it through the containment search. Mentions resolved while RC-065 was live without decision 2 are not paired
  again.
- Undo of decision 5: the reopened pairs and their ledger rows are found by the migration's reasons and
  `status = 'superseded'`.

## Not decided here

- Proposing the merge of an end-of-name pair by rule, without the model.
- A daily limit for the governor, and pausing it while its proposals wait for people.
- Same-name pairs at 0.90 and up proposed by rule.

## Tests

- `an_identity_name_ends_with_a_name_by_whole_segments`: spec anchor, commit, pull request, test title, file path by
  segments, blob URL, a segment end that is not an end (`types.ts`), a file name without extension, the whole name, an
  empty name (1).
- `a_prose_name_an_identity_name_ends_with_pairs_with_it_by_containment` (2).
- `a_prose_name_contained_in_an_identity_name_pairs_only_with_the_prose_name_that_contains_it` (2, RC-065 unchanged: a name inside but
  not at the end is not paired).
- `a_new_identity_name_pairs_with_the_prose_entity_named_by_its_end` (2).
- `a_new_identity_name_is_not_paired_with_an_end_of_a_class_that_never_merges_with_it` (2, type rules).
- `a_new_identity_name_in_a_numbered_folder_pairs_with_the_prose_entity_named_by_its_end` and
  `a_prose_name_an_identity_name_in_a_numbered_folder_ends_with_pairs_with_it_by_containment` (2, numbers).
- `a_pair_whose_identity_name_ends_with_the_other_name_is_put_to_the_model` (3).
- `two_different_names_under_0_80_are_not_paired_by_their_name_vectors` and
  `two_names_differing_only_in_case_meet_by_their_name_vectors_from_0_60` (4).
- `a_waiting_name_vector_pair_under_0_80_is_kept_without_asking_the_model` (4).
- `the_pairs_the_identity_rule_kept_are_pending_again` (5).
