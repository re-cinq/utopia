//! Deliveries are signed with a real HMAC over the exact bytes sent, and applied to a real database.
use super::*;
use crate::github_app::tests::{app, load_served_by, state_in};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;
use utopia_store::github_installations::{self, Installation};
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

fn github_installation(id: i64, suspended: bool) -> Value {
    json!({
        "id": id,
        "account": { "login": "acme", "type": "Organization" },
        "repository_selection": "all",
        "suspended_at": suspended.then_some("2026-12-01T00:00:00Z"),
    })
}

fn installation_event(action: &str) -> Value {
    json!({
        "action": action,
        "installation": github_installation(INSTALLATION_ID, false),
    })
}

struct Fixture {
    pool: sqlx::PgPool,
    state: AppState,
    host: String,
    repo: String,
    github: MockServer,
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
        let github = MockServer::start().await;
        state.github_apps = Arc::new(load_served_by(vec![app(&host)], &github.uri())?);
        Ok(Some(Self {
            pool,
            state,
            host,
            repo: format!("acme/repo-{}", &run[20..]),
            github,
            _dir: dir,
        }))
    }

    async fn github_answers(&self, id: i64, status: u16, body: Value) {
        Mock::given(method("GET"))
            .and(path(format!("/app/installations/{id}")))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .up_to_n_times(1)
            .mount(&self.github)
            .await;
    }

    async fn github_answers_slowly(&self, id: i64, delay: Duration) {
        Mock::given(method("GET"))
            .and(path(format!("/app/installations/{id}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(github_installation(id, false))
                    .set_delay(delay),
            )
            .mount(&self.github)
            .await;
    }

    async fn is_remembered(&self, delivery: &str) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM github_webhook_deliveries WHERE delivery_id = $1)",
        )
        .bind(delivery)
        .fetch_one(&self.pool)
        .await?)
    }

    async fn github_has(&self, id: i64, suspended: bool) {
        self.github_answers(id, 200, github_installation(id, suspended))
            .await;
    }

    fn acme_installation(&self, id: i64, suspended: bool) -> Installation {
        Installation {
            host: self.host.clone(),
            installation_id: id,
            account_login: "acme".into(),
            account_type: "Organization".into(),
            repository_selection: "all".into(),
            suspended,
        }
    }

    async fn install(&self, suspended: bool) -> anyhow::Result<()> {
        self.install_as(INSTALLATION_ID, suspended).await
    }

    async fn install_as(&self, id: i64, suspended: bool) -> anyhow::Result<()> {
        let installation = self.acme_installation(id, suspended);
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
        self.installation_delivery(action, INSTALLATION_ID, &Uuid::now_v7().to_string())
            .await
    }

    async fn installation_delivery(&self, action: &str, id: i64, delivery: &str) -> StatusCode {
        let body = json!({"action": action, "installation": github_installation(id, false)});
        self.post(
            &self.host,
            Some("installation"),
            Some(delivery),
            APP_SECRET,
            &body,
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

    async fn post_through_router(&self, event: &str, body: Vec<u8>) -> anyhow::Result<StatusCode> {
        let request = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/v1/webhooks/github/{}", self.host))
            .header("x-hub-signature-256", signature(APP_SECRET, &body))
            .header("x-github-event", event)
            .header("x-github-delivery", Uuid::now_v7().to_string())
            .body(axum::body::Body::from(body))?;
        let response = crate::api::router(self.state.clone(), &Default::default())
            .oneshot(request)
            .await?;
        Ok(response.status())
    }

    async fn sync_status(&self, source: Uuid) -> anyhow::Result<String> {
        Ok(
            sqlx::query_scalar("SELECT last_sync_status FROM sources WHERE id = $1")
                .bind(source)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    async fn installation_answer_for(
        &self,
        event: &str,
        login: &str,
        selection: &str,
    ) -> anyhow::Result<(StatusCode, Vec<Installation>)> {
        let current = json!({
            "id": INSTALLATION_ID,
            "account": { "login": login, "type": "Organization" },
            "repository_selection": selection,
            "suspended_at": null,
        });
        self.github_answers(INSTALLATION_ID, 200, current.clone())
            .await;
        let body = json!({"action": "changed", "installation": current});
        let status = self
            .post(
                &self.host,
                Some(event),
                Some(&Uuid::now_v7().to_string()),
                APP_SECRET,
                &body,
            )
            .await;
        Ok((status, self.stored().await?))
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
    fx.github_has(INSTALLATION_ID, true).await;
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
    fx.install(false).await?;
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

    fx.github_has(INSTALLATION_ID, true).await;
    fx.installation_event("suspend").await;
    let suspended = fx.stored().await?[0].suspended;
    fx.github_has(INSTALLATION_ID, false).await;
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
    fx.github_has(INSTALLATION_ID, false).await;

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
            vec![fx.acme_installation(INSTALLATION_ID, false)],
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

#[tokio::test]
async fn a_delayed_created_event_for_an_installation_github_no_longer_has_keeps_the_current_one(
) -> anyhow::Result<()> {
    let fx = fixture!();
    fx.install_as(2, false).await?;
    fx.github_answers(1, 404, json!({"message": "Not Found"}))
        .await;

    let status = fx
        .installation_delivery("created", 1, &Uuid::now_v7().to_string())
        .await;

    let stored = fx.stored().await?;
    fx.cleanup().await?;
    assert_eq!(
        (status, stored),
        (StatusCode::ACCEPTED, vec![fx.acme_installation(2, false)])
    );
    Ok(())
}

#[tokio::test]
async fn a_delayed_unsuspend_event_keeps_the_suspension_github_reports_now() -> anyhow::Result<()> {
    let fx = fixture!();
    fx.install(true).await?;
    fx.github_has(INSTALLATION_ID, true).await;

    let status = fx.installation_event("unsuspend").await;

    let suspended = fx.stored().await?[0].suspended;
    fx.cleanup().await?;
    assert_eq!((status, suspended), (StatusCode::ACCEPTED, true));
    Ok(())
}

#[tokio::test]
async fn a_github_outage_while_checking_an_installation_event_answers_500_and_records_nothing(
) -> anyhow::Result<()> {
    let fx = fixture!();
    let delivery = Uuid::now_v7().to_string();
    fx.github_answers(INSTALLATION_ID, 500, json!({"message": "down"}))
        .await;

    let during_outage = fx
        .installation_delivery("created", INSTALLATION_ID, &delivery)
        .await;
    let stored_during_outage = fx.stored().await?;
    fx.github_has(INSTALLATION_ID, false).await;
    let redelivered = fx
        .installation_delivery("created", INSTALLATION_ID, &delivery)
        .await;
    let stored_after = fx.stored().await?.len();

    fx.cleanup().await?;
    assert_eq!(
        (
            during_outage,
            stored_during_outage,
            redelivered,
            stored_after
        ),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            vec![],
            StatusCode::ACCEPTED,
            1
        )
    );
    Ok(())
}

#[tokio::test]
async fn a_delivery_is_not_remembered_while_it_is_still_being_applied() -> anyhow::Result<()> {
    let fx = fixture!();
    fx.github_answers_slowly(INSTALLATION_ID, Duration::from_millis(300))
        .await;
    let delivery = Uuid::now_v7().to_string();

    let (status, remembered_midway) = tokio::join!(
        fx.installation_delivery("created", INSTALLATION_ID, &delivery),
        async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            fx.is_remembered(&delivery).await
        }
    );

    let remembered_after = fx.is_remembered(&delivery).await?;
    fx.cleanup().await?;
    assert_eq!(
        (status, remembered_midway?, remembered_after),
        (StatusCode::ACCEPTED, false, true)
    );
    Ok(())
}

#[tokio::test]
async fn a_redelivery_while_the_first_attempt_is_still_applying_is_applied_too(
) -> anyhow::Result<()> {
    let fx = fixture!();
    fx.github_answers_slowly(INSTALLATION_ID, Duration::from_millis(300))
        .await;
    let delivery = Uuid::now_v7().to_string();

    let (first, second) = tokio::join!(
        fx.installation_delivery("created", INSTALLATION_ID, &delivery),
        async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            fx.installation_delivery("created", INSTALLATION_ID, &delivery)
                .await
        }
    );

    let stored = fx.stored().await?;
    fx.cleanup().await?;
    assert_eq!(
        (first, second, stored),
        (
            StatusCode::ACCEPTED,
            StatusCode::ACCEPTED,
            vec![fx.acme_installation(INSTALLATION_ID, false)]
        )
    );
    Ok(())
}

#[tokio::test]
async fn an_older_github_answer_arriving_after_a_newer_one_does_not_undo_it() -> anyhow::Result<()>
{
    let fx = fixture!();
    fx.install(false).await?;
    let installation_path = format!("/app/installations/{INSTALLATION_ID}");
    Mock::given(method("GET"))
        .and(path(installation_path.clone()))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(github_installation(INSTALLATION_ID, false))
                .set_delay(Duration::from_millis(400)),
        )
        .up_to_n_times(1)
        .mount(&fx.github)
        .await;
    Mock::given(method("GET"))
        .and(path(installation_path))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(github_installation(INSTALLATION_ID, true)),
        )
        .mount(&fx.github)
        .await;

    let (older_delivery, newer_delivery) = (Uuid::now_v7().to_string(), Uuid::now_v7().to_string());

    let (older, newer) = tokio::join!(
        fx.installation_delivery("unsuspend", INSTALLATION_ID, &older_delivery),
        async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            fx.installation_delivery("suspend", INSTALLATION_ID, &newer_delivery)
                .await
        }
    );

    let stored = fx.stored().await?;
    fx.cleanup().await?;
    assert_eq!(
        (older, newer, stored),
        (
            StatusCode::ACCEPTED,
            StatusCode::ACCEPTED,
            vec![fx.acme_installation(INSTALLATION_ID, true)]
        )
    );
    Ok(())
}

