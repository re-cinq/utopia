# RC-034 · Interactive reads run without JIT

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Lore reads the code graph through `GET /kbs/{kb}/entities/{id}`: one call for a file and one for each
of its definitions. On the internal cluster (re.76, Postgres 16.10, `jit = on` with the default
thresholds 100,000 / 500,000) every such read ran into seconds, and Lore's 10 s limit for a trace
read was missed on every call, for large and small repos alike, with an empty job queue.

Read-only on 2026-12-07, for one source file of the largest base (1.07 million entities,
22.3 million facts, 165 million evidence rows):

- The entity's facts query (`graph::entity_detail`) returns 82 rows. The planner estimates it at
  115 million and plans JIT with inlining and optimisation (257 functions). Run with JIT: 2,083 to
  4,029 ms over four runs; without: 47 ms warm.
- `graph::same_name_peers` returns no rows. Estimated at 665,000, also planned with full JIT: 821 to
  937 ms with JIT, 194 ms without.

The estimates grow with the tables, not with what a read returns, so a fresh small base stays below
the thresholds and a large one pays the compile on every read. Locally (re.76, a base of
1 million entities) the facts query took 3 ms without JIT and about 1,000 ms with full JIT.

## Decision

**The interactive pool sets `jit = off` on each connection, next to its `statement_timeout`.** ([validated by interactive_pool_reports_jit_off](crates/utopia-store/src/db_interactive_tests.rs#L134), [validated by interactive_pool_compiles_no_plan_over_the_jit_threshold](crates/utopia-store/src/db_interactive_tests.rs#L153))

- Reads on that pool (graph routes, chat and MCP tool calls) are mostly short and touch few rows,
  where compiling a plan costs more than it can save. Some reads on it do scan a whole base, such
  as the graph overview (`graph::overview`), which counts over all entities and facts of a base.
- The ordinary pool keeps the server's setting: background work such as `reasoning::timed_edges`
  scans millions of rows, which is what JIT is for. ([validated by ordinary_pool_keeps_the_servers_jit_setting](crates/utopia-store/src/db_interactive_tests.rs#L164))

## Consequences

- An entity detail on the large base costs about 0.25 s instead of 3 to 5 s, before any other fix.
- A read on the interactive pool that scans millions of rows loses JIT's speed-up. The graph
  overview is one of them; its time with and without JIT on the large base is not measured. It would show
  as a slower overview, not a wrong one, and Lore does not read it.
- `same_name_peers` still reads every entity (the visibility check does not name
  `merged_into IS NULL`, so `entities_kb_name_idx` is unused). That is a separate change.
