//! GitHub App configuration: one App per host, loaded from JSON.

use crate::github_issues::GithubApi;
use jsonwebtoken::EncodingKey;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Mutex;
use utopia_store::github_installations::Installation;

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
pub struct GithubApps(BTreeMap<String, ConfiguredApp>);

impl GithubApps {
    pub fn iter(&self) -> impl Iterator<Item = &ConfiguredApp> {
        self.0.values()
    }

    pub fn for_host(&self, host: &str) -> Option<&ConfiguredApp> {
        self.0
            .get(&crate::github_issues::normalized_host(Some(host)).ok()?)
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

/// Reads the Apps named by `UTOPIA_GITHUB_APPS_FILE`; no path means no Apps.
pub fn apps_from_file(path: Option<&str>) -> anyhow::Result<GithubApps> {
    let Some(path) = path else {
        return Ok(GithubApps::default());
    };
    let json = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("UTOPIA_GITHUB_APPS_FILE {path}: {e}"))?;
    parse_apps(&json).map_err(|e| anyhow::anyhow!("UTOPIA_GITHUB_APPS_FILE {path}: {e}"))
}

pub fn parse_apps(json: &str) -> anyhow::Result<GithubApps> {
    parse_apps_through(json, |host| crate::github_issues::github_api(Some(host)))
}

/// `api_of` names the API each App's tokens are minted from; production passes `github_api`.
pub(crate) fn parse_apps_through(
    json: &str,
    api_of: impl Fn(&str) -> anyhow::Result<GithubApi>,
) -> anyhow::Result<GithubApps> {
    let mut apps = BTreeMap::new();
    let configs = serde_json::from_str::<Vec<AppConfig>>(json).map_err(|err| {
        if err.classify() != serde_json::error::Category::Data {
            return anyhow::anyhow!(err);
        }
        anyhow::anyhow!(
            "the apps file is not a list of Apps (data error at line {}, column {})",
            err.line(),
            err.column()
        )
    })?;
    for config in configs {
        let api = api_of(&config.host)?;
        let host = api.host().to_string();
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
        let app = GithubApp {
            host: host.clone(),
            app_id: config.app_id,
            slug: config.slug,
            signing_key,
            webhook_secret: config.webhook_secret,
            webhook_secret_previous: config.webhook_secret_previous,
        };
        apps.insert(host, ConfiguredApp::new(app, api));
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

/// An App with the cache of installation tokens it mints from its own host's API.
pub struct ConfiguredApp {
    pub app: GithubApp,
    pub(crate) api: GithubApi,
    cached: Mutex<HashMap<(u64, String), Grant>>,
}

impl fmt::Debug for ConfiguredApp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfiguredApp")
            .field("app", &self.app)
            .field("api_base", &self.api.base)
            .finish_non_exhaustive()
    }
}

/// GitHub's own description of an installation of an App.
#[derive(Deserialize)]
pub struct GithubInstallation {
    pub id: i64,
    pub account: GithubAccount,
    pub repository_selection: String,
    pub suspended_at: Option<String>,
}

impl GithubInstallation {
    pub fn into_installation(self, host: &str) -> Installation {
        Installation {
            host: host.to_string(),
            installation_id: self.id,
            account_login: self.account.login,
            account_type: self.account.kind,
            repository_selection: self.repository_selection,
            suspended: self.suspended_at.is_some(),
        }
    }
}

#[derive(Deserialize)]
pub struct GithubAccount {
    pub login: String,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, PartialEq)]
pub enum AppCallError {
    NotFound,
    Other(String),
}

impl fmt::Display for AppCallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("github answered 404 Not Found"),
            Self::Other(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for AppCallError {}

impl From<reqwest::Error> for AppCallError {
    fn from(error: reqwest::Error) -> Self {
        Self::Other(error.to_string())
    }
}

impl From<anyhow::Error> for AppCallError {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error.to_string())
    }
}

/// A sync reads with one token for its whole run, so a cached token is handed out only while 45 of its 60 minutes remain.
const MIN_REMAINING_LIFETIME_SECONDS: i64 = 45 * 60;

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
        self.expires_at - now > MIN_REMAINING_LIFETIME_SECONDS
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

async fn app_client(api: &crate::github_issues::GithubApi) -> anyhow::Result<reqwest::Client> {
    Ok(crate::http_fetch::client_without_redirects(
        &reqwest::Url::parse(&api.base)?,
        api.reach,
        crate::http_fetch::Limits::default(),
    )
    .await?)
}

