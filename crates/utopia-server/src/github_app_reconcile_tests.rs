//! Reconciling at boot, against a real database and one wiremock GitHub per host.
use super::*;
use crate::github_app::parse_apps_through;
use crate::github_app::tests::app;
use serde_json::{json, Value};
use utopia_store::github_installations::{self, Installation};
use uuid::Uuid;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NOW: i64 = 1_700_000_000;

struct Fixture {
    pool: sqlx::PgPool,
    org: Uuid,
    admin: Uuid,
    hosts: Vec<String>,
    githubs: Vec<MockServer>,
    apps: GithubApps,
}

impl Fixture {
    /// One App per label, each on a host unique to this run and served by its own mock GitHub; `unserved` labels have rows but no App
    async fn new(labels: &[&str]) -> anyhow::Result<Option<Self>> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let pool = sqlx::PgPool::connect(&url).await?;
        utopia_store::db::migrate(&pool).await?;
        let run = Uuid::now_v7().simple().to_string();
        let hosts: Vec<String> = labels
            .iter()
            .map(|label| format!("{label}-{}.reconcile.test", &run[20..]))
            .collect();
        let mut githubs = Vec::new();
        for _ in &hosts {
            githubs.push(MockServer::start().await);
        }
        let (org, admin) = (Uuid::now_v7(), Uuid::now_v7());
        // Only locally generated UUIDs are inserted
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','github-reconcile-test');
             INSERT INTO users(id,org_id,email,display_name,password_hash,is_admin)
                 VALUES ('{admin}','{org}','{admin}@reconcile.test','Admin','unused',true);"
        ))
        .execute(&pool)
        .await?;
        Ok(Some(Self {
            pool,
            org,
            admin,
            hosts,
            githubs,
            apps: GithubApps::default(),
        }))
    }

    /// Configures an App for each host that has a mock GitHub
    fn with_apps(mut self, served: &[usize]) -> anyhow::Result<Self> {
        let bases: Vec<(String, String)> = self
            .hosts
            .iter()
            .zip(&self.githubs)
            .map(|(host, github)| (host.clone(), github.uri()))
            .collect();
        let configs: Vec<Value> = served.iter().map(|&n| app(&self.hosts[n])).collect();
        self.apps = parse_apps_through(&Value::Array(configs).to_string(), |host| {
            let mut api = crate::github_issues::github_api(Some(host))?;
            api.base = bases
                .iter()
                .find(|(known, _)| known == host)
                .map(|(_, base)| base.clone())
                .unwrap_or_default();
            api.reach = crate::http_fetch::Reach::Operator;
            Ok(api)
        })?;
        Ok(self)
    }

    async fn stored(
        &self,
        host: usize,
        id: i64,
        login: &str,
        selection: &str,
        by: Option<Uuid>,
    ) -> anyhow::Result<()> {
        github_installations::upsert(
            &self.pool,
            &installation(&self.hosts[host], id, login, selection),
            by,
        )
        .await?;
        Ok(())
    }

    async fn listing(&self, host: usize, answer: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path("/app/installations"))
            .and(query_param("per_page", "100"))
            .respond_with(answer)
            .up_to_n_times(1)
            .mount(&self.githubs[host])
            .await;
    }

    async fn rows(&self, host: usize) -> anyhow::Result<Vec<Installation>> {
        Ok(github_installations::list(&self.pool, &self.hosts[host]).await?)
    }

    async fn reconciled(&self) -> Vec<(String, bool)> {
        reconcile(&self.pool, &self.apps, NOW)
            .await
            .into_iter()
            .map(|(host, outcome)| (host, outcome.is_ok()))
            .collect()
    }

    async fn cleanup(&self) -> anyhow::Result<()> {
        for host in &self.hosts {
            sqlx::query("DELETE FROM github_installations WHERE host = $1")
                .bind(host)
                .execute(&self.pool)
                .await?;
        }
        sqlx::query("DELETE FROM users WHERE org_id = $1")
            .bind(self.org)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM organizations WHERE id = $1")
            .bind(self.org)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

fn installation(host: &str, id: i64, login: &str, selection: &str) -> Installation {
    Installation {
        host: host.into(),
        installation_id: id,
        account_login: login.into(),
        account_type: "Organization".into(),
        repository_selection: selection.into(),
        suspended: false,
    }
}

fn listed(id: i64, login: &str, selection: &str) -> Value {
    json!({
        "id": id,
        "account": {"login": login, "type": "Organization"},
        "repository_selection": selection,
        "suspended_at": null,
    })
}

fn page(installations: Vec<Value>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(installations)
}

#[tokio::test]
async fn a_github_outage_at_boot_removes_nothing() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new(&["outage"]).await? else {
        return Ok(());
    };
    let fx = fx.with_apps(&[0])?;
    fx.stored(0, 101, "Acme", "all", None).await?;
    fx.listing(
        0,
        ResponseTemplate::new(500).set_body_json(json!({"message": "boom"})),
    )
    .await;
    let outcome = fx.reconciled().await;
    assert_eq!(
        (outcome, fx.rows(0).await?),
        (
            vec![(fx.hosts[0].clone(), false)],
            vec![installation(&fx.hosts[0], 101, "Acme", "all")]
        )
    );
    fx.cleanup().await
}

