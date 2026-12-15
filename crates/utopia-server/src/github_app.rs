//! GitHub App configuration: one App per host, loaded from JSON.

use jsonwebtoken::EncodingKey;
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

pub struct GithubApp {
    pub host: String,
    pub app_id: u64,
    pub slug: String,
    pub signing_key: EncodingKey,
    pub webhook_secret: String,
    pub webhook_secret_previous: Option<String>,
}

impl fmt::Debug for GithubApp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GithubApp")
            .field("host", &self.host)
            .field("app_id", &self.app_id)
            .field("slug", &self.slug)
            .field("signing_key", &self.signing_key)
            .field("webhook_secret", &"<redacted>")
            .field(
                "webhook_secret_previous",
                &self.webhook_secret_previous.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[derive(Debug, Default)]
pub struct GithubApps(HashMap<String, GithubApp>);

impl GithubApps {
    pub fn for_host(&self, host: &str) -> Option<&GithubApp> {
        self.0.get(&normalized_host(host).ok()?)
    }
}

#[derive(Deserialize)]
struct AppConfig {
    host: String,
    app_id: u64,
    slug: String,
    private_key: String,
    webhook_secret: String,
    webhook_secret_previous: Option<String>,
}

fn normalized_host(host: &str) -> anyhow::Result<String> {
    Ok(crate::github_issues::github_api(Some(host))?
        .host()
        .to_string())
}

pub fn parse_apps(json: &str) -> anyhow::Result<GithubApps> {
    let mut apps = HashMap::new();
    for config in serde_json::from_str::<Vec<AppConfig>>(json)? {
        let host = normalized_host(&config.host)?;
        anyhow::ensure!(
            !apps.contains_key(&host),
            "two github apps are configured for host {host:?}"
        );
        let signing_key =
            EncodingKey::from_rsa_pem(config.private_key.as_bytes()).map_err(|_| {
                anyhow::anyhow!(
                    "github app for host {host:?} has a private_key that is not an RSA PEM"
                )
            })?;
        anyhow::ensure!(
            !config.webhook_secret.is_empty(),
            "github app for host {host:?} has an empty webhook_secret"
        );
        apps.insert(
            host.clone(),
            GithubApp {
                host,
                app_id: config.app_id,
                slug: config.slug,
                signing_key,
                webhook_secret: config.webhook_secret,
                webhook_secret_previous: config.webhook_secret_previous,
            },
        );
    }
    Ok(GithubApps(apps))
}

pub fn app_jwt(app: &GithubApp, now: i64) -> anyhow::Result<String> {
    let claims = serde_json::json!({"iss": app.app_id, "iat": now - 60, "exp": now + 540});
    Ok(jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
        &claims,
        &app.signing_key,
    )?)
}

/// Mints short-lived installation tokens through the GitHub API at `api_base`.
pub struct TokenMinter {
    http: reqwest::Client,
    api_base: String,
    cached: Mutex<HashMap<(u64, String), Grant>>,
}

const REUSE_MARGIN_SECONDS: i64 = 300;

#[derive(Clone)]
struct Grant {
    token: String,
    expires_at: i64,
}

#[derive(Deserialize)]
struct GrantResponse {
    token: Option<String>,
    expires_at: Option<String>,
}

impl Grant {
    fn is_fresh(&self, now: i64) -> bool {
        self.expires_at - now > REUSE_MARGIN_SECONDS
    }
}

impl TryFrom<GrantResponse> for Grant {
    type Error = anyhow::Error;

    fn try_from(response: GrantResponse) -> anyhow::Result<Self> {
        let token = response
            .token
            .ok_or_else(|| anyhow::anyhow!("github answered without a token"))?;
        let raw_expiry = response
            .expires_at
            .ok_or_else(|| anyhow::anyhow!("github answered without an expires_at"))?;
        let expires_at = chrono::DateTime::parse_from_rfc3339(&raw_expiry)
            .map_err(|_| {
                anyhow::anyhow!("github answered with an unreadable expires_at {raw_expiry:?}")
            })?
            .timestamp();
        Ok(Self { token, expires_at })
    }
}

fn repo_name(repo: &str) -> anyhow::Result<&str> {
    let (_, name) = repo
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("repo {repo:?} must be owner/name"))?;
    Ok(name)
}

fn grant_request_body(repo_name: &str) -> serde_json::Value {
    serde_json::json!({
        "repositories": [repo_name],
        "permissions": {
            "contents": "read",
            "issues": "read",
            "pull_requests": "read",
            "metadata": "read"
        }
    })
}

impl TokenMinter {
    pub fn new(http: reqwest::Client, api_base: String) -> Self {
        Self {
            http,
            api_base,
            cached: Mutex::default(),
        }
    }

    pub async fn installation_token(
        &self,
        app: &GithubApp,
        installation_id: u64,
        repo: &str,
        now: i64,
    ) -> anyhow::Result<String> {
        let repo_name = repo_name(repo)?;
        let key = (installation_id, repo.to_string());
        let reusable = self.cached.lock().unwrap().get(&key).cloned();
        if let Some(grant) = reusable.filter(|grant| grant.is_fresh(now)) {
            return Ok(grant.token);
        }
        let grant = self
            .request_grant(app, installation_id, repo_name, now)
            .await?;
        self.cached.lock().unwrap().insert(key, grant.clone());
        Ok(grant.token)
    }

    async fn request_grant(
        &self,
        app: &GithubApp,
        installation_id: u64,
        repo_name: &str,
        now: i64,
    ) -> anyhow::Result<Grant> {
        let resp = self
            .http
            .post(format!(
                "{}/app/installations/{installation_id}/access_tokens",
                self.api_base
            ))
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .bearer_auth(app_jwt(app, now)?)
            .json(&grant_request_body(repo_name))
            .send()
            .await?;
        let status = resp.status();
        anyhow::ensure!(status.is_success(), {
            let body: serde_json::Value = resp.json().await.unwrap_or_default();
            let reason = body["message"].as_str().unwrap_or_default();
            format!("github refused the installation token exchange ({status}): {reason}")
        });
        resp.json::<GrantResponse>().await?.try_into()
    }
}

#[cfg(test)]
#[path = "github_app_tests.rs"]
mod tests;
