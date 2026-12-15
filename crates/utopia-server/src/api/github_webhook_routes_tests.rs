//! Deliveries are signed with a real HMAC over the exact bytes sent, and applied to a real database.
use super::*;
use crate::github_app::tests::{app, load, state_in};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use std::sync::Arc;
use utopia_store::github_installations::{self, Installation};
use uuid::Uuid;

const APP_SECRET: &str = "whsec";
const INSTALLATION_ID: i64 = 4242;

fn signature(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    let digest: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256={digest}")
}

fn installation_event(action: &str) -> Value {
    json!({
        "action": action,
        "installation": {
            "id": INSTALLATION_ID,
            "account": { "login": "acme", "type": "Organization" },
            "repository_selection": "all",
        },
    })
}

struct Fixture {
    pool: sqlx::PgPool,
    state: AppState,
    host: String,
    repo: String,
    _dir: tempfile::TempDir,
}

impl Fixture {
    /// A host made unique to this run, so leftovers of a failed run cannot affect another
    async fn new() -> anyhow::Result<Option<Self>> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let run = Uuid::now_v7().simple().to_string();
        let host = format!("hooks-{}.ghapp.test", &run[20..]);
        let pool = sqlx::PgPool::connect(&url).await?;
        utopia_store::db::migrate(&pool).await?;
        let dir = tempfile::tempdir()?;
        let mut state = state_in(pool.clone(), &dir)?;
        state.github_apps = Arc::new(load(vec![app(&host)])?);
        Ok(Some(Self {
            pool,
            state,
            host,
            repo: format!("acme/repo-{}", &run[20..]),
            _dir: dir,
        }))
    }

    async fn install(&self, suspended: bool) -> anyhow::Result<()> {
        let installation = Installation {
            host: self.host.clone(),
            installation_id: INSTALLATION_ID,
            account_login: "acme".into(),
            account_type: "Organization".into(),
            repository_selection: "all".into(),
            suspended,
        };
        Ok(github_installations::upsert(&self.pool, &installation, None).await?)
    }

    async fn stored(&self) -> anyhow::Result<Vec<Installation>> {
        Ok(github_installations::list(&self.pool, &self.host).await?)
    }

    async fn post(
        &self,
        host: &str,
        event: Option<&str>,
        delivery: Option<&str>,
        secret: &str,
        body: &Value,
    ) -> StatusCode {
        let bytes = serde_json::to_vec(body).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-hub-signature-256",
            signature(secret, &bytes).parse().unwrap(),
        );
        if let Some(event) = event {
            headers.insert("x-github-event", event.parse().unwrap());
        }
        if let Some(delivery) = delivery {
            headers.insert("x-github-delivery", delivery.parse().unwrap());
        }
        receive(
            State(self.state.clone()),
            Path(host.into()),
            headers,
            Bytes::from(bytes),
        )
        .await
    }

    /// An `installation` delivery signed with the App's secret and a fresh delivery id
    async fn installation_event(&self, action: &str) -> StatusCode {
        self.post(
            &self.host,
            Some("installation"),
            Some(&Uuid::now_v7().to_string()),
            APP_SECRET,
            &installation_event(action),
        )
        .await
    }

    /// A source of its own KB, reading this fixture's repo on `host` unless the config says otherwise
    async fn add_source(&self, kind: &str, config: Value) -> anyhow::Result<Uuid> {
        let (org, ws, kb, source) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        let org_name = format!("webhook-wake-{}", self.host);
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES('{org}','{org_name}');
             INSERT INTO workspaces(id,org_id,name) VALUES('{ws}','{org}','webhook-wake');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES('{kb}','{ws}','webhook-wake');"
        ))
        .execute(&self.pool)
        .await?;
        sqlx::query("INSERT INTO sources(id,kb_id,kind,name,config) VALUES($1,$2,$3,'fixture',$4)")
            .bind(source)
            .bind(kb)
            .bind(kind)
            .bind(config)
            .execute(&self.pool)
            .await?;
        Ok(source)
    }

    async fn reads_repo(&self, kind: &str) -> anyhow::Result<Uuid> {
        self.add_source(kind, json!({"repo": self.repo, "host": self.host}))
            .await
    }

    /// The sync jobs waiting for these sources, one entry per job
    async fn sync_jobs(&self, sources: &[Uuid]) -> anyhow::Result<Vec<Uuid>> {
        let mut queued: Vec<Uuid> = sqlx::query_scalar(
            "SELECT (payload->>'source_id')::uuid FROM jobs
              WHERE kind = 'sync_source' AND (payload->>'source_id')::uuid = ANY($1)",
        )
        .bind(sources)
        .fetch_all(&self.pool)
        .await?;
        queued.sort();
        Ok(queued)
    }

    async fn content_event(
        &self,
        event: &str,
        delivery: &str,
        repo: &str,
        extra: Value,
    ) -> StatusCode {
        let mut payload = json!({"repository": {"full_name": repo, "default_branch": "main"}});
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        self.post(
            &self.host,
            Some(event),
            Some(delivery),
            APP_SECRET,
            &payload,
        )
        .await
    }

    async fn push_to_main(&self, repo: &str) -> StatusCode {
        self.content_event(
            "push",
            &Uuid::now_v7().to_string(),
            repo,
            json!({"ref": "refs/heads/main"}),
        )
        .await
    }

    async fn cleanup(&self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM github_installations WHERE host = $1")
            .bind(&self.host)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM organizations WHERE name = $1")
            .bind(format!("webhook-wake-{}", self.host))
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[tokio::test]
async fn a_delivery_for_a_host_without_an_app_is_404() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };

    let status = fx
        .post(
            "nobody.ghapp.test",
            Some("installation"),
            Some(&Uuid::now_v7().to_string()),
            APP_SECRET,
            &installation_event("deleted"),
        )
        .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn a_delivery_without_a_valid_signature_is_401_and_changes_nothing() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };
    fx.install(false).await?;

    let status = fx
        .post(
            &fx.host,
            Some("installation"),
            Some(&Uuid::now_v7().to_string()),
            "another-secret",
            &installation_event("deleted"),
        )
        .await;

    let remaining = fx.stored().await?.len();
    fx.cleanup().await?;
    assert_eq!((status, remaining), (StatusCode::UNAUTHORIZED, 1));
    Ok(())
}