#[tokio::test]
async fn reconcile_removes_rows_github_no_longer_lists() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new(&["removes"]).await? else {
        return Ok(());
    };
    let fx = fx.with_apps(&[0])?;
    fx.stored(0, 101, "Acme", "all", None).await?;
    fx.stored(0, 102, "Gone", "all", None).await?;
    fx.listing(0, page(vec![listed(101, "Acme", "all")])).await;
    let outcome = fx.reconciled().await;
    assert_eq!(
        (outcome, fx.rows(0).await?),
        (
            vec![(fx.hosts[0].clone(), true)],
            vec![installation(&fx.hosts[0], 101, "Acme", "all")]
        )
    );
    fx.cleanup().await
}

#[tokio::test]
async fn reconcile_leaves_other_hosts_alone() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new(&["changes", "listed", "unconfigured"]).await? else {
        return Ok(());
    };
    let fx = fx.with_apps(&[0, 1])?;
    fx.stored(0, 101, "Gone", "all", None).await?;
    fx.stored(1, 201, "Kept", "all", None).await?;
    fx.stored(2, 301, "Unconfigured", "all", None).await?;
    fx.listing(0, page(vec![])).await;
    fx.listing(1, page(vec![listed(201, "Kept", "all")])).await;
    fx.reconciled().await;
    assert_eq!(
        (fx.rows(0).await?, fx.rows(1).await?, fx.rows(2).await?),
        (
            vec![],
            vec![installation(&fx.hosts[1], 201, "Kept", "all")],
            vec![installation(&fx.hosts[2], 301, "Unconfigured", "all")]
        )
    );
    fx.cleanup().await
}

#[tokio::test]
async fn reconcile_keeps_who_installed_it() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new(&["keeps-admin"]).await? else {
        return Ok(());
    };
    let fx = fx.with_apps(&[0])?;
    fx.stored(0, 101, "Acme", "selected", Some(fx.admin))
        .await?;
    fx.listing(0, page(vec![listed(101, "Acme", "all")])).await;
    fx.reconciled().await;
    let installed_by: Option<Uuid> =
        sqlx::query_scalar("SELECT installed_by FROM github_installations WHERE host = $1")
            .bind(&fx.hosts[0])
            .fetch_one(&fx.pool)
            .await?;
    assert_eq!(installed_by, Some(fx.admin));
    fx.cleanup().await
}

#[tokio::test]
async fn reconcile_follows_githubs_pages() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new(&["pages"]).await? else {
        return Ok(());
    };
    let fx = fx.with_apps(&[0])?;
    fx.stored(0, 101, "Acme", "all", None).await?;
    fx.stored(0, 102, "Beta", "all", None).await?;
    let next = format!(
        "<{}/app/installations?per_page=100&page=2>; rel=\"next\"",
        fx.githubs[0].uri()
    );
    fx.listing(
        0,
        page(vec![listed(101, "Acme", "all")]).insert_header("Link", next.as_str()),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/app/installations"))
        .and(query_param("page", "2"))
        .respond_with(page(vec![listed(102, "Beta", "all")]))
        .mount(&fx.githubs[0])
        .await;
    fx.reconciled().await;
    assert_eq!(
        fx.rows(0).await?,
        vec![
            installation(&fx.hosts[0], 101, "Acme", "all"),
            installation(&fx.hosts[0], 102, "Beta", "all"),
        ]
    );
    fx.cleanup().await
}

#[tokio::test]
async fn reconcile_records_installations_made_while_utopia_was_down() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new(&["recorded"]).await? else {
        return Ok(());
    };
    let fx = fx.with_apps(&[0])?;
    let mut paused = listed(102, "Beta", "selected");
    paused["suspended_at"] = json!("2026-12-01T10:00:00Z");
    fx.listing(0, page(vec![listed(101, "Acme", "all"), paused]))
        .await;
    let outcome = fx.reconciled().await;
    assert_eq!(
        (outcome, fx.rows(0).await?),
        (
            vec![(fx.hosts[0].clone(), true)],
            vec![
                installation(&fx.hosts[0], 101, "Acme", "all"),
                Installation {
                    suspended: true,
                    ..installation(&fx.hosts[0], 102, "Beta", "selected")
                },
            ]
        )
    );
    fx.cleanup().await
}

