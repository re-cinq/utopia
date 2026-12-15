//! GitHub App installations a deployment remembers, per host (9038).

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
    // Not one CTE statement: its insert would still meet the unique login index of the row its delete removes.
    let mut tx = pool.begin().await?;
    sqlx::query(
        "DELETE FROM github_installations
          WHERE host = $1 AND installation_id <> $2 AND lower(account_login) = lower($3)",
    )
    .bind(&installation.host)
    .bind(installation.installation_id)
    .bind(&installation.account_login)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO github_installations
             (host, installation_id, account_login, account_type, repository_selection, suspended_at, installed_by)
         VALUES ($1, $2, $3, $4, $5, CASE WHEN $6 THEN now() END, $7)
         ON CONFLICT (host, installation_id) DO UPDATE SET
             account_login = $3, account_type = $4, repository_selection = $5,
             suspended_at = CASE WHEN $6 THEN COALESCE(github_installations.suspended_at, now()) END,
             updated_at = now()",
    )
    .bind(&installation.host)
    .bind(installation.installation_id)
    .bind(&installation.account_login)
    .bind(&installation.account_type)
    .bind(&installation.repository_selection)
    .bind(installation.suspended)
    .bind(installed_by)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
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
    sqlx::query("DELETE FROM github_installations WHERE host = $1 AND installation_id = $2")
        .bind(host)
        .bind(installation_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Marks an installation suspended or resumed; a suspension keeps the time it began.
pub async fn set_suspended(
    pool: &PgPool,
    host: &str,
    installation_id: i64,
    suspended: bool,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE github_installations
            SET suspended_at = CASE WHEN $3 THEN COALESCE(suspended_at, now()) END, updated_at = now()
          WHERE host = $1 AND installation_id = $2",
    )
    .bind(host)
    .bind(installation_id)
    .bind(suspended)
    .execute(pool)
    .await?;
    Ok(())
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

/// Whether this delivery id is seen for the first time; GitHub redelivers, and a delivery is applied once.
pub async fn first_delivery(pool: &PgPool, delivery_id: &str) -> AppResult<bool> {
    let inserted = sqlx::query(
        "INSERT INTO github_webhook_deliveries (delivery_id) VALUES ($1) ON CONFLICT DO NOTHING",
    )
    .bind(delivery_id)
    .execute(pool)
    .await?;
    Ok(inserted.rows_affected() == 1)
}

/// Releases a delivery id whose application failed, so GitHub's redelivery is applied.
pub async fn forget_delivery(pool: &PgPool, delivery_id: &str) -> AppResult<()> {
    sqlx::query("DELETE FROM github_webhook_deliveries WHERE delivery_id = $1")
        .bind(delivery_id)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
#[path = "github_installations_tests.rs"]
mod tests;
