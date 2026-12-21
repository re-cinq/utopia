//! RC-076: a connection of the interactive pool that sits idle outside a transaction is ended, so a connection the
//! pool never got back does not cost it a place for ever. The main pool does not set the limit.
use super::{
    connect, connect_interactive, interactive_idle_session_env, interactive_idle_session_millis,
    interactive_idle_session_sql, INTERACTIVE_IDLE_SESSION_TIMEOUT,
};
use std::time::Duration;

const SETTING: &str = "SELECT setting FROM pg_settings WHERE name = 'idle_session_timeout'";

#[test]
fn the_timeout_is_thirty_minutes_unless_the_environment_names_another() {
    assert_eq!(INTERACTIVE_IDLE_SESSION_TIMEOUT, Duration::from_secs(1800));
    assert_eq!(
        interactive_idle_session_sql(None),
        "SET idle_session_timeout = 1800000"
    );
    assert_eq!(
        interactive_idle_session_sql(Some("120")),
        "SET idle_session_timeout = 120000"
    );
    assert_eq!(
        interactive_idle_session_sql(Some("0")),
        "SET idle_session_timeout = 0"
    );
    assert_eq!(
        interactive_idle_session_sql(Some("soon")),
        "SET idle_session_timeout = 1800000"
    );
}

/// Postgres refuses a value above `i32::MAX` milliseconds, and a refused `SET` on every connection would stop the pool.
#[test]
fn a_timeout_beyond_what_postgres_takes_is_cut_to_its_limit() {
    assert_eq!(
        interactive_idle_session_millis(Some("2147483")),
        2_147_483_000
    );
    assert_eq!(
        interactive_idle_session_millis(Some("2147484")),
        2_147_483_647
    );
}

/// A connection of the interactive pool carries the timeout. One that is handed out and then left idle past it is
/// ended by Postgres, and the pool still hands out as many working connections as it has places.
#[tokio::test]
async fn an_interactive_connection_left_idle_past_the_timeout_is_ended_and_its_place_is_free(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = connect_interactive(&url, 2, Duration::from_secs(5)).await?;
    let carried: String = sqlx::query_scalar(SETTING).fetch_one(&pool).await?;
    assert_eq!(
        carried,
        interactive_idle_session_millis(interactive_idle_session_env().as_deref()).to_string()
    );

    let mut left = pool.acquire().await?;
    // Only on this connection the short timeout, so the test does not wait half an hour
    sqlx::query("SET idle_session_timeout = 500")
        .execute(&mut *left)
        .await?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        sqlx::query("SELECT 1").execute(&mut *left).await.is_err(),
        "Postgres ended the idle connection"
    );
    drop(left);

    // Both places of the pool work again, at the same time
    let mut first = pool.acquire().await?;
    let mut second = pool.acquire().await?;
    for connection in [&mut first, &mut second] {
        let one: i32 = sqlx::query_scalar("SELECT 1")
            .fetch_one(&mut **connection)
            .await?;
        assert_eq!(one, 1);
    }
    Ok(())
}

/// A connection of the main pool may hold a session-level advisory lock while it is idle (RC-060), so the main pool
/// keeps what the server says about idle sessions.
#[tokio::test]
async fn the_main_pool_keeps_the_servers_idle_session_setting() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = connect(&url, Some(2)).await?;
    // What a plain connection gets, so a database or role setting counts as the server's too
    let mut plain = <sqlx::PgConnection as sqlx::Connection>::connect(&url).await?;
    let server: String = sqlx::query_scalar(SETTING).fetch_one(&mut plain).await?;
    let pooled: String = sqlx::query_scalar(SETTING).fetch_one(&pool).await?;
    assert_eq!(pooled, server);
    Ok(())
}
