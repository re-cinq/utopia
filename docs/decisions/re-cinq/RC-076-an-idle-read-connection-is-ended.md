# RC-076 · An idle read connection is ended

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

From 19 Dec 2026 15:18 UTC to a restart on 21 Dec 2026 every interactive read on the internal cluster failed after
10 seconds with "pool timed out while waiting for an open connection", while the job queue ran as usual and the pool
gauge showed the main pool with room. All 16 connections of the interactive pool (a quarter of the main pool)
were handed out and never came back: Postgres showed each one open and idle for two to four days, 15 with `ROLLBACK`
as its last statement and one with a read that the statement timeout had ended. They went one by one, the first four
hours after the pod started.

The cause is in the database driver. Utopia talks to Postgres over TLS with sqlx 0.8.6 and rustls. When a caller gives
up while a read waits for the server's answer, the connection goes back to the pool through a ping, and over TLS that
ping's flush waits for the server to send something, while the server waits for the driver. The ping has no time limit,
and the pool only looks after connections that are in its idle queue. A small program with Utopia's exact versions
shows it: after 80 reads dropped mid-wait one of four connections is left, without TLS all four, with sqlx 0.9.1 all
four. Upstream changed the two places in 0.9.1 (`net/tls/util.rs`, `net/tls/tls_rustls.rs`).

Only the interactive pool is hit: its callers are requests that a client can abandon, and it is where the statement
timeout lives. Jobs on the main pool are not dropped mid-read, and no connection of the main pool was lost in four days.
Earlier restarts hid it: from 10 to 15 Dec 2026 Utopia was restarted one to four times a day, and each start opens a
fresh pool.

## Decision

**Postgres ends a connection of the interactive pool that sits idle outside a transaction for 30 minutes.**
`db::connect_interactive` runs `SET idle_session_timeout` when a connection opens, and Postgres ends a connection of
the pool that is left idle past it.
([validated by an_interactive_connection_left_idle_past_the_timeout_is_ended_and_its_place_is_free](../../../crates/utopia-store/src/db_idle_session_tests.rs#L49))

Ending the session breaks the wait described above: the driver's flush fails, the connection is closed, and the pool
has its place back. The test runs the fault itself over TLS: 48 reads on a pool of four, each given up while Postgres
shows it running, then every place is taken at once. With the limit off it fails with "pool timed out while waiting for an open connection".
([validated by a_pool_whose_reads_were_dropped_mid_wait_over_tls_has_every_place_back](../../../crates/utopia-store/src/db_idle_session_tests.rs#L134))

`UTOPIA_DB_INTERACTIVE_IDLE_SESSION_SECS` sets another limit in seconds; `0` turns it off. A value above what Postgres
takes for the setting is cut to its limit, so the pool still starts.
([validated by the_timeout_is_thirty_minutes_unless_the_environment_names_another](../../../crates/utopia-store/src/db_idle_session_tests.rs#L13))

Thirty minutes is longer than any connection that works stays idle: the pool closes one after 10 minutes unused or
30 minutes of life, and a read holds its connection for at most the statement timeout.

**The main pool does not set it.** A connection of the main pool may hold a session-level advisory lock while it is
idle outside a transaction (RC-060: category-word alignment holds one for its whole run), and ending that connection
would free the lock under a running job.
([validated by the_main_pool_keeps_the_servers_idle_session_setting](../../../crates/utopia-store/src/db_idle_session_tests.rs#L88))

## Consequences

- This is a brake, not the fix. A read dropped mid-wait still costs the pool a connection, for up to 30 minutes instead
  of for ever. With the rate seen (16 in 49 hours, at worst four within 16 minutes) a pool of 16 keeps most of its
  places; a pool of 2, the smallest, can still be empty for up to half an hour.
- The fix is in the driver: sqlx 0.9.1, or its two changes on top of 0.8.6. Moving to 0.9.1 changes every place that
  builds SQL at run time (367 call sites in 95 files on 21 Dec 2026). Which way to take is open.
- Upstream has the same driver versions and the same pool, so it has the same fault.
- The pool gauge (`utopia_db_pool_connections`) counts only the main pool. An empty interactive pool shows only as
  failed reads in the log.
- The same fault shows in a second place, which this limit does not reach. With TLS between the tests and their
  database, `closing_the_pool_cancels_writeback_while_it_waits_for_a_row_lock` fails: closing a pool of the main kind
  while a writeback waits for a row lock does not end within its 2 seconds. Without TLS it passes, and with the two
  upstream changes on top of sqlx-core 0.8.6 it passes over TLS. A deployment talks TLS, so a pool that is closed
  under a waiting write may hang there.
- The test of the fault needs TLS between the test and its database. CI's test job turns TLS on in its Postgres
  before the tests (`ALTER SYSTEM SET ssl = on` with the image's self-signed certificate, then a reload) and sets
  `UTOPIA_TEST_REQUIRE_TLS_DB`, so the test cannot skip there. Where the server takes no TLS and the variable is not
  set, the test skips. The other tests keep talking to the database without TLS (`PGSSLMODE=disable` for the
  job's test step, which also holds for a test that builds an address of its own), as they always did; the point
  above is why.
- That test stays green once the driver is fixed: it asks that the pool has its places back, not how. With the two
  upstream changes on the driver it passes with the limit off.