fn next_page(
    headers: &reqwest::header::HeaderMap,
    api_base: &str,
) -> Result<Option<String>, AppCallError> {
    let mut links = Vec::new();
    for value in headers.get_all(reqwest::header::LINK) {
        let text = value
            .to_str()
            .map_err(|_| AppCallError::Other("github sent an unreadable Link header".into()))?;
        links.extend(text.split(','));
    }
    let target = links.into_iter().find_map(next_target);
    let Some(target) = target else {
        return Ok(None);
    };
    let url = reqwest::Url::parse(&target).map_err(|_| {
        AppCallError::Other(format!("github sent an unreadable next page {target:?}"))
    })?;
    let base = reqwest::Url::parse(api_base)
        .map_err(|_| AppCallError::Other(format!("the App api base {api_base:?} is unreadable")))?;
    if url.origin() != base.origin() {
        return Err(AppCallError::Other(format!(
            "github pointed the next page at {}, which is not the App api origin {}",
            url.origin().ascii_serialization(),
            base.origin().ascii_serialization()
        )));
    }
    Ok(Some(target))
}

fn next_target(part: &str) -> Option<String> {
    let (target, params) = part.split_once(';')?;
    let is_next = params.split(';').any(|param| {
        param
            .trim()
            .split_once('=')
            .filter(|(name, _)| name.trim().eq_ignore_ascii_case("rel"))
            .is_some_and(|(_, relations)| {
                relations
                    .trim()
                    .trim_matches('"')
                    .split_whitespace()
                    .any(|relation| relation.eq_ignore_ascii_case("next"))
            })
    });
    is_next.then(|| {
        target
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .to_string()
    })
}

pub fn split_repo(repo: &str) -> anyhow::Result<(&str, &str)> {
    repo.split_once('/')
        .ok_or_else(|| anyhow::anyhow!("repo {repo:?} must be owner/name"))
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

impl ConfiguredApp {
    fn new(app: GithubApp, api: GithubApi) -> Self {
        Self {
            app,
            api,
            cached: Mutex::default(),
        }
    }

    pub async fn installation_token(
        &self,
        installation_id: u64,
        repo: &str,
        now: i64,
    ) -> anyhow::Result<String> {
        let (_, repo_name) = split_repo(repo)?;
        let key = (installation_id, repo.to_string());
        let reusable = self.cached.lock().unwrap().get(&key).cloned();
        if let Some(grant) = reusable.filter(|grant| grant.is_fresh(now)) {
            return Ok(grant.token);
        }
        let grant = self.request_grant(installation_id, repo_name, now).await?;
        self.cached.lock().unwrap().insert(key, grant.clone());
        Ok(grant.token)
    }

    pub fn install_url(&self) -> String {
        format!(
            "https://{}/apps/{}/installations/new",
            self.app.host, self.app.slug
        )
    }

    pub async fn installation(
        &self,
        installation_id: i64,
        now: i64,
    ) -> Result<GithubInstallation, AppCallError> {
        let url = format!("{}/app/installations/{installation_id}", self.api.base);
        Ok(self.get_as_app(&url, now).await?.json().await?)
    }

    /// Every installation of the App, or an error: never a partial list.
    pub async fn installations(&self, now: i64) -> Result<Vec<GithubInstallation>, AppCallError> {
        let mut found = Vec::new();
        let mut next = Some(format!("{}/app/installations?per_page=100", self.api.base));
        while let Some(url) = next {
            let resp = self.get_as_app(&url, now).await?;
            next = next_page(resp.headers(), &self.api.base)?;
            found.extend(resp.json::<Vec<GithubInstallation>>().await?);
        }
        Ok(found)
    }

    async fn get_as_app(&self, url: &str, now: i64) -> Result<reqwest::Response, AppCallError> {
        let http = app_client(&self.api).await?;
        let resp = http
            .get(url)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .bearer_auth(app_jwt(&self.app, now)?)
            .send()
            .await?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(AppCallError::NotFound);
        }
        if !status.is_success() {
            let body: serde_json::Value = resp.json().await.unwrap_or_default();
            let reason = body["message"].as_str().unwrap_or_default();
            return Err(AppCallError::Other(format!(
                "github answered {status}: {reason}"
            )));
        }
        Ok(resp)
    }

    async fn request_grant(
        &self,
        installation_id: u64,
        repo_name: &str,
        now: i64,
    ) -> anyhow::Result<Grant> {
        let http = app_client(&self.api).await?;
        let resp = http
            .post(format!(
                "{}/app/installations/{installation_id}/access_tokens",
                self.api.base
            ))
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .bearer_auth(app_jwt(&self.app, now)?)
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
pub(crate) mod tests;
