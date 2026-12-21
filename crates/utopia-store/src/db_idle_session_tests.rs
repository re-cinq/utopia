//! RC-076: a connection of the interactive pool that sits idle outside a transaction is ended, so a connection the
//! pool never got back does not cost it a place for ever. The main pool does not set the limit.
use super::{
    connect, connect_interactive, connect_interactive_with, interactive_idle_session_env,
    interactive_idle_session_millis, interactive_idle_session_sql,
    INTERACTIVE_IDLE_SESSION_TIMEOUT,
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

/// The database address as it is and with TLS required, where the server takes TLS. `None` = skip this run.
///
/// Panics when `UTOPIA_TEST_REQUIRE_TLS_DB` is set and the server takes none: on CI a skipped test must not show green.
async fn plain_and_tls_url() -> anyhow::Result<Option<(String, String)>> {
    let Some(url) = crate::test_db::url() else {
        return Ok(None);
    };
    let mut plain = <sqlx::PgConnection as sqlx::Connection>::connect(&url).await?;
    let ssl: String = sqlx::query_scalar("SHOW ssl").fetch_one(&mut plain).await?;
    if ssl != "on" {
        if std::env::var_os("UTOPIA_TEST_REQUIRE_TLS_DB").is_some() {
            panic!("UTOPIA_TEST_REQUIRE_TLS_DB is set but the test database takes no TLS (SHOW ssl = {ssl})");
        }
        eprintln!("skipped: the test database takes no TLS (SHOW ssl = {ssl})");
        return Ok(None);
    }
    // Whatever the address says about TLS, this test requires it
    let (base, query) = url.split_once('?').unwrap_or((&url, ""));
    let mut parameters: Vec<&str> = query
        .split('&')
        .filter(|p| !p.is_empty() && !p.starts_with("sslmode="))
        .collect();
    parameters.push("sslmode=require");
    let tls = format!("{base}?{}", parameters.join("&"));
    Ok(Some((url, tls)))
}

/// The fault itself (RC-076), over TLS as in a deployment: reads whose caller gives up while they wait for the answer,
/// and which the statement timeout then ends on the server. With sqlx 0.8.6 some of them leave their connection handed
/// out for ever. The pool's idle-session limit, here 1 second, makes Postgres end those sessions, and the pool then
/// hands out every place again. Without the limit the places never come back and this test fails on the pool's own
/// wait for a connection.
#[tokio::test]
async fn a_pool_whose_reads_were_dropped_mid_wait_over_tls_has_every_place_back(
) -> anyhow::Result<()> {
    let Some((plain, url)) = plain_and_tls_url().await? else {
        return Ok(());
    };
    const PLACES: u32 = 4;
    let pool = connect_interactive_with(
        &url,
        PLACES,
        Duration::from_secs(1),
        "SET idle_session_timeout = 1000".to_string(),
    )
    .await?;

    // 48 reads that would take 30 seconds each, eight at a time on four places. Each is given up 0 to 0.7 seconds
    // after Postgres shows it running, before the statement timeout of one second ends it on the server
    let watch = sqlx::postgres::PgPoolOptions::new()
        .max_connections(8)
        .connect(&plain)
        .await?;
    for round in 0..6u64 {
        let mut reads = Vec::new();
        for slot in 0..8u64 {
            let pool = pool.clone();
            let watch = watch.clone();
            let give_up = Duration::from_millis(((round * 8 + slot) * 7919 + 13) % 700);
            reads.push(tokio::spawn(async move {
                let mut connection = pool.acquire().await?;
                let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                    .fetch_one(&mut *connection)
                    .await?;
                let read = tokio::spawn(async move {
                    sqlx::query("SELECT pg_sleep(30)")
                        .execute(&mut *connection)
                        .await
                });
                // What is given up is a read Postgres is running, not one that is still on its way to the server
                tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let running: bool = sqlx::query_scalar(
                            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                              WHERE pid = $1 AND state = 'active' AND query = 'SELECT pg_sleep(30)')",
                        )
                        .bind(pid)
                        .fetch_one(&watch)
                        .await?;
                        if running {
                            return anyhow::Ok(());
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await??;
                tokio::time::sleep(give_up).await;
                read.abort();
                let given_up = read.await.is_err_and(|stopped| stopped.is_cancelled());
                anyhow::ensure!(given_up, "the read ended before its caller gave up");
                anyhow::Ok(())
            }));
        }
        for read in reads {
            read.await??;
        }
    }
    watch.close().await;

    // Every place at the same time. Without the limit a lost place never comes back, and the pool's own wait of
    // 10 seconds ends this with an error. A connection taken here waits for the others, so it drops the short limit
    let mut taken = Vec::new();
    for _ in 0..PLACES {
        let mut connection = pool.acquire().await?;
        sqlx::query("SET idle_session_timeout = 0")
            .execute(&mut *connection)
            .await?;
        taken.push(connection);
    }
    for connection in taken.iter_mut() {
        let one: i32 = sqlx::query_scalar("SELECT 1")
            .fetch_one(&mut **connection)
            .await?;
        assert_eq!(one, 1);
    }
    Ok(())
}
