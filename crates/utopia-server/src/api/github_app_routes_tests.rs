//! The gates of the install callback, run against a real database and a GitHub API served by wiremock.
use super::*;
use crate::auth::AuthUser;
use crate::error::ApiErr;
use crate::github_app::tests::{app, decode_app_jwt, load_served_by, state_in};
use axum::extract::{Path, Query, State};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use utopia_core::models::User;
use utopia_core::AppError;
use utopia_store::github_installations::{self, Installation};
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn install_query(installation_id: &str) -> Callback {
    Callback {
        installation_id: Some(installation_id.into()),
    }
}

struct Fixture {
    pool: sqlx::PgPool,
    state: AppState,
    org: Uuid,
    host: String,
    admin: User,
    member: User,
    github: MockServer,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new(label: &str) -> anyhow::Result<Option<Self>> {
        Self::serving(&[label]).await
    }

    /// One App per label, each on a host made unique to this run so leftovers of a failed run cannot affect another
    async fn serving(labels: &[&str]) -> anyhow::Result<Option<Self>> {
        let run = Uuid::now_v7().simple().to_string();
        let hosts: Vec<String> = labels
            .iter()
            .map(|label| format!("{label}-{}.ghapp.test", &run[20..]))
            .collect();
        let host = hosts[0].clone();
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let pool = sqlx::PgPool::connect(&url).await?;
        utopia_store::db::migrate(&pool).await?;
        let (org, admin, member) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        // Only locally generated UUIDs are inserted
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','github-app-test');
             INSERT INTO users(id,org_id,email,display_name,password_hash,is_admin) VALUES
                 ('{admin}','{org}','{admin}@ghapp.test','Admin','unused',true),
                 ('{member}','{org}','{member}@ghapp.test','Member','unused',false);"
        ))
        .execute(&pool)
        .await?;
        let dir = tempfile::tempdir()?;
        let github = MockServer::start().await;
        let mut state = state_in(pool.clone(), &dir)?;
        state.github_apps = Arc::new(load_served_by(
            hosts.iter().map(|host| app(host)).collect(),
            &github.uri(),
        )?);
        let user = |id| utopia_store::accounts::find_user_by_id(&pool, id);
        let (admin, member) = (user(admin).await?, user(member).await?);
        Ok(Some(Self {
            state,
            org,
            host,
            admin: admin.expect("admin exists"),
            member: member.expect("member exists"),
            github,
            pool,
            _dir: dir,
        }))
    }

    async fn callback(
        &self,
        session: Option<&User>,
        host: &str,
        installation_id: &str,
    ) -> &'static str {
        match finish(
            &self.state,
            session.cloned(),
            host,
            install_query(installation_id),
        )
        .await
        {
            Ok(_) => "installed",
            Err((code, _)) => code,
        }
    }

    async fn requests_to_github(&self) -> usize {
        self.github
            .received_requests()
            .await
            .unwrap_or_default()
            .len()
    }

    async fn github_answers(&self, status: u16, body: Value) {
        Mock::given(method("GET"))
            .and(path("/app/installations/4242"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .up_to_n_times(1)
            .mount(&self.github)
            .await;
    }

    async fn install_as_admin(&self) {
        self.finish_as_admin()
            .await
            .expect("the admin's callback installs");
    }

    async fn finish_as_admin(&self) -> Result<Installation, (&'static str, String)> {
        finish(
            &self.state,
            Some(self.admin.clone()),
            &self.host,
            install_query("4242"),
        )
        .await
    }

    async fn stored(&self) -> anyhow::Result<Vec<Installation>> {
        Ok(github_installations::list(&self.pool, &self.host).await?)
    }

    async fn cleanup(&self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM github_installations WHERE host = $1")
            .bind(&self.host)
            .execute(&self.pool)
            .await?;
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

#[tokio::test]
async fn a_callback_without_a_session_is_refused() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("no-session").await? else {
        return Ok(());
    };
    let host = fx.host.as_str();
    assert_eq!(fx.callback(None, host, "4242").await, "session");
    assert_eq!(fx.requests_to_github().await, 0);
    fx.cleanup().await
}

#[tokio::test]
async fn a_callback_from_a_non_admin_is_refused() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("non-admin").await? else {
        return Ok(());
    };
    let host = fx.host.as_str();
    assert_eq!(
        fx.callback(Some(&fx.member), host, "4242").await,
        "forbidden"
    );
    assert_eq!(fx.requests_to_github().await, 0);
    fx.cleanup().await
}

#[tokio::test]
async fn a_callback_for_a_host_without_an_app_is_refused() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("with-app").await? else {
        return Ok(());
    };
    assert_eq!(
        fx.callback(Some(&fx.admin), "without-app.ghapp.test", "4242")
            .await,
        "no_app"
    );
    assert_eq!(fx.requests_to_github().await, 0);
    fx.cleanup().await
}

