# RC-043 · An entity's neighbours over one predicate are read on their own

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

To find the tests that cover a source file, Lore reads `GET /kbs/{kb}/entities/{id}` for the file and for each definition in it, and uses one thing from each answer: the entities linked over one predicate (`defines` out of the file, `covers` into a definition). The detail reads far more than that. Its facts query reads, for every fact of the entity, its evidence rows (the document list, the count, the stale check, the last evidence time), and the route then reads the qualifiers, the name list, the derived and blocked rows and the same-name peers. On the internal cluster the facts table holds 16 GB and the evidence table 37 GB, and those rows are scattered. Under background write load that one facts statement ran 29.8 s, 83 % of it waiting to read data files, and was ended by the interactive pool's 30 s statement timeout; on a quiet database it takes 0.7 s.

## Decision

**`POST /kbs/{id}/entities/neighbours` with `{"entity_ids": [...], "predicate": "...", "direction": "in" | "out"}` answers `{"neighbours": [{"entity_id", "id", "name"}]}`: for each asked entity, the id and canonical name of the other entity of exactly the facts the entity detail lists now with that `predicate_key` and that `direction`, each pair once.** ([validated by neighbours_are_the_other_entities_the_detail_lists](crates/utopia-server/src/api/graph_routes_neighbours_tests.rs#L246))

What the detail means by those words is kept:

- **`predicate` is the detail's `predicate_key`: the relation's key, and for a fact without a relation the wording its evidence proposed most often (`fact_surface_predicate`).** ([validated by neighbours_are_the_other_entities_the_detail_lists](crates/utopia-server/src/api/graph_routes_neighbours_tests.rs#L246)) ([validated by a_fact_without_a_relation_is_listed_by_the_wording_of_its_evidence](crates/utopia-store/src/graph_neighbours_plan_tests.rs#L114))
- **`out` is a fact whose subject is the asked entity, `in` one whose object is. A fact from an entity to itself is `out` only.** ([validated by neighbours_are_the_other_entities_the_detail_lists](crates/utopia-server/src/api/graph_routes_neighbours_tests.rs#L246))
- **A fact is listed when it is held now (`invalidated_at IS NULL`), is not a built-in name fact and is not an open statement that a live typed row stands for. A fact whose validity has ended is listed, because the detail does not filter the world axis. A name fact that kept an object entity is hidden here as it is there: the name filter is the detail's own.** ([validated by neighbours_are_the_other_entities_the_detail_lists](crates/utopia-server/src/api/graph_routes_neighbours_tests.rs#L246))
- **A fact whose object is a value has no other entity and no row.** ([validated by neighbours_are_the_other_entities_the_detail_lists](crates/utopia-server/src/api/graph_routes_neighbours_tests.rs#L246))

**An entity the base does not hold, or one with no such fact, has no rows; it is not a 404. An id asked twice is answered once, and an empty list answers an empty list.** ([validated by an_unknown_id_has_no_rows_and_a_repeated_id_is_answered_once](crates/utopia-server/src/api/graph_routes_neighbours_tests.rs#L316))

**More than 200 ids is 400 with `code: too_many_entity_ids`.** ([validated by more_than_200_entity_ids_are_refused_with_400](crates/utopia-server/src/api/graph_routes_neighbours_tests.rs#L359))

**The ids are counted as sent, so an id asked twice counts twice.** ([validated by an_id_asked_twice_counts_twice_towards_the_limit](crates/utopia-server/src/api/graph_routes_neighbours_tests.rs#L391))

**A predicate with a NUL character answers no rows: Postgres text holds no NUL, so no predicate has one, and the query is not run.** ([validated by a_predicate_with_a_nul_character_answers_no_rows](crates/utopia-server/src/api/graph_routes_neighbours_tests.rs#L420))

**A direction other than `in` or `out` is refused with 422 before anything is read.** ([validated by a_direction_other_than_in_or_out_is_refused_with_422](crates/utopia-server/src/api/graph_routes_neighbours_tests.rs#L440))

**It takes the reader rule of the detail (`require_reader_kb`): a viewer's session or a personal access token that reaches the base; a token for another base gets 404.** ([validated by neighbours_are_refused_to_a_reader_without_access](crates/utopia-server/src/api/graph_routes_neighbours_tests.rs#L459))

**The batch is read on the interactive pool.** ([validated by neighbours_answer_504_timed_out_when_every_interactive_connection_is_held](crates/utopia-server/src/api/graph_routes_neighbours_tests.rs#L493)) It is one statement for all asked ids, so a batch costs one round trip and one plan.

**It finds the facts through an index on the asked side (`facts (kb_id, subject_id)` for `out`, `facts (kb_id, object_id)` for `in`; both exist since 0003 for live rows and since 0094 for all rows), reads no fact of another entity, and makes no pass over all facts, all typed rows or the evidence.** ([validated by neighbours_read_only_the_facts_of_the_asked_entities_and_no_evidence](crates/utopia-store/src/graph_neighbours_plan_tests.rs#L21))

The checks are written in an order fixed by what each one reads. A fact with a relation is judged by the relation's key first. For what is left, one index lookup says whether a live typed row stands for it (the detail's `REPRESENTED_BY_TYPED`, written as a lateral lookup of one row so that it cannot become a pass over all typed rows).

**That lookup names the relation's key itself, so it runs only after the relation is known and looks nothing up for a fact of another predicate.** ([validated by neighbours_read_only_the_facts_of_the_asked_entities_and_no_evidence](crates/utopia-store/src/graph_neighbours_plan_tests.rs#L21))

**No evidence is read for a fact with a relation or for a statement a typed row stands for.** ([validated by neighbours_read_only_the_facts_of_the_asked_entities_and_no_evidence](crates/utopia-store/src/graph_neighbours_plan_tests.rs#L21)) **Only a fact without a relation that no typed row stands for has its wording looked up in its evidence, because the detail names such a fact by that wording.** ([validated by a_fact_without_a_relation_is_listed_by_the_wording_of_its_evidence](crates/utopia-store/src/graph_neighbours_plan_tests.rs#L114)) In a base whose statements are bound to relations, that is no fact at all.

The statement selects the asked entity's id and the other entity's id and name, and nothing else: evidence lists, qualifiers, names, derived and blocked rows and same-name peers are not part of it, and the route calls no model.

## Consequences

- Lore can replace one detail read per file and per definition with one request for `defines` out of the file and one request for `covers` into every 200 of its definitions.
- The read still visits every live fact on the asked side of each asked entity, whatever its predicate: no index holds the predicate next to the subject or object for all live facts (`facts_open_pair_idx` and `facts_open_obj_pair_idx` only hold facts without an end). For an entity with very many facts of other predicates, such an index would be the next step; it is not added here.
- The answer has no limit of its own beyond the 200 ids: an entity linked to very many others answers all of them.
- The answer follows the detail's visibility. If the detail's rules for listing a fact change, this query has to change with them; the equality test compares the two answers on the same base.
- The detail route is unchanged.
