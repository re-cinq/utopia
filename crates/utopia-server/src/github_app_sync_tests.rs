//! A GitHub source without its own auth_header reads through the deployment's GitHub App installation
//! for its repo owner on its host.
use super::{sync_github_issues_with_client, sync_github_repo_with_client};
use crate::github_app::tests::{app, load_served_by};
use serde_json::{json, Value};
use std::sync::Arc;
use utopia_core::models::Source;
use utopia_store::github_installations::{upsert, Installation};
use uuid::Uuid;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

struct Fixture {
    state: crate::state::AppState,
    source: Source,
    org: Uuid,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new(url: &str, kind: &str, config: Value) -> anyhow::Result<Self> {
        let pool = sqlx::PgPool::connect(url).await?;
        let (org, ws, kb, sid) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES('{org}','github-app-sync-test');
             INSERT INTO workspaces(id,org_id,name) VALUES('{ws}','{org}','github-app-sync-test');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES('{kb}','{ws}','github-app-sync-test');"
        ))
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO sources(id,kb_id,kind,name,config) VALUES($1,$2,$3,'fixture',$4)")
            .bind(sid)
            .bind(kb)
            .bind(kind)
            .bind(config)
            .execute(&pool)
            .await?;
        let source = utopia_store::sources::get(&pool, sid).await?;
        let dir = tempfile::tempdir()?;
        let cfg = utopia_core::config::AppConfig {
            data_dir: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };
        let search = Arc::new(utopia_search::SearchIndex::open(
            &dir.path().join("search"),
        )?);
        let state = crate::state::AppState::new(pool, &cfg, search, "test-only".into());
        Ok(Self {
            state,
            source,
            org,
            _dir: dir,
        })
    }

    async fn cleanup(self, owner: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM github_installations WHERE lower(account_login)=lower($1)")
            .bind(owner)
            .execute(&self.state.pool)
            .await?;
        sqlx::query("DELETE FROM knowledge_bases WHERE id=$1")
            .bind(self.source.kb_id)
            .execute(&self.state.pool)
            .await?;
        sqlx::query("DELETE FROM organizations WHERE id=$1")
            .bind(self.org)
            .execute(&self.state.pool)
            .await?;
        Ok(())
    }
}

const LIVE_TOKEN: &str = "ghs_live";
const PASTED_HEADER: &str = "Bearer ghp_pasted";

struct Outcome {
    owner: String,
    synced: Result<(), String>,
    requests: Vec<Request>,
}

impl Outcome {
    /// Authorization header of each issues call, in order.
    fn issue_authorizations(&self) -> Vec<Option<String>> {
        self.requests
            .iter()
            .filter(|request| request.method.as_str() == "GET")
            .map(|request| {
                request
                    .headers
                    .get("authorization")
                    .map(|value| value.to_str().unwrap().to_string())
            })
            .collect()
    }

    fn token_requests(&self) -> usize {
        self.requests
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .count()
    }
}

/// Syncs a source of `kind` of a fresh owner, with GitHub (issues and token endpoint) played by one MockServer.
/// `installed_on` lists the hosts where the owner has an installation, with whether it is suspended.
async fn sync_source(
    kind: &str,
    apps_on: &[&str],
    installed_on: &[(&str, bool)],
    auth_header: Option<&str>,
) -> anyhow::Result<Outcome> {
    let url = utopia_store::test_db::url().expect("test database");
    let owner = format!("acme-{}", &Uuid::now_v7().simple().to_string()[20..]);
    let mut config = json!({"repo": format!("{owner}/widgets")});
    if let Some(header) = auth_header {
        config["auth_header"] = json!(header);
    }
    let mut fixture = Fixture::new(&url, kind, config).await?;
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(|request: &Request| {
            if request.method.as_str() == "POST" {
                ResponseTemplate::new(201).set_body_json(
                    json!({"token": LIVE_TOKEN, "expires_at": "2099-01-01T00:00:00Z"}),
                )
            } else {
                let listing = if request.url.path().ends_with("/git/trees/HEAD") {
                    json!({"tree": []})
                } else {
                    json!([])
                };
                ResponseTemplate::new(200).set_body_json(listing)
            }
        })
        .mount(&server)
        .await;
    let http = reqwest::Client::builder().no_proxy().build()?;
    fixture.state.github_apps = Arc::new(load_served_by(
        apps_on.iter().map(|host| app(host)).collect(),
        &server.uri(),
    )?);
    for (host, suspended) in installed_on {
        upsert(
            &fixture.state.pool,
            &Installation {
                host: host.to_string(),
                installation_id: Uuid::now_v7().as_u128() as i64 & i64::MAX,
                account_login: owner.clone(),
                account_type: "Organization".into(),
                repository_selection: "all".into(),
                suspended: *suspended,
            },
            None,
        )
        .await?;
    }
    let synced = if kind == "github_repo" {
        sync_github_repo_with_client(&fixture.state, &fixture.source, &http, &server.uri()).await
    } else {
        sync_github_issues_with_client(&fixture.state, &fixture.source, None, &http, &server.uri())
            .await
    };
    let requests = server.received_requests().await.unwrap_or_default();
    fixture.cleanup(&owner).await?;
    Ok(Outcome {
        owner,
        synced: synced.map(|_| ()).map_err(|error| error.to_string()),
        requests,
    })
}

