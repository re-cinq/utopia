//! At boot, each GitHub App's installations are reconciled with what GitHub lists.

use crate::github_app::{ConfiguredApp, GithubApps};
use sqlx::PgPool;
use utopia_store::github_installations;

pub async fn at_boot(pool: PgPool, apps: std::sync::Arc<GithubApps>) {
    let now = chrono::Utc::now().timestamp();
    for (host, outcome) in reconcile(&pool, &apps, now).await {
        match outcome {
            Ok(()) => tracing::info!(host, "GitHub App installations reconciled"),
            Err(error) => {
                tracing::warn!(host, error = %error, "GitHub App installations not reconciled")
            }
        }
    }
}

/// One entry per configured App: its host, and whether its installations could be reconciled.
pub async fn reconcile(
    pool: &PgPool,
    apps: &GithubApps,
    now: i64,
) -> Vec<(String, anyhow::Result<()>)> {
    futures_util::future::join_all(apps.iter().map(|configured| async move {
        let host = configured.app.host.clone();
        (
            host.clone(),
            reconcile_host(pool, configured, &host, now).await,
        )
    }))
    .await
}

async fn reconcile_host(
    pool: &PgPool,
    configured: &ConfiguredApp,
    host: &str,
    now: i64,
) -> anyhow::Result<()> {
    let cutoff = Some(github_installations::database_now(pool).await?);
    let listed = configured.installations(now).await?;
    let listed_ids: Vec<i64> = listed.iter().map(|found| found.id).collect();
    for found in listed {
        github_installations::upsert_unless_changed_since(
            pool,
            &found.into_installation(host),
            None,
            cutoff,
        )
        .await?;
    }
    for stale in github_installations::list(pool, host)
        .await?
        .into_iter()
        .filter(|row| !listed_ids.contains(&row.installation_id))
    {
        github_installations::remove_unless_changed_since(
            pool,
            host,
            stale.installation_id,
            cutoff,
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "github_app_reconcile_tests.rs"]
mod tests;
