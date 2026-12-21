# RC-060 · A transaction left idle is ended

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

Utopia's connections ran with every Postgres time limit off: `lock_timeout`, `statement_timeout`,
`idle_in_transaction_session_timeout` and `idle_session_timeout` were all 0 on the internal cluster on 11 Dec 2026.
Only two places set a `lock_timeout` of their own (`type_bindings`, `ontology_agent`).

A transaction that stops without a commit or a rollback keeps every lock it took. Whoever waits on one of them waits
for ever, and Postgres reports no deadlock, because the holder waits on nobody. On 11 Dec 2026 two tests that create
100,000 open statements each waited 53 minutes in CI on re-dev, with the test database doing nothing at all; a rerun
passed. The cause of that hang is being looked into separately; the same shape can reach production, where nothing
would end it and nothing would report it.

## Decision

**Every connection of both pools ends a transaction that sits idle for 30 minutes.** `db::connect` and
`db::connect_interactive` run `SET idle_in_transaction_session_timeout` when a connection opens. Postgres then ends
the connection, which rolls the transaction back and frees its locks, transaction-level advisory locks included.
([validated by a_transaction_left_idle_past_the_timeout_ends_and_frees_its_lock](../../../crates/utopia-store/src/db_idle_tests.rs#L43))

`UTOPIA_DB_IDLE_IN_TRANSACTION_SECS` sets another limit in seconds; `0` turns it off. A value above what Postgres takes
for the setting is cut to its limit, so the pool still starts.
([validated by the_timeout_is_thirty_minutes_unless_the_environment_names_another](../../../crates/utopia-store/src/db_idle_tests.rs#L9))

A transaction that works is not idle: its statements run one after the other, and a long statement counts as active.
Thirty minutes is far above any pause between two statements of one transaction in Utopia. A session-level advisory
lock held on a connection that is idle outside a transaction (category-word alignment holds one for its whole run) is
not affected, and `idle_session_timeout` stays off on the main pool for that reason (RC-076 sets it on the interactive
pool, which holds no such lock).

**Two alerts report what the timeout cannot end.** With `alerts.enabled`, the chart turns on CloudNativePG's pod monitor,
lets Prometheus reach the exporter port 9187, and adds:

- `UtopiaDatabaseLockWait`: one lock request has waited for 10 minutes. The chart adds a query of its own for this
  (`utopia_lock_waits`, the age of the oldest wait from `pg_locks.waitstart`), because the default `backends_waiting`
  only counts waiters, and short waits that follow one another would read as one long one.
- `UtopiaDatabaseLongTransaction`: a transaction has been open for more than 2 hours
  (`cnpg_backends_max_tx_duration_seconds`). A full typed recompute takes about 35 minutes on the largest base, and the
  startup check gives migrations an hour.

**The exporter reads the database the cluster names as its own, and a missing metric is an alert** (added 12 Dec 2026).
For a day after the alerts shipped both were blind. CloudNativePG runs every monitoring query against the main database
of the cluster's bootstrap method. The internal cluster was copied from another one (`pg_basebackup`) and named none, so
the operator took `app`, a database that does not exist, and every query failed ("Error collecting user query", about
twelve log lines a minute). The alerts stayed `inactive`, which reads the same as healthy. The chart now names
the database `utopia` in the `pg_basebackup` branch; the operator fills in the owner as the same name. It names no
secret, so the operator does not take over the owner's password, which the running server reads only at start. On the
running cluster the operator creates nothing either: its spec named owner and database `app` all along, and neither
exists. ([validated by a restored database names utopia as its main database and no secret](../../../.github/workflows/checks.yml#L237))
A third alert, `UtopiaDatabaseMetricsMissing`, fires when either metric has been absent for 15 minutes.
([validated by with alerts on, a missing database metric is an alert of its own](../../../.github/workflows/checks.yml#L245))

## Consequences

- A transaction that waits on something outside the database while it holds the transaction open for more than
  30 minutes is ended and fails. A model call or a network call inside a transaction would be the case.
- The RDF export is such a case: it streams the whole base from one snapshot transaction, and between two pages it
  waits on its client. Its transaction sets a stream's budget of 2 hours for itself (`SET LOCAL`, a longer limit and a
  timeout turned off are kept), so a client that pauses does not have its download cut off after the `200`.
  ([validated by a_stream_waiting_on_its_client_outlives_the_idle_timeout](../../../crates/utopia-store/src/db_idle_tests.rs))
- A lock held by a transaction that is busy, not idle, is not freed by this; the alerts report it.
- No general `lock_timeout`: a short one would break waits that are meant to be long (a typed job waiting behind its
  base's recompute), and the right value differs per place. Places that should not wait long set their own, as the two
  above do.
- With the waits measured, one shows on 12 Dec 2026: up to 16 statement pushes queue on their source's one row,
  the longest for about 150 s, below the 10-minute alert. The waiting statement is the `UPDATE sources` in
  `finish_sync`, which each push runs at its end. RC-013 lets it skip the write only while status, error and the
  last count (1 for a new document, 0 otherwise) stay the same, and for at most 10 s; a mix of new and changed
  documents writes the row again. Why one write keeps the row for minutes is not known yet. This is its own cause,
  apart from how many pushes Lore sends; fewer pushes make it smaller but do not remove it. Not fixed here; tracked in
  re-cinq/lore-security#4692.