#[tokio::test]
async fn a_suspended_installation_fails_the_sync_with_a_sentence_and_no_request_to_github(
) -> anyhow::Result<()> {
    if utopia_store::test_db::url().is_none() {
        return Ok(());
    }
    let outcome = sync_source(
        "github_issues",
        &["github.com"],
        &[("github.com", true)],
        None,
    )
    .await?;
    assert_eq!(
        (outcome.synced.clone(), outcome.requests.len()),
        (
            Err(format!(
                "GitHub App installation for {} is suspended",
                outcome.owner
            )),
            0
        )
    );
    Ok(())
}

#[tokio::test]
async fn a_repo_whose_owner_has_no_installation_reads_unauthenticated() -> anyhow::Result<()> {
    if utopia_store::test_db::url().is_none() {
        return Ok(());
    }
    let outcome = sync_source("github_issues", &["github.com"], &[], None).await?;
    assert_eq!(
        (
            outcome.synced.clone(),
            outcome.issue_authorizations().iter().all(Option::is_none),
            outcome.token_requests()
        ),
        (Ok(()), true, 0)
    );
    Ok(())
}

#[tokio::test]
async fn an_installation_on_another_host_is_never_used() -> anyhow::Result<()> {
    if utopia_store::test_db::url().is_none() {
        return Ok(());
    }
    let outcome = sync_source(
        "github_issues",
        &["github.com", "acme.ghe.com"],
        &[("acme.ghe.com", false)],
        None,
    )
    .await?;
    assert_eq!(
        (
            outcome.synced.clone(),
            outcome.issue_authorizations().iter().all(Option::is_none),
            outcome.token_requests()
        ),
        (Ok(()), true, 0)
    );
    Ok(())
}

#[tokio::test]
async fn an_explicit_auth_header_wins_over_the_app() -> anyhow::Result<()> {
    if utopia_store::test_db::url().is_none() {
        return Ok(());
    }
    let outcome = sync_source(
        "github_issues",
        &["github.com"],
        &[("github.com", false)],
        Some(PASTED_HEADER),
    )
    .await?;
    assert_eq!(
        (
            outcome.synced.clone(),
            outcome
                .issue_authorizations()
                .into_iter()
                .flatten()
                .collect::<Vec<_>>(),
            outcome.token_requests()
        ),
        (Ok(()), vec![PASTED_HEADER.to_string()], 0)
    );
    Ok(())
}

#[tokio::test]
async fn a_source_without_a_pat_reads_through_the_installation() -> anyhow::Result<()> {
    if utopia_store::test_db::url().is_none() {
        return Ok(());
    }
    let outcome = sync_source(
        "github_issues",
        &["github.com"],
        &[("github.com", false)],
        None,
    )
    .await?;
    assert_eq!(
        (
            outcome.synced.clone(),
            outcome
                .issue_authorizations()
                .into_iter()
                .flatten()
                .collect::<Vec<_>>(),
        ),
        (Ok(()), vec![format!("Bearer {LIVE_TOKEN}")])
    );
    Ok(())
}

#[tokio::test]
async fn a_suspended_installation_also_stops_a_repo_source() -> anyhow::Result<()> {
    if utopia_store::test_db::url().is_none() {
        return Ok(());
    }
    let outcome = sync_source(
        "github_repo",
        &["github.com"],
        &[("github.com", true)],
        None,
    )
    .await?;
    assert_eq!(
        (outcome.synced.clone(), outcome.requests.len()),
        (
            Err(format!(
                "GitHub App installation for {} is suspended",
                outcome.owner
            )),
            0
        )
    );
    Ok(())
}

#[tokio::test]
async fn a_repo_source_without_a_pat_reads_its_tree_through_the_installation() -> anyhow::Result<()>
{
    if utopia_store::test_db::url().is_none() {
        return Ok(());
    }
    let outcome = sync_source(
        "github_repo",
        &["github.com"],
        &[("github.com", false)],
        None,
    )
    .await?;
    assert_eq!(
        (
            outcome.synced.clone(),
            outcome
                .issue_authorizations()
                .into_iter()
                .flatten()
                .collect::<Vec<_>>(),
        ),
        (Ok(()), vec![format!("Bearer {LIVE_TOKEN}")])
    );
    Ok(())
}