#[tokio::test]
async fn a_failure_on_a_later_page_removes_nothing() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new(&["later-page"]).await? else {
        return Ok(());
    };
    let fx = fx.with_apps(&[0])?;
    fx.stored(0, 101, "Acme", "all", None).await?;
    fx.stored(0, 102, "Beta", "all", None).await?;
    let next = format!(
        "<{}/app/installations?per_page=100&page=2>; rel=\"next\"",
        fx.githubs[0].uri()
    );
    fx.listing(
        0,
        page(vec![listed(101, "Acme", "all")]).insert_header("Link", next.as_str()),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/app/installations"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"message": "boom"})))
        .mount(&fx.githubs[0])
        .await;
    let outcome = fx.reconciled().await;
    assert_eq!(
        (outcome, fx.rows(0).await?),
        (
            vec![(fx.hosts[0].clone(), false)],
            vec![
                installation(&fx.hosts[0], 101, "Acme", "all"),
                installation(&fx.hosts[0], 102, "Beta", "all"),
            ]
        )
    );
    fx.cleanup().await
}

#[tokio::test]
async fn one_apps_outage_does_not_stop_another_apps_reconcile() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new(&["a-down", "b-up"]).await? else {
        return Ok(());
    };
    let fx = fx.with_apps(&[0, 1])?;
    fx.stored(0, 101, "Acme", "all", None).await?;
    fx.stored(1, 201, "Beta", "selected", None).await?;
    fx.listing(
        0,
        ResponseTemplate::new(500).set_body_json(json!({"message": "boom"})),
    )
    .await;
    fx.listing(1, page(vec![listed(201, "Beta", "all")])).await;
    let outcome = fx.reconciled().await;
    assert_eq!(
        (outcome, fx.rows(0).await?, fx.rows(1).await?),
        (
            vec![(fx.hosts[0].clone(), false), (fx.hosts[1].clone(), true)],
            vec![installation(&fx.hosts[0], 101, "Acme", "all")],
            vec![installation(&fx.hosts[1], 201, "Beta", "all")]
        )
    );
    fx.cleanup().await
}

#[tokio::test]
async fn an_installation_found_at_boot_has_no_installer() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new(&["no-installer"]).await? else {
        return Ok(());
    };
    let fx = fx.with_apps(&[0])?;
    fx.listing(0, page(vec![listed(101, "Acme", "all")])).await;
    fx.reconciled().await;
    let installed_by: Option<Uuid> =
        sqlx::query_scalar("SELECT installed_by FROM github_installations WHERE host = $1")
            .bind(&fx.hosts[0])
            .fetch_one(&fx.pool)
            .await?;
    assert_eq!(installed_by, None);
    fx.cleanup().await
}

#[tokio::test]
async fn a_failed_reconcile_says_what_github_answered() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new(&["says-why"]).await? else {
        return Ok(());
    };
    let fx = fx.with_apps(&[0])?;
    fx.listing(
        0,
        ResponseTemplate::new(500).set_body_json(json!({"message": "boom"})),
    )
    .await;
    let reasons: Vec<Option<String>> = reconcile(&fx.pool, &fx.apps, NOW)
        .await
        .into_iter()
        .map(|(_, outcome)| outcome.err().map(|error| error.to_string()))
        .collect();
    assert_eq!(
        reasons,
        vec![Some(
            "github answered 500 Internal Server Error: boom".to_string()
        )]
    );
    fx.cleanup().await
}

const LISTING_DELAY: std::time::Duration = std::time::Duration::from_millis(300);
const WRITE_DURING_LISTING: std::time::Duration = std::time::Duration::from_millis(100);

#[tokio::test]
async fn a_suspension_recorded_while_github_was_listing_is_not_undone() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new(&["suspended-meanwhile"]).await? else {
        return Ok(());
    };
    let fx = fx.with_apps(&[0])?;
    fx.stored(0, 101, "Acme", "all", None).await?;
    fx.listing(
        0,
        page(vec![listed(101, "Acme", "all")]).set_delay(LISTING_DELAY),
    )
    .await;
    let suspension = Installation {
        suspended: true,
        ..installation(&fx.hosts[0], 101, "Acme", "all")
    };
    let suspend_meanwhile = async {
        tokio::time::sleep(WRITE_DURING_LISTING).await;
        github_installations::upsert(&fx.pool, &suspension, None).await
    };
    let (_, suspended) = tokio::join!(fx.reconciled(), suspend_meanwhile);
    suspended?;
    assert_eq!(fx.rows(0).await?, vec![suspension]);
    fx.cleanup().await
}

#[tokio::test]
async fn an_installation_recorded_while_github_was_listing_is_kept() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new(&["recorded-meanwhile"]).await? else {
        return Ok(());
    };
    let fx = fx.with_apps(&[0])?;
    fx.listing(
        0,
        page(vec![listed(101, "Acme", "all")]).set_delay(LISTING_DELAY),
    )
    .await;
    let record_meanwhile = async {
        tokio::time::sleep(WRITE_DURING_LISTING).await;
        fx.stored(0, 102, "Octo", "all", None).await
    };
    let (_, recorded) = tokio::join!(fx.reconciled(), record_meanwhile);
    recorded?;
    assert_eq!(
        fx.rows(0).await?,
        vec![
            installation(&fx.hosts[0], 101, "Acme", "all"),
            installation(&fx.hosts[0], 102, "Octo", "all"),
        ]
    );
    fx.cleanup().await
}
