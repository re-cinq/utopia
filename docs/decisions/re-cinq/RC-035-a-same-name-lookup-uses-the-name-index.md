# RC-035 · A same-name lookup uses the name index

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Every `GET /kbs/{kb}/entities/{id}` also lists the entity's same-name peers (`graph::same_name_peers`).
Its filter names the entity's base and its lower-cased name, the two columns of
`entities_kb_name_idx`. But that index is partial (`WHERE merged_into IS NULL`), and the query
checks visibility only through `record_axis::entity_visible_at` (no merge in effect in
`entity_merges`), so the planner cannot use the index and reads every entity of the store.

Read-only on the internal cluster on 2026-12-07 (re.76, 1.07 million entities), for one source file
of the largest base: a parallel sequential scan of `entities`, 194 ms warm with JIT off (RC-034),
821 to 937 ms with JIT. Lore reads one entity detail per file and per definition it traces.

## Decision

**Without replay, the lookup also names `e.merged_into IS NULL`.**

- With no `as_of` the two conditions are the same: a merge in effect sets `merged_into`, and undoing
  it clears it. `graph::search_matches_sql` names the same condition for the same reason.
- During replay an entity merged away later was still there at that moment, so the replay branch
  keeps the scan.

## Consequences

- The present lookup goes through `entities_kb_name_idx`: locally, on a store of 1 million entities,
  0.2 ms instead of 100 ms.
- A replayed same-name lookup still reads every entity; replay is rare.