#[tokio::test]
async fn a_newer_github_answer_skipped_by_an_older_write_is_asked_again_and_recorded(
) -> anyhow::Result<()> {
    let fx = fixture!();
    fx.install(false).await?;
    let installation_path = format!("/app/installations/{INSTALLATION_ID}");
    for (suspended, delay_ms, times) in [
        (true, 300, Some(1)),
        (false, 500, Some(1)),
        (false, 0, None),
    ] {
        let mock = Mock::given(method("GET"))
            .and(path(installation_path.clone()))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(github_installation(INSTALLATION_ID, suspended))
                    .set_delay(Duration::from_millis(delay_ms)),
            );
        match times {
            Some(count) => mock.up_to_n_times(count).mount(&fx.github).await,
            None => mock.mount(&fx.github).await,
        }
    }

    let (older_delivery, newer_delivery) = (Uuid::now_v7().to_string(), Uuid::now_v7().to_string());

    let (older, newer) = tokio::join!(
        fx.installation_delivery("suspend", INSTALLATION_ID, &older_delivery),
        async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            fx.installation_delivery("unsuspend", INSTALLATION_ID, &newer_delivery)
                .await
        }
    );

    let stored = fx.stored().await?;
    fx.cleanup().await?;
    assert_eq!(
        (older, newer, stored),
        (
            StatusCode::ACCEPTED,
            StatusCode::ACCEPTED,
            vec![fx.acme_installation(INSTALLATION_ID, false)]
        )
    );
    Ok(())
}

