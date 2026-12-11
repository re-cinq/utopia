//! RC-060: a connection that sits idle inside an open transaction is ended, so the locks it holds are freed.
use super::{
    connect, idle_in_transaction_env, idle_in_transaction_millis, idle_in_transaction_sql,
    IDLE_IN_TRANSACTION_TIMEOUT,
};
use std::time::Duration;

#[test]
fn the_timeout_is_thirty_minutes_unless_the_environment_names_another() {
    assert_eq!(IDLE_IN_TRANSACTION_TIMEOUT, Duration::from_secs(1800));
    assert_eq!(
        idle_in_transaction_sql(None),
        "SET idle_in_transaction_session_timeout = 1800000"
    );
    assert_eq!(
        idle_in_transaction_sql(Some("120")),
        "SET idle_in_transaction_session_timeout = 120000"
    );
    assert_eq!(
        idle_in_transaction_sql(Some("0")),
        "SET idle_in_transaction_session_timeout = 0"
    );
    assert_eq!(
        idle_in_transaction_sql(Some("soon")),
        "SET idle_in_transaction_session_timeout = 1800000"
    );
}

/// Postgres refuses a value above `i32::MAX` milliseconds, and a refused `SET` on every connection would stop the pool.
#[test]
fn a_timeout_beyond_what_postgres_takes_is_cut_to_its_limit() {
    assert_eq!(idle_in_transaction_millis(Some("2147483")), 2_147_483_000);
    assert_eq!(idle_in_transaction_millis(Some("2147484")), 2_147_483_647);
    assert_eq!(
        idle_in_transaction_millis(Some("18446744073709551615")),
        2_147_483_647
    );
}

/// A connection of the pool carries the timeout, and a transaction left open without work past it is ended: its lock is
/// free again for the next caller, who would otherwise have waited for ever.
#[tokio::test]
async fn a_transaction_left_idle_past_the_timeout_ends_and_frees_its_lock() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = connect(&url, Some(4)).await?;
    let carried: String = sqlx::query_scalar(
        "SELECT setting FROM pg_settings WHERE name = 'idle_in_transaction_session_timeout'",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        carried,
        idle_in_transaction_millis(idle_in_transaction_env().as_deref()).to_string()
    );

    let key: i64 = 60_060_060;
    let mut stuck = pool.acquire().await?;
    let mut other = pool.acquire().await?;
    sqlx::query("BEGIN").execute(&mut *stuck).await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(key)
        .execute(&mut *stuck)
        .await?;
    let held: bool = sqlx::query_scalar("SELECT NOT pg_try_advisory_xact_lock($1)")
        .bind(key)
        .fetch_one(&mut *other)
        .await?;
    assert!(held, "the open transaction holds the lock");
    // Only now the short timeout, so the check above cannot race it
    sqlx::query("SET idle_in_transaction_session_timeout = 500")
        .execute(&mut *stuck)
        .await?;

    tokio::time::sleep(Duration::from_millis(1500)).await;
    let free: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(key)
        .fetch_one(&mut *other)
        .await?;
    assert!(
        free,
        "Postgres ended the idle transaction and its lock is free"
    );
    assert!(
        sqlx::query("SELECT 1").execute(&mut *stuck).await.is_err(),
        "the idle connection was ended"
    );
    stuck.detach();
    Ok(())
}
