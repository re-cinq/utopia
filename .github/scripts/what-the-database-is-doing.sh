#!/usr/bin/env bash
# Prints what the test database is doing right now: every session that is not idle, how long its statement has run,
# what it waits for and who blocks it, the locks that are not granted, then the sizes the planner believes.
# It only reads. CI calls it while a hanging test is still running and again after the test step ended
set -u
db=(psql -h localhost -U utopia -d utopia -X)
"${db[@]}" -x -c "
  SELECT pid, state, wait_event_type, wait_event, pg_blocking_pids(pid) AS blocked_by,
         now() - xact_start AS transaction_age, now() - query_start AS statement_age,
         left(query, 4000) AS statement
    FROM pg_stat_activity
   WHERE datname = current_database() AND pid <> pg_backend_pid() AND state <> 'idle'
   ORDER BY query_start"
"${db[@]}" -c "
  SELECT l.pid, l.locktype, l.mode, l.granted, l.relation::regclass AS relation
    FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid
   WHERE a.datname = current_database() AND l.pid <> pg_backend_pid() AND NOT l.granted"
"${db[@]}" -c "
  SELECT c.relname, c.reltuples::bigint AS planner_rows, s.n_live_tup, s.n_dead_tup,
         s.last_analyze, s.last_autoanalyze
    FROM pg_class c JOIN pg_stat_user_tables s ON s.relid = c.oid
   WHERE s.n_live_tup + s.n_dead_tup > 1000
   ORDER BY s.n_live_tup + s.n_dead_tup DESC LIMIT 25"
