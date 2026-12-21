use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use std::time::Duration;

/// Default connection pool cap.
///
/// **It is no longer equal to the worker concurrency** (the worker default is already 64, see migration 0011), and this is deliberate:
/// background tasks spend most of their time waiting on model responses, and during that time they hold no connection and are throttled
/// to around ten by the per-model semaphore. The pool has to cover the ones that are **actually doing work** — per-chunk epoch checks, vector search,
/// unmatched-statistics and other short queries, which arrive in bursts.
///
/// It used to be hardcoded at 10, while the worker default was 32 — a threefold over-subscription. Hitting it first slows requests down, then causes timeouts,
/// instead of any single place reporting "the pool is too small". So the criterion for this number is "how many short queries run at the same time",
/// not "how many task slots there are"; when the worker is raised further, it is the former that must scale.
const DEFAULT_MAX_CONNECTIONS: u32 = 32;

fn pool_options(max_connections: u32) -> PgPoolOptions {
    PgPoolOptions::new()
        .max_connections(max_connections)
        // Fail loudly and early when no connection can be had, rather than leaving the request hanging on the default 30 seconds —
        // so that when the pool is undersized, it is visible that the pool is the problem
        .acquire_timeout(Duration::from_secs(10))
}

/// How long a connection may sit inside an open transaction doing nothing before Postgres ends it (RC-060).
///
/// A transaction that stopped without a commit or a rollback keeps every lock it took, and whoever waits on one of them
/// waits for ever: Postgres sees no deadlock, because the holder waits on nobody. Ending the connection rolls the
/// transaction back and frees its locks, transaction-level advisory locks included. A transaction that works never sits
/// idle this long: its statements run one after the other, and a long statement is not idle. Session-level advisory
/// locks held on an idle connection outside a transaction are not affected.
pub const IDLE_IN_TRANSACTION_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// How long an export's transaction may sit idle between two pages while its client is not reading (RC-060). An export
/// streams the whole base from one snapshot transaction, so it waits on its client, outside the database, with the
/// transaction open: a client that pauses for longer than [`IDLE_IN_TRANSACTION_TIMEOUT`] would see its download cut
/// off after the `200`. Two hours is as long as `UtopiaDatabaseLongTransaction` lets a transaction run before it reports.
pub const STREAM_IDLE_IN_TRANSACTION_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);

/// Lets the current transaction sit idle for at least `budget` (`SET LOCAL`, so it ends with the transaction). Keeps a
/// longer limit, and keeps no limit where the deployment turned the timeout off (`0`).
pub async fn allow_idle_while_streaming(
    connection: &mut sqlx::PgConnection,
    budget: Duration,
) -> sqlx::Result<()> {
    let millis = budget.as_millis().min(i32::MAX as u128) as i64;
    sqlx::query(
        "SELECT set_config('idle_in_transaction_session_timeout', GREATEST(setting::bigint, $1)::text, true)
           FROM pg_settings
          WHERE name = 'idle_in_transaction_session_timeout' AND setting <> '0'",
    )
    .bind(millis)
    .execute(connection)
    .await?;
    Ok(())
}

/// The `SET` each connection of both pools runs when it opens, with the timeout `UTOPIA_DB_IDLE_IN_TRANSACTION_SECS`
/// names (seconds; `0` turns the timeout off), else [`IDLE_IN_TRANSACTION_TIMEOUT`].
pub fn idle_in_transaction_sql(env: Option<&str>) -> String {
    format!(
        "SET idle_in_transaction_session_timeout = {}",
        idle_in_transaction_millis(env)
    )
}

/// The timeout in milliseconds, at most Postgres's own limit for the setting (`i32::MAX`): a larger value would make
/// every new connection's `SET` fail, and the pool would not start.
pub fn idle_in_transaction_millis(env: Option<&str>) -> u64 {
    timeout_millis(env, IDLE_IN_TRANSACTION_TIMEOUT)
}

/// Seconds from the environment as milliseconds, else `default`; never above `i32::MAX`.
fn timeout_millis(env: Option<&str>, default: Duration) -> u64 {
    env.and_then(|v| v.trim().parse::<u64>().ok())
        .map(|secs| secs.saturating_mul(1000))
        .unwrap_or(default.as_millis() as u64)
        .min(i32::MAX as u64)
}

fn idle_in_transaction_env() -> Option<String> {
    std::env::var("UTOPIA_DB_IDLE_IN_TRANSACTION_SECS").ok()
}

fn idle_in_transaction_from_env() -> String {
    idle_in_transaction_sql(idle_in_transaction_env().as_deref())
}

