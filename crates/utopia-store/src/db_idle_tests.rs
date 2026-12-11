//! RC-060: a connection that sits idle inside an open transaction is ended, so the locks it holds are freed.
use super::{connect, idle_in_transaction_sql, IDLE_IN_TRANSACTION_TIMEOUT};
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

/// A connection of the pool carries the timeout, and a transaction left open without work past it is ended: its lock is
/// free again for the next caller, who would otherwise have waited for ever.
#[tokio::test]
async fn a_transaction_left_idle_past_the_timeout_ends_and_frees_its_lock() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = connect(&url, Some(4)).await?;
    let carried: String = sqlx::query_scalar("SHOW idle_in_transaction_session_timeout")
        .fetch_one(&pool)
        .await?;
    assert_eq!(carried, "30min");

    let key: i64 = 60_060_060;
    let mut stuck = pool.acquire().await?;
    sqlx::query("SET idle_in_transaction_session_timeout = 500")
        .execute(&mut *stuck)
        .await?;
    sqlx::query("BEGIN").execute(&mut *stuck).await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(key)
        .execute(&mut *stuck)
        .await?;
    let mut other = pool.acquire().await?;
    let held: bool = sqlx::query_scalar("SELECT NOT pg_try_advisory_xact_lock($1)")
        .bind(key)
        .fetch_one(&mut *other)
        .await?;
    assert!(held, "the open transaction holds the lock");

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
