//! GitHub's webhook deliveries for a configured App: verified, deduplicated, then applied.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use serde::Deserialize;
use utopia_core::AppResult;
use utopia_store::github_installations;

use crate::github_app::GithubInstallation;
use crate::github_webhook::signature_matches;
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
            if let Err(error) = github_installations::forget_delivery(&state.pool, delivery).await {
                tracing::error!(%error, delivery, "GitHub webhook delivery could not be released");
            }
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

async fn apply(state: &AppState, host: &str, event: &str, body: &[u8]) -> AppResult<()> {
    if event != "installation" {
        return Ok(());
    }
    let InstallationEvent {
        action,
        installation,
    } = serde_json::from_slice(body).map_err(anyhow::Error::from)?;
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

#[cfg(test)]
#[path = "github_webhook_routes_tests.rs"]
mod tests;
