# RC-052 · The source cleanup starts from the base's sources

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Step 1 of the typed recompute (`materialize::source_cleanup_sql`) deletes the sources in
`typed_fact_sources` that no longer hold. It runs inside the recompute's transaction, while the
base's `typed_materialize` lock is held. Since an earlier rewrite it builds the set of sources that
still hold once, as a CTE named `holding`, and deletes the rest of the base's sources by an
anti-join. A correlated `NOT EXISTS` before that took twelve hours on a base with 690k sources.

On the internal cluster on 2026-12-10, the statement ran for over an hour on a large base. The
plan, read with `EXPLAIN` and no `ANALYZE`, started `holding` from `phrase_bindings`, estimated at
34 bound rows for the base. The base has 1,767 bound bindings over 45 relation types. For each
binding the plan read every live typed row with that predicate (2.78 million live typed rows, about
62k per predicate) through `facts_live_predicate_idx`, then the row's sources, then each statement
by id. It compared the phrase last, as a join filter: on the order of 100 million lookups with
random heap access. The estimate is low because the planner takes `status = 'bound'` and the
`direction` filter it draws out of the forward/reverse `OR` as independent. Only bound rows carry a
direction (`phrase_bindings_shape`). No index is missing.

## Decision

**`holding` starts from the base's sources. A materialized CTE `sourced` reads each source of the
base once, with its live typed row, its live statement and the statement's two entities, and it
normalizes the statement's phrase there. `holding` then joins the base's bound bindings to that set
on phrase and relation type. A CTE has no index, so no plan can drive a nested loop from the
bindings into `facts`. A loop over the CTE would scan the whole CTE once per binding, so the
planner hashes the bindings, even when it estimates them far too low.** ([validated by the_source_cleanup_does_not_loop_over_the_bindings_it_underestimates](crates/utopia-store/src/materialize_plan_tests.rs#L78))

**The direction is tested with a `CASE` on `b.direction`, not with an `OR` of two
direction tests. The planner draws no filter on `direction` out of a `CASE`, so the bindings are
estimated as the base's bound rows.** A `CASE` without a matching branch is NULL, and in a `WHERE`
NULL rejects the row as false does, so the rows that pass do not change.

**The deleted rows are the same as before: a source holds while its typed row and statement are
live in the base, the statement's subject entity exists, no mood speaks on the statement, and a
bound binding of the base matches its normalized phrase, the row's predicate, both classes (empty
matches empty) and whether the object is a value, with the row's subject the statement's subject
(`forward`) or its object (`reverse`). The base's other sources are deleted, and the sources of
other bases are not touched.** ([validated by the_source_cleanup_deletes_exactly_the_sources_that_no_longer_hold_in_its_base](crates/utopia-store/src/materialize_source_cleanup_tests.rs#L29))

**The delete side is unchanged: it anti-joins the base's sources against `holding`, which is built
once.** ([validated by the_source_cleanup_plans_the_sources_that_hold_once_as_a_cte_the_delete_scans](crates/utopia-store/src/materialize_plan_tests.rs#L37))

## Consequences

- Measured on a throwaway Postgres 16 (pgvector image, `random_page_cost` 1.1, `work_mem` 32MB,
  `shared_buffers` 1GB, container limited to 2.5 GB). The seeded base has 2.77 million live typed
  rows over 45 predicates, 5.6 million sources, 1,767 bound bindings among 35,767, and other bases
  besides (11.4 million facts, 1.8 GB heap, 7.1 million sources, 212,767 bindings). The statement
  before this record planned the bindings at 18 rows and looped into `facts` by predicate. Its
  `EXPLAIN (ANALYZE, BUFFERS)` was cancelled at the 15-minute statement timeout. The new statement
  took 59 s (71 s on an earlier run). Reading the sources into `sourced` took 32 s, the bindings
  join and the mood check 10 s, and the delete side 17 s. It deleted the 145,600 sources that the
  seed made stale: dead statements, dead rows, and moods that speak.
- Joining a CTE of the bindings, instead of `phrase_bindings` itself, gave a merge join. That
  join sorted all 5.46 million sources on disk (835 MB) and took 99 s. The planner has no
  statistics on a CTE's columns and guessed that hashing the bindings by phrase would collide
  often.
- `sourced` keeps a row for every live source of the base, about 160 bytes each. A base with
  5.6 million sources spills it to temporary files past `work_mem` (about 0.9 GB here), written
  and read once, in sequence. Reading the sources is now the largest part of the statement. It
  scans the base's facts twice, by hash. The whole statement wrote 4.5 GB of temporary files here,
  most of them for the batches of those hash joins.
- No migration, no new index, no extended statistics. No model calls are added or removed.
- The plan test reproduces the misestimate on small data: 1,767 bound bindings among 34,000 with
  no direction, after `ANALYZE`. With the statement before this record, the bindings scan
  (estimated at 88 rows) drives a nested loop into `facts` by predicate, and the test fails.
