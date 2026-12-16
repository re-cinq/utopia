//! GitHub App installations a deployment remembers, per host (9039).

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use utopia_core::AppResult;
use uuid::Uuid;

/// An installation of the GitHub App on one account of one host, as the deployment remembers it.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Installation {
    pub host: String,
    pub installation_id: i64,
    pub account_login: String,
    pub account_type: String,
    pub repository_selection: String,
    pub suspended: bool,
}

const COLUMNS: &str = "host, installation_id, account_login, account_type, repository_selection,
                       suspended_at IS NOT NULL AS suspended";

/// Remembers an installation, updating it when this host already has its id; another installation of the same account
/// (a reinstall gets a new id) is dropped first, and `installed_by` is kept from the first time.
pub async fn upsert(
    pool: &PgPool,
    installation: &Installation,
    installed_by: Option<Uuid>,
) -> AppResult<()> {
    upsert_unless_changed_since(pool, installation, installed_by, None).await?;
    Ok(())
}

/// The database clock, for a `cutoff` read before a slow look at GitHub.
pub async fn database_now(pool: &PgPool) -> AppResult<DateTime<Utc>> {
    Ok(sqlx::query_scalar("SELECT now()").fetch_one(pool).await?)
}

/// Like `upsert`, but a row written after `cutoff` is left as it is: a webhook recorded it more recently than the
/// listing this installation comes from. Whether the installation was written: false when a newer row was spared.
pub async fn upsert_unless_changed_since(
    pool: &PgPool,
    installation: &Installation,
    installed_by: Option<Uuid>,
    cutoff: Option<DateTime<Utc>>,
) -> AppResult<bool> {
    // Not one CTE statement: its insert would still meet the unique login index of the row its delete removes.
    let mut tx = pool.begin().await?;
    sqlx::query(
        "DELETE FROM github_installations
          WHERE host = $1 AND installation_id <> $2 AND lower(account_login) = lower($3)
            AND ($4::timestamptz IS NULL OR updated_at < $4)",
    )
    .bind(&installation.host)
    .bind(installation.installation_id)
    .bind(&installation.account_login)
    .bind(cutoff)
    .execute(&mut *tx)
    .await?;
    let written = sqlx::query(
        "INSERT INTO github_installations
             (host, installation_id, account_login, account_type, repository_selection, suspended_at, installed_by)
         VALUES ($1, $2, $3, $4, $5, CASE WHEN $6 THEN now() END, $7)
         ON CONFLICT (host, installation_id) DO UPDATE SET
             account_login = $3, account_type = $4, repository_selection = $5,
             suspended_at = CASE WHEN $6 THEN COALESCE(github_installations.suspended_at, now()) END,
             updated_at = now()
         WHERE $8::timestamptz IS NULL OR github_installations.updated_at < $8",
    )
    .bind(&installation.host)
    .bind(installation.installation_id)
    .bind(&installation.account_login)
    .bind(&installation.account_type)
    .bind(&installation.repository_selection)
    .bind(installation.suspended)
    .bind(installed_by)
    .bind(cutoff)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(written.rows_affected() > 0)
}

/// The installation of the account `owner` on this host, whatever the case of its login.
pub async fn for_owner(pool: &PgPool, host: &str, owner: &str) -> AppResult<Option<Installation>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM github_installations WHERE host = $1 AND lower(account_login) = lower($2)"
    ))
    .bind(host)
    .bind(owner)
    .fetch_optional(pool)
    .await?)
}

/// Forgets an installation, for when the App is uninstalled.
pub async fn remove(pool: &PgPool, host: &str, installation_id: i64) -> AppResult<()> {
    remove_unless_changed_since(pool, host, installation_id, None).await?;
    Ok(())
}

/// Like `remove`, but a row written after `cutoff` stays: a webhook recorded it more recently than the listing that
/// lacks it. Whether the installation is gone: false only when a newer row was spared.
pub async fn remove_unless_changed_since(
    pool: &PgPool,
    host: &str,
    installation_id: i64,
    cutoff: Option<DateTime<Utc>>,
) -> AppResult<bool> {
    let removed = sqlx::query(
        "DELETE FROM github_installations
          WHERE host = $1 AND installation_id = $2 AND ($3::timestamptz IS NULL OR updated_at < $3)",
    )
    .bind(host)
    .bind(installation_id)
    .bind(cutoff)
    .execute(pool)
    .await?
    .rows_affected();
    if removed > 0 {
        return Ok(true);
    }
    let spared: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM github_installations WHERE host = $1 AND installation_id = $2)",
    )
    .bind(host)
    .bind(installation_id)
    .fetch_one(pool)
    .await?;
    Ok(!spared)
}

/// The host's installations, ordered by login without regard to case.
pub async fn list(pool: &PgPool, host: &str) -> AppResult<Vec<Installation>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM github_installations WHERE host = $1 ORDER BY lower(account_login)"
    ))
    .bind(host)
    .fetch_all(pool)
    .await?)
}

/// Whether this delivery id was already applied; GitHub redelivers, and an applied delivery is not applied again.
pub async fn delivery_seen(pool: &PgPool, delivery_id: &str) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM github_webhook_deliveries WHERE delivery_id = $1)",
    )
    .bind(delivery_id)
    .fetch_one(pool)
    .await?)
}

/// Records a delivery id as applied.
pub async fn remember_delivery(pool: &PgPool, delivery_id: &str) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO github_webhook_deliveries (delivery_id) VALUES ($1) ON CONFLICT DO NOTHING",
    )
    .bind(delivery_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Drops delivery ids older than `days`; GitHub redelivers only within a short window.
pub async fn forget_deliveries_older_than(pool: &PgPool, days: i32) -> AppResult<u64> {
    let deleted = sqlx::query(
        "DELETE FROM github_webhook_deliveries WHERE received_at < now() - make_interval(days => $1)",
    )
    .bind(days)
    .execute(pool)
    .await?;
    Ok(deleted.rows_affected())
}

#[cfg(test)]
#[path = "github_installations_tests.rs"]
mod tests;
