//! The install callback of the GitHub App: GitHub's Setup URL sends an admin back here after installing the App on an account.

use axum::extract::{Path, Query, State};
use axum::response::Html;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use utopia_core::models::User;
use utopia_core::AppError;
use utopia_store::github_installations::{self, Installation};

use super::admin_routes::require_admin;
use super::google_drive_routes::page;
use crate::auth::AuthUser;
use crate::error::{ApiErr, ApiResult};
use crate::github_app::AppCallError;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct Callback {
    pub installation_id: Option<String>,
}

pub async fn callback(
    State(state): State<AppState>,
    user: Result<AuthUser, ApiErr>,
    Path(host): Path<String>,
    Query(query): Query<Callback>,
) -> Html<String> {
    match finish(&state, user.ok().map(|AuthUser(u)| u), &host, query).await {
        Ok(_) => page(
            "GitHub App installed",
            "You can close this window; the installation is now listed in Utopia.",
        ),
        Err((code, reason)) => {
            tracing::warn!(code, reason = %reason, "GitHub App installation refused");
            page(
                "The GitHub App was not installed",
                match code {
                    "session" | "forbidden" => "This window is not signed in to Utopia as an admin. Sign in as an admin and install the app again.",
                    "no_app" => "This deployment has no GitHub App configured for that host.",
                    "bad_id" => "GitHub did not send a usable installation. Close this window and install the app again.",
                    "unknown_installation" => "GitHub does not know this installation for the app configured here. Close this window and install the app again.",
                    "store" => "Utopia could not remember the installation. Close this window and try again.",
                    _ => "GitHub could not be reached or refused the request. Close this window and try again.",
                },
            )
        }
    }
}

pub async fn status(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> ApiResult<Json<Value>> {
    require_admin(&user)?;
    let hosts =
        futures_util::future::try_join_all(state.github_apps.iter().map(|configured| async {
            let host = &configured.app.host;
            let installations = github_installations::list(&state.pool, host).await?;
            Ok::<_, AppError>(json!({
                "host": host,
                "install_url": configured.install_url(),
                "installations": installations.iter().map(|found| json!({
                    "installation_id": found.installation_id,
                    "account_login": found.account_login,
                    "account_type": found.account_type,
                    "repository_selection": found.repository_selection,
                    "suspended": found.suspended,
                })).collect::<Vec<_>>(),
            }))
        }))
        .await?;
    Ok(Json(Value::Array(hosts)))
}

pub(super) async fn finish(
    state: &AppState,
    user: Option<User>,
    host: &str,
    query: Callback,
) -> Result<Installation, (&'static str, String)> {
    let user = user.ok_or((
        "session",
        "callback without a signed-in session".to_string(),
    ))?;
    if !user.is_admin {
        return Err(("forbidden", "only an admin can install the app".into()));
    }
    let app = state
        .github_apps
        .for_host(host)
        .ok_or(("no_app", format!("no GitHub App configured for {host}")))?;
    let installation_id = query.installation_id.unwrap_or_default();
    if installation_id.is_empty() || !installation_id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(("bad_id", "installation_id is not a number".into()));
    }
    let installation_id: i64 = installation_id
        .parse()
        .map_err(|_| ("bad_id", "installation_id is out of range".to_string()))?;
    let found = app
        .installation(installation_id, chrono::Utc::now().timestamp())
        .await
        .map_err(|error| match error {
            AppCallError::NotFound => (
                "unknown_installation",
                format!("github does not know installation {installation_id} for this app"),
            ),
            AppCallError::Other(reason) => ("github", reason),
        })?;
    let installation = Installation {
        host: app.app.host.clone(),
        installation_id,
        account_login: found.account.login,
        account_type: found.account.kind,
        repository_selection: found.repository_selection,
        suspended: found.suspended_at.is_some(),
    };
    github_installations::upsert(&state.pool, &installation, Some(user.id))
        .await
        .map_err(|e| ("store", e.to_string()))?;
    Ok(installation)
}

#[cfg(test)]
#[path = "github_app_routes_tests.rs"]
mod tests;
