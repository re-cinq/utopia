//! The interactive read pool: a quarter of the main pool, at least 2; every connection has a server-side `statement_timeout`,
//! Postgres cancels a statement that reaches it, and the caller can tell the error is a read timeout. Skipped without `UTOPIA_DATABASE_URL`.
use super::{connect, connect_interactive, interactive_pool_size};
use sqlx::PgPool;
use std::time::Duration;
use utopia_core::AppError;

#[test]
fn pool_size_is_a_quarter_of_the_main_pool_and_at_least_2() {
    let sizes: Vec<u32> = [100, 32, 10, 8, 4, 2]
        .into_iter()
        .map(interactive_pool_size)
        .collect();
    assert_eq!(sizes, [25, 8, 2, 2, 2, 2]);
}

#[tokio::test]
async fn postgres_cancels_a_statement_that_outlives_the_timeout() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = connect_interactive(&url, 2, Duration::from_millis(200)).await?;

    let quick: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&pool).await?;
    let slow = sqlx::query("SELECT pg_sleep(5)").execute(&pool).await;

    assert_eq!(quick, 1);
    assert!(AppError::from(slow.unwrap_err()).is_timeout());
    Ok(())
}

async fn show_jit(pool: &PgPool) -> anyhow::Result<String> {
    Ok(sqlx::query_scalar("SHOW jit").fetch_one(pool).await?)
}

/// Whether Postgres compiled the statement's plan, read from `EXPLAIN (ANALYZE, FORMAT JSON)`,
/// with the JIT threshold at 0 so that any plan qualifies.
async fn compiles(pool: &PgPool, statement: &str) -> anyhow::Result<bool> {
    let mut connection = pool.acquire().await?;
    compiles_on(&mut connection, statement).await
}

async fn compiles_on(connection: &mut sqlx::PgConnection, statement: &str) -> anyhow::Result<bool> {
    sqlx::query("SET jit_above_cost = 0")
        .execute(&mut *connection)
        .await?;
    let plan: serde_json::Value =
        sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {statement}"))
            .fetch_one(&mut *connection)
            .await?;
    sqlx::query("RESET jit_above_cost")
        .execute(&mut *connection)
        .await?;
    Ok(plan[0].get("JIT").is_some())
}

/// The check above can see a compiled plan at all: with JIT on, the same statement is compiled. Skipped on a server built without JIT.
#[tokio::test]
async fn the_compile_check_sees_a_plan_compiled_where_jit_is_on() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let mut plain = <sqlx::PgConnection as sqlx::Connection>::connect(&url).await?;
    let available: bool = sqlx::query_scalar("SELECT pg_jit_available()")
        .fetch_one(&mut plain)
        .await?;
    if !available {
        return Ok(());
    }
    sqlx::query("SET jit = on").execute(&mut plain).await?;
    let compiled = compiles_on(&mut plain, "SELECT sum(n) FROM generate_series(1, 1000) n").await?;
    assert!(compiled);
    Ok(())
}

#[tokio::test]
async fn interactive_pool_reports_jit_off() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = connect_interactive(&url, 2, Duration::from_millis(200)).await?;
    let mut first = pool.acquire().await?;
    let mut second = pool.acquire().await?;
    let mut settings = Vec::new();
    for connection in [&mut first, &mut second] {
        let jit: String = sqlx::query_scalar("SHOW jit")
            .fetch_one(&mut **connection)
            .await?;
        settings.push(jit);
    }
    assert_eq!(settings, ["off", "off"]);
    Ok(())
}

#[tokio::test]
async fn interactive_pool_compiles_no_plan_over_the_jit_threshold() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = connect_interactive(&url, 2, Duration::from_millis(200)).await?;
    let compiled = compiles(&pool, "SELECT sum(n) FROM generate_series(1, 1000) n").await?;
    assert!(!compiled);
    Ok(())
}

#[tokio::test]
async fn ordinary_pool_keeps_the_servers_jit_setting() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = connect(&url, Some(2)).await?;
    // What a plain connection gets, so a database or role setting counts as the server's too
    let mut plain = <sqlx::PgConnection as sqlx::Connection>::connect(&url).await?;
    let server: String = sqlx::query_scalar("SHOW jit").fetch_one(&mut plain).await?;
    assert_eq!(show_jit(&pool).await?, server);
    Ok(())
}
