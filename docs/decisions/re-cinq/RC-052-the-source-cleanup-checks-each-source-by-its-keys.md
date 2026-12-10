# RC-052 · The source cleanup checks each source by its keys

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Step 1 of the typed recompute (`materialize::source_cleanup_sql`) deletes the sources in
`typed_fact_sources` that no longer hold. It runs inside the recompute's transaction, while the
base's `typed_materialize` lock is held. Before this decision, after an earlier rewrite, it built
the set of sources that still hold once, as a CTE named `holding`, and deleted the rest of the
base's sources by an anti-join. A correlated `NOT EXISTS` before that took twelve hours on a base
with 690k sources.

On the internal cluster on 2026-12-10, the statement ran for over an hour on a large base. The
plan, read with `EXPLAIN` and no `ANALYZE`, started `holding` from `phrase_bindings`, estimated at
34 bound rows for the base. The base has 1,767 bound bindings over 45 relation types. For each
binding the plan read every live typed row with that predicate (2.78 million live typed rows, about
62k per predicate) through `facts_live_predicate_idx`, then the row's sources, then each statement
by id. It compared the phrase last, as a join filter: on the order of 100 million lookups with
random heap access. The estimate is low because the planner takes `status = 'bound'` and the
`direction` filter it draws out of the forward/reverse `OR` as independent. Only bound rows carry a
direction (`phrase_bindings_shape`). No index is missing.

A first fix read all of the base's sources with their rows, statements and entities into a
materialized CTE, then hashed the bound bindings against it. On a seeded base of cluster size it
took 59–71 s, but it held up to 2.2 GB of temporary files at once and wrote 4.4 GB in all. The
cluster's `temp_file_limit` is 4 GB per session, and the database pod has little memory to spare
for a larger `work_mem`.

## Decision

**Each of the base's sources is checked on its own, from its keys. The statement reads the source's
statement by primary key, then its two entities by primary key, then that phrase's bindings through
the unique index on (`kb_id`, `phrase`, `subject_type_id`, `object_type_id`, `object_is_value`).
A phrase can have several bindings there, one per class signature. Only once the classes and
`object_is_value` are pinned to the statement's can at most one binding match, and `LIMIT 1` stops
the lookup at the first. The base's sources that fail the check are deleted.** The check is an `EXISTS` under `NOT (t.invalidated_at IS NULL AND EXISTS …)`. The
planner keeps that as a subplan run once per source, not as a join it could reorder. The bindings
are a `LATERAL` subquery with `LIMIT 1`, which is never flattened. So no plan can start from the
bindings, and the check hashes and sorts nothing. ([validated by the_source_cleanup_does_not_loop_over_the_bindings_it_underestimates](crates/utopia-store/src/materialize_plan_tests.rs#L53))

**The direction is tested with a `CASE` on `b.direction`, not with an `OR` of two direction tests,
so the planner adds no `direction` filter to the bindings' estimate.** A `CASE` without a matching
branch is NULL, and in a `WHERE` NULL rejects the row as false does, so the rows that pass do not
change.

**The deleted rows are the same as before: a source holds while its typed row and statement are
live in the base, the statement's subject entity exists, no mood speaks on the statement, and a
bound binding of the base matches its normalized phrase, the row's predicate, both classes (empty
matches empty) and whether the object is a value, with the row's subject the statement's subject
(`forward`) or its object (`reverse`). The base's other sources are deleted, and the sources of
other bases are not touched.** ([validated by the_source_cleanup_deletes_exactly_the_sources_that_no_longer_hold_in_its_base](crates/utopia-store/src/materialize_source_cleanup_tests.rs#L29))

## Consequences

- Measured on a throwaway Postgres 16 (pgvector image, `random_page_cost` 1.1, `work_mem` 32MB,
  `temp_file_limit` 4GB, `shared_buffers` 1GB, container limited to 2.5 GB). The seeded base has
  2.77 million live typed rows over 45 predicates, 5.6 million sources, 8.4 million facts, and
  1,767 bound bindings among 35,767. Other bases make 11.4 million facts, 7.1 million sources and
  212,767 bindings in all. Each statement ran as `EXPLAIN (ANALYZE, BUFFERS)` in a transaction
  that was rolled back. Peak temporary use is the largest size of `pgsql_tmp` seen while it ran.

  | statement | time | peak temporary files | written in all |
  |---|---|---|---|
  | before this record | cancelled after 15 min | 0.39 GB when cancelled | 0.39 GB |
  | sources read into a CTE (first fix) | 71 s | 2.2 GB | 4.4 GB |
  | each source checked by its keys | 105 s (124 s cold) | 0.83 GB | 0.83 GB |

  The check by keys deleted the 145,600 sources the seed made stale. Its subplan ran 5.5 million
  times, at 19 µs each. All of its temporary files belong to the hash join that ties the sources to
  the base's facts (16 batches), and their size depends on how many facts the base has, not on
  how wide the rows in the heap are. On the cluster the base has about 8.1 million live facts, so
  the same peak is expected there.
- The `holding` CTE is gone, and so is the plan test that required it
  (`the_source_cleanup_plans_the_sources_that_hold_once_as_a_cte_the_delete_scans`). Each source is
  now checked by a correlated subplan, the shape that once took twelve hours. That shape rescanned
  a join with the bindings for every source. Here every step of the subplan is a key lookup. The
  remaining plan test, `the_source_cleanup_does_not_loop_over_the_bindings_it_underestimates`,
  asserts it: inside the per-source subplan, the bindings are probed with `phrase =` in the index
  condition and the statement is read with `id = src.statement_id`.
- No migration, no new index, no extended statistics. No model calls are added or removed.
