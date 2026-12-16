//! Records an App installation from what GitHub says about it, for every route that learns of one.

use utopia_core::AppError;
use utopia_store::github_installations::{self, Installation};
use uuid::Uuid;

use crate::github_app::{AppCallError, ConfiguredApp};

const WRITE_ATTEMPTS: usize = 3;

#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    #[error("{0}")]
    Github(String),
    #[error("{0}")]
    Store(#[from] AppError),
}

/// Writes what GitHub says about the installation, trying again when a newer write was spared by the answer.
/// None when GitHub does not know the installation (any row of it is removed).
pub async fn record_installation(
    pool: &sqlx::PgPool,
    configured: &ConfiguredApp,
    id: i64,
    installed_by: Option<Uuid>,
) -> Result<Option<Installation>, RecordError> {
    for _ in 0..WRITE_ATTEMPTS {
        let (found, written) = record_once(pool, configured, id, installed_by).await?;
        if written {
            return Ok(found);
        }
    }
    Err(RecordError::Store(
        anyhow::anyhow!("installation {id} keeps being changed by newer events").into(),
    ))
}

async fn record_once(
    pool: &sqlx::PgPool,
    configured: &ConfiguredApp,
    id: i64,
    installed_by: Option<Uuid>,
) -> Result<(Option<Installation>, bool), RecordError> {
    let host = &configured.app.host;
    let cutoff = Some(github_installations::database_now(pool).await?);
    match configured
        .installation(id, chrono::Utc::now().timestamp())
        .await
    {
        Ok(found) => {
            let installation = found.into_installation(host);
            let written = github_installations::upsert_unless_changed_since(
                pool,
                &installation,
                installed_by,
                cutoff,
            )
            .await?;
            Ok((Some(installation), written))
        }
        Err(AppCallError::NotFound) => {
            let removed =
                github_installations::remove_unless_changed_since(pool, host, id, cutoff).await?;
            Ok((None, removed))
        }
        Err(AppCallError::Other(reason)) => Err(RecordError::Github(reason)),
    }
}
