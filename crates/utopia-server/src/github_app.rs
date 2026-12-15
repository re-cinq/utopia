//! GitHub App configuration: one App per host, loaded from JSON.

use jsonwebtoken::EncodingKey;
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;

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

#[cfg(test)]
#[path = "github_app_tests.rs"]
mod tests;
