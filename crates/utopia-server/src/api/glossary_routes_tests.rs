//! RC-069 from the HTTP side: an editor saves a glossary entry and reads the base's glossary back.
//! Skipped without `UTOPIA_DATABASE_URL`.

use crate::state::AppState;
use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    pool: sqlx::PgPool,
    app: axum::Router,
    org: Uuid,
    kb: Uuid,
    editor_session: String,
    viewer_session: String,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> anyhow::Result<Option<Self>> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let pool = sqlx::PgPool::connect(&url).await?;
        utopia_store::db::migrate(&pool).await?;
        let (org, ws, kb, editor, viewer) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','glossary-route');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','glossary-route');
             INSERT INTO users(id,org_id,email,display_name,password_hash)
                 VALUES ('{editor}','{org}','{editor}@glossary.test','editor','unused');
             INSERT INTO users(id,org_id,email,display_name,password_hash)
                 VALUES ('{viewer}','{org}','{viewer}@glossary.test','viewer','unused');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','speech');
             INSERT INTO kb_members(kb_id,user_id,role) VALUES ('{kb}','{editor}','editor');
             INSERT INTO kb_members(kb_id,user_id,role) VALUES ('{kb}','{viewer}','viewer');"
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
        let state = AppState::new(pool.clone(), &cfg, search, "test-only".into());
        let editor_session = crate::auth::issue_token(&state, editor)?;
        let viewer_session = crate::auth::issue_token(&state, viewer)?;
        Ok(Some(Self {
            app: super::router(state, &cfg),
            pool,
            org,
            kb,
            editor_session,
            viewer_session,
            _dir: dir,
        }))
    }

    async fn send(
        &self,
        method: Method,
        session: &str,
        body: Option<&Value>,
    ) -> anyhow::Result<(StatusCode, Value)> {
        self.send_to("", method, session, body).await
    }

    async fn send_to(
        &self,
        suffix: &str,
        method: Method,
        session: &str,
        body: Option<&Value>,
    ) -> anyhow::Result<(StatusCode, Value)> {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/kbs/{}/glossary{suffix}", self.kb))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {session}"))
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 4 << 20).await?;
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }

    async fn cleanup(self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM organizations WHERE id = $1")
            .bind(self.org)
            .execute(&self.pool)
            .await?;
        self.pool.close().await;
        Ok(())
    }
}

#[tokio::test]
async fn lists_the_entry_an_editor_saved() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };
    let entry = json!({
        "term": "Lore",
        "note": "re-cinq's software factory platform",
        "heard_as": ["Laura", "Lord"]
    });
    let (status, saved) = fx
        .send(Method::PUT, &fx.editor_session, Some(&entry))
        .await?;
    assert_eq!(status, StatusCode::OK, "{saved}");

    let (status, listed) = fx.send(Method::GET, &fx.editor_session, None).await?;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let mut without_ids = listed.clone();
    for item in without_ids.as_array_mut().into_iter().flatten() {
        item.as_object_mut().map(|fields| fields.remove("id"));
    }
    assert_eq!(without_ids, json!([entry]));
    assert!(listed[0]["id"]
        .as_str()
        .is_some_and(|id| id.parse::<Uuid>().is_ok()));
    fx.cleanup().await
}

#[tokio::test]
async fn rejects_a_blank_term_as_unprocessable_glossary_term_blank() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };
    let entry = json!({
        "term": "  ",
        "note": "re-cinq's software factory platform",
        "heard_as": ["Laura"]
    });
    let (status, answer) = fx
        .send(Method::PUT, &fx.editor_session, Some(&entry))
        .await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "glossary_term_blank", "{answer}");
    fx.cleanup().await
}

#[tokio::test]
async fn forbids_a_viewer_saving_an_entry_with_403() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };
    let entry = json!({
        "term": "Lore",
        "note": "re-cinq's software factory platform",
        "heard_as": ["Laura"]
    });
    let (status, answer) = fx
        .send(Method::PUT, &fx.viewer_session, Some(&entry))
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    fx.cleanup().await
}

#[tokio::test]
async fn answers_ok_true_and_lists_nothing_when_an_editor_removes_lore() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };
    let entry = json!({
        "term": "Lore",
        "note": "re-cinq's software factory platform",
        "heard_as": ["Laura"]
    });
    let (status, saved) = fx
        .send(Method::PUT, &fx.editor_session, Some(&entry))
        .await?;
    assert_eq!(status, StatusCode::OK, "{saved}");

    let (status, removed) = fx
        .send_to(
            &format!("/{}", saved["id"].as_str().unwrap_or_default()),
            Method::DELETE,
            &fx.editor_session,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(removed, json!({"ok": true}));

    let (_, listed) = fx.send(Method::GET, &fx.editor_session, None).await?;
    assert_eq!(listed, json!([]));
    fx.cleanup().await
}

#[tokio::test]
async fn answers_the_normalized_entry_when_an_editor_saves_padded_lore_with_duplicate_heard_as(
) -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };
    let entry = json!({
        "term": "  Lore ",
        "note": " re-cinq's software factory platform ",
        "heard_as": [" Laura", "laura", "Lore", "", "Lord"]
    });
    let expected = json!({
        "term": "Lore",
        "note": "re-cinq's software factory platform",
        "heard_as": ["Laura", "Lord"]
    });
    let (status, mut saved) = fx
        .send(Method::PUT, &fx.editor_session, Some(&entry))
        .await?;
    assert_eq!(status, StatusCode::OK, "{saved}");
    saved.as_object_mut().map(|fields| fields.remove("id"));
    assert_eq!(saved, expected);

    let (_, mut listed) = fx.send(Method::GET, &fx.editor_session, None).await?;
    for item in listed.as_array_mut().into_iter().flatten() {
        item.as_object_mut().map(|fields| fields.remove("id"));
    }
    assert_eq!(listed, json!([expected]));
    fx.cleanup().await
}
