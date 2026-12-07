# RC-035 · A same-name lookup uses the name index

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Every `GET /kbs/{kb}/entities/{id}` also lists the entity's same-name peers (`graph::same_name_peers`).
Its filter names the entity's base and its lower-cased name, the two columns of
`entities_kb_name_idx`. But that index is partial (`WHERE merged_into IS NULL`), and the query
checks visibility only through `record_axis::entity_visible_at` (no merge in effect in
`entity_merges`), so the planner cannot use that index; on the cluster it scanned `entities` instead.

Read-only on the internal cluster on 2026-12-07 (re.76, 1.07 million entities), for one source file
of the largest base: a parallel sequential scan of `entities`, 194 ms warm with JIT turned off for the
session, 821 to 937 ms with JIT. Lore reads one entity detail per file and per definition it traces.

## Decision

**Without replay, the lookup also names `e.merged_into IS NULL`.** ([validated by a_same_name_lookup_finds_the_name_through_an_index](crates/utopia-store/src/graph_same_name_plan_tests.rs#L14))

- With no `as_of` the present lookup still leaves out an entity merged into another. ([validated by same_name_peers_respects_as_of](crates/utopia-store/tests/store/same_name_peers_respects_as_of.rs#L25))
- During replay an entity merged away later still counts as a peer at a moment before its merge,
  so the replay branch leaves the condition out. ([validated by same_name_peers_respects_as_of](crates/utopia-store/tests/store/same_name_peers_respects_as_of.rs#L25))

## Consequences

- The present lookup finds the name through the name index: one local measurement on a store
  of 1 million entities gave 0.2 ms instead of 100 ms. ([validated by a_same_name_lookup_finds_the_name_through_an_index](crates/utopia-store/src/graph_same_name_plan_tests.rs#L14))
- Replay is rare; its speed is not measured.