#[tokio::test]
async fn a_delivery_without_a_delivery_id_is_400() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };

    let status = fx
        .post(
            &fx.host,
            Some("installation"),
            None,
            APP_SECRET,
            &installation_event("deleted"),
        )
        .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn a_repeated_delivery_id_is_acknowledged_and_ignored() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };
    fx.install(false).await?;
    let delivery = Uuid::now_v7().to_string();
    let suspend = installation_event("suspend");
    let send = || {
        fx.post(
            &fx.host,
            Some("installation"),
            Some(&delivery),
            APP_SECRET,
            &suspend,
        )
    };

    let first = send().await;
    let suspended_after_first = fx.stored().await?[0].suspended;
    github_installations::set_suspended(&fx.pool, &fx.host, INSTALLATION_ID, false).await?;
    let second = send().await;
    let suspended_after_second = fx.stored().await?[0].suspended;

    fx.cleanup().await?;
    assert_eq!(
        (first, suspended_after_first, second, suspended_after_second),
        (StatusCode::ACCEPTED, true, StatusCode::OK, false)
    );
    Ok(())
}

#[tokio::test]
async fn an_unknown_event_type_is_acknowledged_and_ignored() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };
    fx.install(false).await?;
    let before = fx.stored().await?;

    let status = fx
        .post(
            &fx.host,
            Some("star"),
            Some(&Uuid::now_v7().to_string()),
            APP_SECRET,
            &installation_event("deleted"),
        )
        .await;

    let after = fx.stored().await?;
    fx.cleanup().await?;
    assert_eq!((status, after), (StatusCode::ACCEPTED, before));
    Ok(())
}

#[tokio::test]
async fn installation_deleted_removes_the_row() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };
    fx.install(false).await?;

    let status = fx.installation_event("deleted").await;

    let remaining = fx.stored().await?;
    assert_eq!((status, remaining), (StatusCode::ACCEPTED, vec![]));
    Ok(())
}

#[tokio::test]
async fn installation_suspend_marks_it_and_unsuspend_clears_it() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };
    fx.install(false).await?;

    fx.installation_event("suspend").await;
    let suspended = fx.stored().await?[0].suspended;
    fx.installation_event("unsuspend").await;
    let resumed = fx.stored().await?[0].suspended;

    fx.cleanup().await?;
    assert_eq!((suspended, resumed), (true, false));
    Ok(())
}