/// How long a connection of the interactive pool may sit idle outside a transaction before Postgres ends it (RC-076).
///
/// A read whose caller gives up while it waits for the answer can leave its connection handed out for ever: over TLS
/// the driver's return to the pool then waits on the server, which waits on the driver. Nothing in the pool ends that,
/// so each such read costs the pool one connection until none is left. Postgres ending the session breaks the wait,
/// and the pool has the connection's place back.
///
/// The pool itself closes a connection after 10 minutes unused or 30 minutes of life, so no connection that works is
/// idle this long. Only the interactive pool sets it: a connection of the main pool may hold a session-level advisory
/// lock while it is idle (RC-060), and ending that one would free the lock under a running job.
pub const INTERACTIVE_IDLE_SESSION_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// The `SET` each connection of the interactive pool runs when it opens, with the timeout
/// `UTOPIA_DB_INTERACTIVE_IDLE_SESSION_SECS` names (seconds; `0` turns the timeout off), else
/// [`INTERACTIVE_IDLE_SESSION_TIMEOUT`].
pub fn interactive_idle_session_sql(env: Option<&str>) -> String {
    format!(
        "SET idle_session_timeout = {}",
        interactive_idle_session_millis(env)
    )
}

/// The timeout in milliseconds, at most Postgres's own limit for the setting (`i32::MAX`).
pub fn interactive_idle_session_millis(env: Option<&str>) -> u64 {
    timeout_millis(env, INTERACTIVE_IDLE_SESSION_TIMEOUT)
}

fn interactive_idle_session_env() -> Option<String> {
    std::env::var("UTOPIA_DB_INTERACTIVE_IDLE_SESSION_SECS").ok()
}

/// A quarter of the main pool, never fewer than 2.
pub fn interactive_pool_size(main_max_connections: u32) -> u32 {
    (main_max_connections / 4).max(2)
}

/// A pool for interactive reads: Postgres cancels every statement on it after `statement_timeout`.
/// The server enforces it, because a client-side timeout would leave the query running in Postgres.
///
/// JIT is off on this pool (RC-034). Its reads touch few rows, but on a large base the planner's
/// cost estimate passes the JIT thresholds, and compiling the plan then takes seconds where running
/// it takes milliseconds. The ordinary pool keeps the server's setting for long background scans.
///
/// Postgres also ends a connection of this pool that sits idle outside a transaction for
/// [`INTERACTIVE_IDLE_SESSION_TIMEOUT`] (RC-076).
pub async fn connect_interactive(
    database_url: &str,
    max_connections: u32,
    statement_timeout: Duration,
) -> anyhow::Result<PgPool> {
    connect_interactive_with(
        database_url,
        max_connections,
        statement_timeout,
        interactive_idle_session_sql(interactive_idle_session_env().as_deref()),
    )
    .await
}

/// [`connect_interactive`] with the idle-session `SET` given, so a test can use a limit of seconds.
async fn connect_interactive_with(
    database_url: &str,
    max_connections: u32,
    statement_timeout: Duration,
    set_idle_session: String,
) -> anyhow::Result<PgPool> {
    let set_timeout = format!("SET statement_timeout = {}", statement_timeout.as_millis());
    let set_idle = idle_in_transaction_from_env();
    let pool = pool_options(max_connections)
        .after_connect(move |connection, _meta| {
            let set_timeout = set_timeout.clone();
            let set_idle = set_idle.clone();
            let set_idle_session = set_idle_session.clone();
            Box::pin(async move {
                sqlx::query(&set_timeout).execute(&mut *connection).await?;
                sqlx::query(&set_idle).execute(&mut *connection).await?;
                sqlx::query(&set_idle_session)
                    .execute(&mut *connection)
                    .await?;
                sqlx::query("SET jit = off")
                    .execute(&mut *connection)
                    .await?;
                Ok(())
            })
        })
        .connect(database_url)
        .await?;
    Ok(pool)
}

pub async fn connect(database_url: &str, max_connections: Option<u32>) -> anyhow::Result<PgPool> {
    let max = max_connections.unwrap_or(DEFAULT_MAX_CONNECTIONS).max(2);
    let set_idle = idle_in_transaction_from_env();
    tracing::info!(statement = %set_idle, "a connection idle inside a transaction is ended after this long");
    let pool = pool_options(max)
        .after_connect(move |connection, _meta| {
            let set_idle = set_idle.clone();
            Box::pin(async move {
                sqlx::query(&set_idle).execute(&mut *connection).await?;
                Ok(())
            })
        })
        .connect(database_url)
        .await?;
    tracing::info!(
        max_connections = max,
        "database connection pool established"
    );
    Ok(pool)
}

pub async fn migrate(pool: &PgPool) -> anyhow::Result<()> {
    sqlx::migrate!("../../migrations").run(pool).await?;
    Ok(())
}

#[cfg(test)]
#[path = "db_interactive_tests.rs"]
mod interactive_tests;

#[cfg(test)]
#[path = "db_idle_tests.rs"]
mod idle_tests;

#[cfg(test)]
#[path = "db_idle_session_tests.rs"]
mod idle_session_tests;