#[tokio::test]
async fn an_installation_id_that_is_not_all_digits_is_refused_before_any_request(
) -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("bad-id").await? else {
        return Ok(());
    };
    let host = fx.host.as_str();
    let mut codes = Vec::new();
    for id in ["12a", "", "-1", " 42"] {
        codes.push(fx.callback(Some(&fx.admin), host, id).await);
    }
    assert_eq!(codes, vec!["bad_id"; 4]);
    assert_eq!(fx.requests_to_github().await, 0);
    fx.cleanup().await
}

fn acme(repository_selection: &str, suspended_at: Value) -> Value {
    json!({
        "id": 4242,
        "account": {"login": "Acme", "type": "Organization"},
        "repository_selection": repository_selection,
        "suspended_at": suspended_at,
    })
}

fn recorded(host: &str, repository_selection: &str, suspended: bool) -> Installation {
    Installation {
        host: host.into(),
        installation_id: 4242,
        account_login: "Acme".into(),
        account_type: "Organization".into(),
        repository_selection: repository_selection.into(),
        suspended,
    }
}

#[tokio::test]
async fn an_installation_github_does_not_know_for_this_app_is_refused() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("unknown-installation").await? else {
        return Ok(());
    };
    fx.github_answers(404, json!({"message": "Not Found"}))
        .await;
    let refusal = fx.finish_as_admin().await.map_err(|(code, _)| code);
    assert_eq!(
        (refusal, fx.stored().await?),
        (Err("unknown_installation"), vec![])
    );
    fx.cleanup().await
}

#[tokio::test]
async fn an_admin_callback_records_the_installation() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("records").await? else {
        return Ok(());
    };
    let host = fx.host.as_str();
    fx.github_answers(200, acme("selected", Value::Null)).await;
    let installed = fx.finish_as_admin().await.map_err(|(code, _)| code);
    let expected = recorded(host, "selected", false);
    assert_eq!(
        (installed, fx.stored().await?),
        (Ok(expected.clone()), vec![expected])
    );
    let requests = fx.github.received_requests().await.unwrap_or_default();
    let authorization = requests[0].headers["authorization"].to_str()?;
    let claims = decode_app_jwt(authorization.strip_prefix("Bearer ").unwrap_or_default()).claims;
    assert_eq!(claims["iss"], json!(123));
    fx.cleanup().await
}

#[tokio::test]
async fn a_second_callback_for_the_same_installation_updates_rather_than_duplicates(
) -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("second-callback").await? else {
        return Ok(());
    };
    let host = fx.host.as_str();
    fx.github_answers(200, acme("selected", Value::Null)).await;
    fx.github_answers(200, acme("all", Value::Null)).await;
    fx.install_as_admin().await;
    fx.install_as_admin().await;
    assert_eq!(fx.stored().await?, vec![recorded(host, "all", false)]);
    fx.cleanup().await
}

#[tokio::test]
async fn an_installation_github_says_is_suspended_is_recorded_suspended() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("suspended").await? else {
        return Ok(());
    };
    let host = fx.host.as_str();
    fx.github_answers(200, acme("all", json!("2026-12-01T10:00:00Z")))
        .await;
    fx.install_as_admin().await;
    assert_eq!(fx.stored().await?, vec![recorded(host, "all", true)]);
    fx.cleanup().await
}

#[tokio::test]
async fn a_suspension_recorded_while_the_callback_asks_github_is_not_undone() -> anyhow::Result<()>
{
    let Some(fx) = Fixture::new("suspended-in-flight").await? else {
        return Ok(());
    };
    let host = fx.host.as_str();
    Mock::given(method("GET"))
        .and(path("/app/installations/4242"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(acme("all", Value::Null))
                .set_delay(Duration::from_millis(300)),
        )
        .up_to_n_times(1)
        .mount(&fx.github)
        .await;
    fx.github_answers(200, acme("all", json!("2026-12-01T10:00:00Z")))
        .await;
    let suspension = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        github_installations::upsert(&fx.pool, &recorded(host, "all", true), None).await
    };
    let (callback, suspended) = tokio::join!(fx.finish_as_admin(), suspension);
    callback.map_err(|(code, _)| code).ok();
    suspended?;
    assert_eq!(fx.stored().await?, vec![recorded(host, "all", true)]);
    fx.cleanup().await
}

