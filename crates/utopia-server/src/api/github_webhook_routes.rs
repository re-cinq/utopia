//! GitHub's webhook deliveries for a configured App: verified, deduplicated, then applied.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use utopia_core::AppResult;
use utopia_store::github_installations;

use crate::github_app::GithubInstallation;
use crate::github_webhook::{signature_matches, wakes};
use crate::state::AppState;

#[derive(Deserialize)]
struct InstallationEvent {
    action: String,
    installation: GithubInstallation,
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
    match github_installations::first_delivery(&state.pool, delivery).await {
        Ok(true) => {}
        Ok(false) => return StatusCode::OK,
        Err(error) => {
            tracing::error!(%error, "GitHub webhook delivery could not be recorded");
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
    }
    let event = header_text(&headers, "x-github-event").unwrap_or_default();
    match apply(&state, &app.host, event, &body).await {
        Ok(()) => StatusCode::ACCEPTED,
        Err(error) => {
            tracing::error!(%error, delivery, "GitHub webhook delivery failed to apply");
            release_delivery(&state, delivery).await;
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

async fn release_delivery(state: &AppState, delivery: &str) {
    if let Err(error) = github_installations::forget_delivery(&state.pool, delivery).await {
        tracing::error!(%error, delivery, "GitHub webhook delivery could not be released");
    }
}

fn parse_payload<T: DeserializeOwned>(body: &[u8]) -> AppResult<T> {
    Ok(serde_json::from_slice(body).map_err(anyhow::Error::from)?)
}

async fn apply(state: &AppState, host: &str, event: &str, body: &[u8]) -> AppResult<()> {
    match event {
        "installation" => apply_installation(state, host, parse_payload(body)?).await,
        "push" | "issues" | "issue_comment" | "pull_request" => {
            wake_sources(state, host, event, parse_payload(body)?).await
        }
        _ => Ok(()),
    }
}

async fn apply_installation(
    state: &AppState,
    host: &str,
    delivery: InstallationEvent,
) -> AppResult<()> {
    let InstallationEvent {
        action,
        installation,
    } = delivery;
    let id = installation.id;
    match action.as_str() {
        "created" | "new_permissions_accepted" => {
            github_installations::upsert(&state.pool, &installation.into_installation(host), None)
                .await
        }
        "deleted" => github_installations::remove(&state.pool, host, id).await,
        "suspend" => github_installations::set_suspended(&state.pool, host, id, true).await,
        "unsuspend" => github_installations::set_suspended(&state.pool, host, id, false).await,
        _ => Ok(()),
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
