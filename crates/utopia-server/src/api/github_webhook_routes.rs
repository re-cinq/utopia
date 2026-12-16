//! GitHub's webhook deliveries for a configured App: verified, deduplicated, then applied.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use utopia_core::AppResult;
use utopia_store::github_installations;

use crate::github_app::{AppCallError, ConfiguredApp};
use crate::github_webhook::{signature_matches, wakes};
use crate::state::AppState;

#[derive(Deserialize)]
struct InstallationEvent {
    action: String,
    installation: InstallationRef,
}

#[derive(Deserialize)]
struct InstallationRef {
    id: i64,
}

const DELIVERY_RETAIN_DAYS: i32 = 7;

/// Forget delivery ids older than a week, once a day.
pub fn spawn_delivery_retention(pool: sqlx::PgPool) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(24 * 60 * 60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if let Err(error) =
                github_installations::forget_deliveries_older_than(&pool, DELIVERY_RETAIN_DAYS)
                    .await
            {
                tracing::warn!(%error, "GitHub webhook deliveries not pruned");
            }
        }
    });
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

pub async fn receive(
    State(state): State<AppState>,
    Path(host): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let Some(configured) = state.github_apps.for_host(&host) else {
        return StatusCode::NOT_FOUND;
    };
    let app = &configured.app;
    if !signature_matches(app, &body, header_text(&headers, "x-hub-signature-256")) {
        return StatusCode::UNAUTHORIZED;
    }
    let Some(delivery) = header_text(&headers, "x-github-delivery").filter(|id| !id.is_empty())
    else {
        return StatusCode::BAD_REQUEST;
    };
    match github_installations::delivery_seen(&state.pool, delivery).await {
        Ok(false) => {}
        Ok(true) => return StatusCode::OK,
        Err(error) => {
            tracing::error!(%error, "GitHub webhook delivery could not be looked up");
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
    }
    let event = header_text(&headers, "x-github-event").unwrap_or_default();
    if let Err(error) = apply(&state, configured, event, &body).await {
        tracing::error!(%error, delivery, "GitHub webhook delivery failed to apply");
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    if let Err(error) = github_installations::remember_delivery(&state.pool, delivery).await {
        tracing::error!(%error, delivery, "GitHub webhook delivery could not be remembered");
    }
    StatusCode::ACCEPTED
}

fn parse_payload<T: DeserializeOwned>(body: &[u8]) -> AppResult<T> {
    Ok(serde_json::from_slice(body).map_err(anyhow::Error::from)?)
}

async fn apply(
    state: &AppState,
    configured: &ConfiguredApp,
    event: &str,
    body: &[u8],
) -> AppResult<()> {
    let host = &configured.app.host;
    match event {
        "installation" => apply_installation(state, configured, parse_payload(body)?).await,
        "push" | "issues" | "issue_comment" | "pull_request" => {
            wake_sources(state, host, event, parse_payload(body)?).await
        }
        _ => Ok(()),
    }
}

const INSTALLATION_WRITE_ATTEMPTS: usize = 3;

async fn apply_installation(
    state: &AppState,
    configured: &ConfiguredApp,
    delivery: InstallationEvent,
) -> AppResult<()> {
    let host = &configured.app.host;
    let id = delivery.installation.id;
    if delivery.action == "deleted" {
        return github_installations::remove(&state.pool, host, id).await;
    }
    for _ in 0..INSTALLATION_WRITE_ATTEMPTS {
        if record_installation_once(state, configured, id).await? {
            return Ok(());
        }
    }
    Err(anyhow::anyhow!("installation {id} keeps being changed by newer events").into())
}

/// Asks GitHub about the installation and writes the answer; false when a newer write was spared by the answer.
async fn record_installation_once(
    state: &AppState,
    configured: &ConfiguredApp,
    id: i64,
) -> AppResult<bool> {
    let host = &configured.app.host;
    let cutoff = Some(github_installations::database_now(&state.pool).await?);
    match configured
        .installation(id, chrono::Utc::now().timestamp())
        .await
    {
        Ok(found) => {
            github_installations::upsert_unless_changed_since(
                &state.pool,
                &found.into_installation(host),
                None,
                cutoff,
            )
            .await
        }
        Err(AppCallError::NotFound) => {
            github_installations::remove_unless_changed_since(&state.pool, host, id, cutoff).await
        }
        Err(error) => Err(anyhow::anyhow!(error).into()),
    }
}

#[derive(Deserialize)]
struct RepositoryEvent {
    #[serde(rename = "ref")]
    git_ref: Option<String>,
    repository: Repository,
}

#[derive(Deserialize)]
struct Repository {
    full_name: String,
    default_branch: Option<String>,
}

impl RepositoryEvent {
    fn pushes_default_branch(&self) -> bool {
        let default_ref = self
            .repository
            .default_branch
            .as_ref()
            .map(|branch| format!("refs/heads/{branch}"));
        self.git_ref == default_ref
    }
}

async fn wake_sources(
    state: &AppState,
    host: &str,
    event: &str,
    delivery: RepositoryEvent,
) -> AppResult<()> {
    if event == "push" && !delivery.pushes_default_branch() {
        return Ok(());
    }
    let sources =
        utopia_store::sources::github_sources_for_repo(&state.pool, &delivery.repository.full_name)
            .await?;
    let wakes = sources
        .iter()
        .filter(|source| wakes(event, &source.kind, &source.config, host))
        .map(|source| utopia_store::sources::enqueue_sync(&state.pool, source.id));
    futures_util::future::try_join_all(wakes).await?;
    Ok(())
}

#[cfg(test)]
#[path = "github_webhook_routes_tests.rs"]
mod tests;
