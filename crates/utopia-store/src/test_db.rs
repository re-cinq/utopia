//! Entry point for integration tests that connect to a database (#248).
//!
//! Every DB-connected test opens with the same line: without `UTOPIA_DATABASE_URL` it skips rather than fails,
//! so a plain local `cargo test` needs no database running first. On CI it also skips that way, so green becomes fake: the backend job
//! once had no database, and all 24 store integration tests silently returned, while the migrations job, which did have one, ran only one.
//!
//! So skipping depends on the context: where `UTOPIA_TEST_REQUIRE_DB` is set (CI's backend job,
//! which now brings its own Postgres), having no database is a failure: what was meant to run but did not must stay visible.
//!
//! Here we only supply the address and do not migrate: most callers assume the database is already migrated. For an empty database, first run
//! `cargo run -p utopia-store --example migrate`, as CI does too.

/// The database address for DB-connected tests. `None` = skip this run.
///
/// Panics when `UTOPIA_TEST_REQUIRE_DB` is set without an address: this is for CI. There, skipping
/// is the same as the test not running at all, so it must not show green.
pub fn url() -> Option<String> {
    match std::env::var("UTOPIA_DATABASE_URL") {
        Ok(u) if !u.trim().is_empty() => Some(u),
        _ => {
            if std::env::var_os("UTOPIA_TEST_REQUIRE_DB").is_some() {
                panic!(
                    "UTOPIA_TEST_REQUIRE_DB is set but UTOPIA_DATABASE_URL is not:                      this run must not skip database-backed tests"
                );
            }
            eprintln!(
                "跳过：未设 UTOPIA_DATABASE_URL（设 UTOPIA_TEST_REQUIRE_DB=1 让跳过变成失败）"
            );
            None
        }
    }
}

/// Tests that fill a base with a very large number of statements (`phrase_bindings::BIND_AT_ONCE_LIMIT`, 100,000) take
/// this lock for their whole run and clean up with [`delete_large_organization`] (#221).
///
/// The test database has no useful statistics on `facts`, so the planner guesses. Several such bases at once multiply what
/// it guesses over, and each test slows the others' insert and cleanup. Holding the lock runs them one after the other.
pub static LARGE_BASE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Runs a test's schema change on the shared `jobs` table (a trigger that injects a fault, and its removal) one
/// test at a time.
///
/// Tests run in parallel against one database. Two such changes at once can each hold a lock on `jobs` while waiting
/// for the other's, and Postgres then fails one of them with "deadlock detected". The transaction-level advisory lock
/// taken first makes them queue instead. Ordinary reads and writes of `jobs` do not take it.
pub async fn change_jobs_schema(pool: &sqlx::PgPool, sql: &str) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('utopia test: schema change on jobs'))")
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(sql).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// Takes statistics of `facts` and `fact_evidence` after a test wrote a very large number of rows into them, before
/// the next statement reads them.
///
/// Statistics from before the write make the planner expect a handful of rows. Worse, a plan already made on the
/// same pooled connection is used again: the triggers on `fact_evidence` planned their lookup into `facts` for the
/// one row of an earlier write, and with a nearly empty `facts` that lookup is a sequential scan, repeated for each
/// of 100,000 new rows. Whether the connection was the same one decided whether CI hung. `ANALYZE` makes every plan
/// that reads these tables be made again.
pub async fn analyze_large_base(pool: &sqlx::PgPool) -> anyhow::Result<()> {
    sqlx::query("ANALYZE facts, fact_evidence")
        .execute(pool)
        .await?;
    Ok(())
}

/// Deletes an organization whose base holds a very large number of statements, for the cleanup of a test that holds
/// [`LARGE_BASE`].
///
/// Each deleted statement runs two foreign keys of `facts` on itself: the cascade of `facts_from_statement_same_kb`,
/// and at commit the check of `facts_supersedes_same_kb`. With no statistics on `facts`, or ones taken while it was
/// nearly empty, the plan of either can read the whole base on every call: for 100,000 statements that took minutes
/// instead of 5 s and stalled CI (#221). `ANALYZE` right before the delete gives both a plan on their own index. It runs
/// on its own connection, so no plan cached before the `ANALYZE` is used.
pub async fn delete_large_organization(org: uuid::Uuid) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use sqlx::Connection as _;
    let url = url().context("the test database went away")?;
    let mut conn = sqlx::PgConnection::connect(&url).await?;
    sqlx::query("ANALYZE facts").execute(&mut conn).await?;
    sqlx::query("DELETE FROM organizations WHERE id=$1")
        .bind(org)
        .execute(&mut conn)
        .await?;
    conn.close().await?;
    Ok(())
}
