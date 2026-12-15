//! Routes that change what the web shows must also say so on the KB event stream, or other open tabs stay stale.
//! Without `UTOPIA_DATABASE_URL` the tests are skipped.
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

struct Fx {
    pool: sqlx::PgPool,
    app: axum::Router,
    events: tokio::sync::broadcast::Receiver<crate::state::AppEvent>,
    org: Uuid,
    kb: Uuid,
    entity_type: Uuid,
    data_source: Uuid,
    admin: String,
    _dir: tempfile::TempDir,
}

impl Fx {
    async fn new() -> anyhow::Result<Option<Self>> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let pool = sqlx::PgPool::connect(&url).await?;
        utopia_store::db::migrate(&pool).await?;
        let (org, ws, kb, admin, entity_type, data_source) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        // Only locally generated UUIDs are interpolated into fixture SQL.
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','event-stream-test');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','event-stream-test');
             INSERT INTO users(id,org_id,email,display_name,password_hash) VALUES
                 ('{admin}','{org}','{admin}@events.test','admin','unused');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','events');
             INSERT INTO kb_members(kb_id,user_id,role) VALUES ('{kb}','{admin}','admin');
             INSERT INTO entity_types(id,kb_id,key,label) VALUES ('{entity_type}','{kb}','person','Person');"
        ))
        .execute(&pool)
        .await?;
        let dir = tempfile::tempdir()?;
        let cfg = utopia_core::config::AppConfig {
            data_dir: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };
        let search = Arc::new(utopia_search::SearchIndex::open(
            &dir.path().join("search"),
        )?);
        let state = crate::state::AppState::new(pool.clone(), &cfg, search, "test-only".into());
        let events = state.events.subscribe();
        let admin_token = crate::auth::issue_token(&state, admin)?;
        let app = super::router(state, &cfg);
        Ok(Some(Self {
            pool,
            app,
            events,
            org,
            kb,
            entity_type,
            data_source,
            admin: admin_token,
            _dir: dir,
        }))
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> anyhow::Result<StatusCode> {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("Authorization", format!("Bearer {}", self.admin));
        let request = match body {
            Some(b) => request
                .header("Content-Type", "application/json")
                .body(Body::from(b.to_string()))?,
            None => request.body(Body::empty())?,
        };
        Ok(self.app.clone().oneshot(request).await?.status())
    }

    /// Every event kind published for this kb so far
    fn kinds_for_kb(&mut self) -> Vec<&'static str> {
        let mut kinds = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            if event.kb_id == Some(self.kb) {
                kinds.push(event.kind);
            }
        }
        kinds
    }

    async fn cleanup(self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM organizations WHERE id=$1")
            .bind(self.org)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[tokio::test]
async fn updating_an_entity_type_publishes_graph() -> anyhow::Result<()> {
    let Some(mut f) = Fx::new().await? else {
        return Ok(());
    };
    let path = format!(
        "/api/v1/kbs/{}/ontology/entity-types/{}",
        f.kb, f.entity_type
    );
    let status = f
        .call("PATCH", &path, Some(json!({ "label": "Human" })))
        .await?;
    assert!(status.is_success(), "{status}");
    let kinds = f.kinds_for_kb();
    f.cleanup().await?;
    assert!(kinds.contains(&"graph"), "{kinds:?}");
    Ok(())
}

#[tokio::test]
async fn applying_type_resolution_publishes_graph() -> anyhow::Result<()> {
    let Some(mut f) = Fx::new().await? else {
        return Ok(());
    };
    let path = format!("/api/v1/kbs/{}/ontology/type-resolution", f.kb);
    let status = f.call("POST", &path, None).await?;
    assert!(status.is_success(), "{status}");
    let kinds = f.kinds_for_kb();
    f.cleanup().await?;
    assert!(kinds.contains(&"graph"), "{kinds:?}");
    Ok(())
}

#[tokio::test]
async fn approving_a_class_refinement_publishes_graph() -> anyhow::Result<()> {
    let Some(mut f) = Fx::new().await? else {
        return Ok(());
    };
    let wider = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO entity_types (id, kb_id, key, label) VALUES ($1, $2, 'agent', 'Agent')",
    )
    .bind(wider)
    .bind(f.kb)
    .execute(&f.pool)
    .await?;
    let path = format!("/api/v1/kbs/{}/ontology/type-resolution/approve", f.kb);
    let body = json!({ "from_type_id": f.entity_type, "to_type_id": wider });
    let status = f.call("POST", &path, Some(body)).await?;
    let kinds = f.kinds_for_kb();
    sqlx::query("DELETE FROM type_refinement_pairs WHERE kb_id = $1")
        .bind(f.kb)
        .execute(&f.pool)
        .await?;
    f.cleanup().await?;
    assert!(status.is_success(), "{status}");
    assert!(kinds.contains(&"graph"), "{kinds:?}");
    Ok(())
}

#[tokio::test]
async fn rejecting_a_proposal_publishes_ontology_proposals() -> anyhow::Result<()> {
    let Some(mut f) = Fx::new().await? else {
        return Ok(());
    };
    let path = format!("/api/v1/kbs/{}/ontology/proposals", f.kb);
    let body = json!({ "section": "entity_types", "key": "person", "status": "rejected" });
    let status = f.call("POST", &path, Some(body)).await?;
    assert!(status.is_success(), "{status}");
    let kinds = f.kinds_for_kb();
    f.cleanup().await?;
    assert!(kinds.contains(&"ontology_proposals"), "{kinds:?}");
    Ok(())
}

#[tokio::test]
async fn unmounting_a_data_source_publishes_source() -> anyhow::Result<()> {
    let Some(mut f) = Fx::new().await? else {
        return Ok(());
    };
    let path = format!("/api/v1/kbs/{}/data-sources/{}", f.kb, f.data_source);
    let status = f.call("DELETE", &path, None).await?;
    assert!(status.is_success(), "{status}");
    let kinds = f.kinds_for_kb();
    f.cleanup().await?;
    assert!(kinds.contains(&"source"), "{kinds:?}");
    Ok(())
}