#[tokio::test]
async fn installation_created_records_it_without_an_installer() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };

    let status = fx.installation_event("created").await;

    let stored = fx.stored().await?;
    let installers: Vec<Option<Uuid>> =
        sqlx::query_scalar("SELECT installed_by FROM github_installations WHERE host = $1")
            .bind(&fx.host)
            .fetch_all(&fx.pool)
            .await?;
    fx.cleanup().await?;
    assert_eq!(
        (status, stored, installers),
        (
            StatusCode::ACCEPTED,
            vec![Installation {
                host: fx.host.clone(),
                installation_id: INSTALLATION_ID,
                account_login: "acme".into(),
                account_type: "Organization".into(),
                repository_selection: "all".into(),
                suspended: false,
            }],
            vec![None]
        )
    );
    Ok(())
}

macro_rules! fixture {
    () => {
        match Fixture::new().await? {
            Some(fixture) => fixture,
            None => return Ok(()),
        }
    };
}

#[tokio::test]
async fn a_push_to_a_non_default_branch_enqueues_nothing() -> anyhow::Result<()> {
    let fx = fixture!();
    let source = fx.reads_repo("github_repo").await?;

    let status = fx
        .content_event(
            "push",
            &Uuid::now_v7().to_string(),
            &fx.repo,
            json!({"ref": "refs/heads/feature"}),
        )
        .await;

    let jobs = fx.sync_jobs(&[source]).await?;
    fx.cleanup().await?;
    assert_eq!((status, jobs), (StatusCode::ACCEPTED, Vec::<Uuid>::new()));
    Ok(())
}

#[tokio::test]
async fn an_issues_event_does_not_wake_a_github_repo_source() -> anyhow::Result<()> {
    let fx = fixture!();
    let source = fx.reads_repo("github_repo").await?;

    fx.content_event(
        "issues",
        &Uuid::now_v7().to_string(),
        &fx.repo,
        json!({"action": "opened"}),
    )
    .await;

    let jobs = fx.sync_jobs(&[source]).await?;
    fx.cleanup().await?;
    assert_eq!(jobs, Vec::<Uuid>::new());
    Ok(())
}

#[tokio::test]
async fn a_push_does_not_wake_a_github_issues_source() -> anyhow::Result<()> {
    let fx = fixture!();
    let source = fx.reads_repo("github_issues").await?;

    fx.push_to_main(&fx.repo).await;

    let jobs = fx.sync_jobs(&[source]).await?;
    fx.cleanup().await?;
    assert_eq!(jobs, Vec::<Uuid>::new());
    Ok(())
}

#[tokio::test]
async fn a_pull_request_event_does_not_wake_a_source_that_skips_pull_requests() -> anyhow::Result<()>
{
    let fx = fixture!();
    let default_config = fx.reads_repo("github_issues").await?;
    let explicit_off = fx
        .add_source(
            "github_issues",
            json!({"repo": fx.repo, "host": fx.host, "include_pull_requests": false}),
        )
        .await?;

    fx.content_event(
        "pull_request",
        &Uuid::now_v7().to_string(),
        &fx.repo,
        json!({"action": "opened"}),
    )
    .await;

    let jobs = fx.sync_jobs(&[default_config, explicit_off]).await?;
    fx.cleanup().await?;
    assert_eq!(jobs, Vec::<Uuid>::new());
    Ok(())
}

#[tokio::test]
async fn an_event_for_a_repo_on_another_host_enqueues_nothing() -> anyhow::Result<()> {
    let fx = fixture!();
    let source = fx
        .add_source(
            "github_repo",
            json!({"repo": fx.repo, "host": "acme.ghe.com"}),
        )
        .await?;

    fx.push_to_main(&fx.repo).await;

    let jobs = fx.sync_jobs(&[source]).await?;
    fx.cleanup().await?;
    assert_eq!(jobs, Vec::<Uuid>::new());
    Ok(())
}

#[tokio::test]
async fn an_event_for_another_repo_enqueues_nothing() -> anyhow::Result<()> {
    let fx = fixture!();
    let source = fx.reads_repo("github_repo").await?;

    fx.push_to_main(&format!("{}-other", fx.repo)).await;

    let jobs = fx.sync_jobs(&[source]).await?;
    fx.cleanup().await?;
    assert_eq!(jobs, Vec::<Uuid>::new());
    Ok(())
}

#[tokio::test]
async fn an_already_queued_source_is_not_queued_twice() -> anyhow::Result<()> {
    let fx = fixture!();
    let source = fx.reads_repo("github_repo").await?;

    fx.push_to_main(&fx.repo).await;
    fx.push_to_main(&fx.repo).await;

    let jobs = fx.sync_jobs(&[source]).await?;
    fx.cleanup().await?;
    assert_eq!(jobs, vec![source]);
    Ok(())
}