#[tokio::test]
async fn a_github_outage_during_the_callback_is_refused_and_nothing_is_stored() -> anyhow::Result<()>
{
    let Some(fx) = Fixture::new("outage").await? else {
        return Ok(());
    };
    fx.github_answers(500, json!({"message": "boom"})).await;
    assert_eq!(
        (fx.finish_as_admin().await, fx.stored().await?),
        (
            Err((
                "github",
                "github answered 500 Internal Server Error: boom".to_string()
            )),
            vec![]
        )
    );
    fx.cleanup().await
}

#[tokio::test]
async fn an_installation_id_too_large_for_github_is_refused_before_any_request(
) -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("too-large").await? else {
        return Ok(());
    };
    let host = fx.host.as_str();
    assert_eq!(
        fx.callback(Some(&fx.admin), host, "99999999999999999999")
            .await,
        "bad_id"
    );
    assert_eq!(fx.requests_to_github().await, 0);
    fx.cleanup().await
}

#[tokio::test]
async fn the_installation_remembers_the_admin_who_installed_it() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("remembers-admin").await? else {
        return Ok(());
    };
    fx.github_answers(200, acme("all", Value::Null)).await;
    fx.install_as_admin().await;
    let installed_by: Option<Uuid> =
        sqlx::query_scalar("SELECT installed_by FROM github_installations WHERE host = $1")
            .bind(&fx.host)
            .fetch_one(&fx.pool)
            .await?;
    assert_eq!(installed_by, Some(fx.admin.id));
    fx.cleanup().await
}

#[tokio::test]
async fn a_refused_callback_shows_a_page_that_says_why_without_githubs_details(
) -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("refused-page").await? else {
        return Ok(());
    };
    let host = fx.host.as_str();
    let Html(page) = callback(
        State(fx.state.clone()),
        Err(ApiErr(AppError::Unauthorized)),
        Path(host.into()),
        Query(install_query("4242-secret-detail")),
    )
    .await;
    assert!(
        page.contains("not signed in to Utopia as an admin"),
        "{page}"
    );
    assert!(
        !page.contains("callback without a signed-in session"),
        "{page}"
    );
    fx.cleanup().await
}

#[tokio::test]
async fn the_status_is_admin_only() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("status-forbidden").await? else {
        return Ok(());
    };
    let refused = status(State(fx.state.clone()), AuthUser(fx.member.clone())).await;
    assert!(matches!(refused, Err(ApiErr(AppError::Forbidden))));
    fx.cleanup().await
}

#[tokio::test]
async fn the_status_lists_each_host_with_its_install_link_and_installations() -> anyhow::Result<()>
{
    let Some(fx) = Fixture::new("status-lists").await? else {
        return Ok(());
    };
    let host = fx.host.as_str();
    github_installations::upsert(&fx.pool, &recorded(host, "all", false), Some(fx.admin.id))
        .await?;
    let Json(listed) = status(State(fx.state.clone()), AuthUser(fx.admin.clone()))
        .await
        .map_err(|ApiErr(error)| error)?;
    assert_eq!(
        listed,
        json!([{
            "host": host,
            "install_url": format!("https://{host}/apps/utopia-test/installations/new"),
            "installations": [{
                "installation_id": 4242,
                "account_login": "Acme",
                "account_type": "Organization",
                "repository_selection": "all",
                "suspended": false,
            }],
        }])
    );
    fx.cleanup().await
}

#[tokio::test]
async fn the_status_lists_hosts_in_name_order() -> anyhow::Result<()> {
    let Some(fx) = Fixture::serving(&["zeta", "alpha", "mid", "beta"]).await? else {
        return Ok(());
    };
    let Json(listed) = status(State(fx.state.clone()), AuthUser(fx.admin.clone()))
        .await
        .map_err(|ApiErr(error)| error)?;
    let hosts: Vec<&str> = listed
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry["host"].as_str())
                .collect()
        })
        .unwrap_or_default();
    let mut sorted = hosts.clone();
    sorted.sort();
    assert_eq!((hosts.len(), hosts), (4, sorted));
    fx.cleanup().await
}