#[tokio::test]
async fn a_push_while_the_source_is_syncing_queues_one_follow_up_sync() -> anyhow::Result<()> {
    let fx = fixture!();
    let source = fx.reads_repo("github_repo").await?;
    utopia_store::sources::mark_running(&fx.pool, source).await?;

    let status = fx.push_to_main(&fx.repo).await;

    let outcome = (
        status,
        fx.sync_status(source).await?,
        fx.sync_jobs(&[source]).await?,
    );
    fx.cleanup().await?;
    assert_eq!(
        outcome,
        (StatusCode::ACCEPTED, "queued".to_string(), vec![source])
    );
    Ok(())
}

#[tokio::test]
async fn a_second_push_while_a_follow_up_is_queued_adds_no_job() -> anyhow::Result<()> {
    let fx = fixture!();
    let source = fx.reads_repo("github_repo").await?;
    utopia_store::sources::mark_running(&fx.pool, source).await?;

    fx.push_to_main(&fx.repo).await;
    fx.push_to_main(&fx.repo).await;

    let jobs = fx.sync_jobs(&[source]).await?;
    fx.cleanup().await?;
    assert_eq!(jobs, vec![source]);
    Ok(())
}

#[tokio::test]
async fn an_installation_target_event_refreshes_the_installation_from_github() -> anyhow::Result<()>
{
    let fx = fixture!();
    fx.install(false).await?;

    let (status, stored) = fx
        .installation_answer_for("installation_target", "acme-renamed", "all")
        .await?;

    fx.cleanup().await?;
    let renamed = Installation {
        account_login: "acme-renamed".into(),
        ..fx.acme_installation(INSTALLATION_ID, false)
    };
    assert_eq!((status, stored), (StatusCode::ACCEPTED, vec![renamed]));
    Ok(())
}

#[tokio::test]
async fn an_installation_repositories_event_refreshes_the_repository_selection(
) -> anyhow::Result<()> {
    let fx = fixture!();
    fx.install(false).await?;

    let (status, stored) = fx
        .installation_answer_for("installation_repositories", "acme", "selected")
        .await?;

    fx.cleanup().await?;
    let narrowed = Installation {
        repository_selection: "selected".into(),
        ..fx.acme_installation(INSTALLATION_ID, false)
    };
    assert_eq!((status, stored), (StatusCode::ACCEPTED, vec![narrowed]));
    Ok(())
}

#[tokio::test]
async fn a_push_larger_than_two_mebibytes_is_accepted() -> anyhow::Result<()> {
    let fx = fixture!();
    let padding = "x".repeat(3 * 1024 * 1024);
    let body = json!({
        "ref": "refs/heads/main",
        "repository": {"full_name": fx.repo, "default_branch": "main"},
        "padding": padding,
    });

    let status = fx
        .post_through_router("push", serde_json::to_vec(&body)?)
        .await?;

    fx.cleanup().await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    Ok(())
}