#[tokio::test]
async fn a_repeated_delivery_does_not_wake_anything_twice() -> anyhow::Result<()> {
    let fx = fixture!();
    let source = fx.reads_repo("github_repo").await?;
    let delivery = Uuid::now_v7().to_string();

    let first = fx
        .content_event(
            "push",
            &delivery,
            &fx.repo,
            json!({"ref": "refs/heads/main"}),
        )
        .await;
    sqlx::query("UPDATE sources SET last_sync_status = 'ok' WHERE id = $1")
        .bind(source)
        .execute(&fx.pool)
        .await?;
    let second = fx
        .content_event(
            "push",
            &delivery,
            &fx.repo,
            json!({"ref": "refs/heads/main"}),
        )
        .await;

    let jobs = fx.sync_jobs(&[source]).await?;
    fx.cleanup().await?;
    assert_eq!(
        (first, second, jobs),
        (StatusCode::ACCEPTED, StatusCode::OK, vec![source])
    );
    Ok(())
}

#[tokio::test]
async fn a_push_wakes_exactly_the_matching_sources() -> anyhow::Result<()> {
    let fx = fixture!();
    let mut matching = vec![
        fx.reads_repo("github_repo").await?,
        fx.reads_repo("github_repo").await?,
    ];
    matching.sort();
    let issues = fx.reads_repo("github_issues").await?;
    let other_repo = fx
        .add_source(
            "github_repo",
            json!({"repo": format!("{}-other", fx.repo), "host": fx.host}),
        )
        .await?;

    let status = fx.push_to_main(&fx.repo).await;

    let jobs = fx
        .sync_jobs(&[matching[0], matching[1], issues, other_repo])
        .await?;
    fx.cleanup().await?;
    assert_eq!((status, jobs), (StatusCode::ACCEPTED, matching));
    Ok(())
}

#[tokio::test]
async fn an_issue_comment_wakes_the_issues_source() -> anyhow::Result<()> {
    let fx = fixture!();
    let source = fx.reads_repo("github_issues").await?;

    fx.content_event(
        "issue_comment",
        &Uuid::now_v7().to_string(),
        &fx.repo,
        json!({"action": "created"}),
    )
    .await;

    let jobs = fx.sync_jobs(&[source]).await?;
    fx.cleanup().await?;
    assert_eq!(jobs, vec![source]);
    Ok(())
}

#[tokio::test]
async fn a_pull_request_wakes_a_source_that_reads_pull_requests() -> anyhow::Result<()> {
    let fx = fixture!();
    let source = fx
        .add_source(
            "github_issues",
            json!({"repo": fx.repo, "host": fx.host, "include_pull_requests": true}),
        )
        .await?;

    fx.content_event(
        "pull_request",
        &Uuid::now_v7().to_string(),
        &fx.repo,
        json!({"action": "opened"}),
    )
    .await;

    let jobs = fx.sync_jobs(&[source]).await?;
    fx.cleanup().await?;
    assert_eq!(jobs, vec![source]);
    Ok(())
}

#[tokio::test]
async fn a_repo_named_in_other_case_still_wakes_its_source() -> anyhow::Result<()> {
    let fx = fixture!();
    let source = fx
        .add_source(
            "github_repo",
            json!({"repo": fx.repo.replace("acme/", "Acme/").to_uppercase(), "host": fx.host}),
        )
        .await?;

    fx.push_to_main(&fx.repo).await;

    let jobs = fx.sync_jobs(&[source]).await?;
    fx.cleanup().await?;
    assert_eq!(jobs, vec![source]);
    Ok(())
}

#[tokio::test]
async fn a_push_without_a_default_branch_enqueues_nothing_and_is_acknowledged() -> anyhow::Result<()>
{
    let fx = fixture!();
    let source = fx.reads_repo("github_repo").await?;
    let payload = json!({"ref": "refs/heads/main", "repository": {"full_name": fx.repo}});

    let status = fx
        .post(
            &fx.host,
            Some("push"),
            Some(&Uuid::now_v7().to_string()),
            APP_SECRET,
            &payload,
        )
        .await;

    let jobs = fx.sync_jobs(&[source]).await?;
    fx.cleanup().await?;
    assert_eq!((status, jobs), (StatusCode::ACCEPTED, Vec::<Uuid>::new()));
    Ok(())
}
