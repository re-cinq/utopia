//! A person merges a duplicate card as one of its names and marks the other as a mishearing: the base's glossary learns it.
//! Skipped without `UTOPIA_DATABASE_URL`.
use axum::body::{to_bytes, Body};
use axum::http::Request;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

async fn call(
    app: &axum::Router,
    token: &str,
    method: &str,
    path: String,
    body: Option<Value>,
) -> anyhow::Result<(u16, Value)> {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    let request = match body {
        Some(body) => request.body(Body::from(body.to_string()))?,
        None => request.body(Body::empty())?,
    };
    let response = app.clone().oneshot(request).await?;
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

struct Pending {
    app: axum::Router,
    token: String,
    kb: Uuid,
    review: Uuid,
    pool: sqlx::PgPool,
    org: Uuid,
    _dir: tempfile::TempDir,
}

impl Pending {
    /// A decided review names its decider, so the base goes before the organization and its users
    async fn remove(&self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM knowledge_bases WHERE id=$1")
            .bind(self.kb)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM organizations WHERE id=$1")
            .bind(self.org)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

async fn pending_laura_lore() -> anyhow::Result<Option<Pending>> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(None);
    };
    let pool = sqlx::PgPool::connect(&url).await?;
    utopia_store::db::migrate(&pool).await?;
    let [org, ws, kb, editor, laura, lore, review] = std::array::from_fn(|_| Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','merge-glossary-route');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','merge-glossary-route');
         INSERT INTO users(id,org_id,email,display_name,password_hash)
             VALUES ('{editor}','{org}','{editor}@merge-glossary.test','editor','unused');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','speech');
         INSERT INTO kb_members(kb_id,user_id,role) VALUES ('{kb}','{editor}','editor');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES
             ('{laura}','{kb}','Laura'), ('{lore}','{kb}','Lore');
         INSERT INTO resolution_reviews(id,kb_id,left_id,right_id,stage,status,score,reason)
             VALUES ('{review}','{kb}','{laura}','{lore}','human','pending',0.8,'namesake');"
    ))
    .execute(&pool)
    .await?;
    for (entity, name) in [(laura, "Laura"), (lore, "Lore")] {
        utopia_store::names::record(&pool, kb, entity, name, None, None).await?;
    }
    let dir = tempfile::tempdir()?;
    let cfg = utopia_core::config::AppConfig {
        data_dir: dir.path().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let search = Arc::new(utopia_search::SearchIndex::open(
        &dir.path().join("search"),
    )?);
    let state = crate::state::AppState::new(pool.clone(), &cfg, search, "test-only".into());
    let token = crate::auth::issue_token(&state, editor)?;
    let app = super::super::router(state, &cfg);
    Ok(Some(Pending {
        app,
        token,
        kb,
        review,
        pool,
        org,
        _dir: dir,
    }))
}

#[tokio::test]
async fn merge_as_lore_marked_misheard_adds_laura_to_the_lore_glossary_entry() -> anyhow::Result<()>
{
    let Some(fx) = pending_laura_lore().await? else {
        return Ok(());
    };
    let (status, decided) = call(
        &fx.app,
        &fx.token,
        "POST",
        format!("/api/v1/kbs/{}/review/{}", fx.kb, fx.review),
        Some(json!({
            "action": "merge",
            "name": "Lore",
            "misheard": true,
            "glossary_note": "re-cinq's software factory platform"
        })),
    )
    .await?;
    assert_eq!(status, 200, "{decided}");

    let (status, glossary) = call(
        &fx.app,
        &fx.token,
        "GET",
        format!("/api/v1/kbs/{}/glossary", fx.kb),
        None,
    )
    .await?;
    assert_eq!(status, 200, "{glossary}");
    let entries: Vec<Value> = glossary
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            json!({"term": entry["term"], "note": entry["note"], "heard_as": entry["heard_as"]})
        })
        .collect();
    assert_eq!(
        entries,
        vec![json!({
            "term": "Lore",
            "note": "re-cinq's software factory platform",
            "heard_as": ["Laura"]
        })]
    );
    fx.remove().await
}

#[tokio::test]
async fn merge_marked_misheard_without_a_name_is_422_review_misheard_needs_name(
) -> anyhow::Result<()> {
    let Some(fx) = pending_laura_lore().await? else {
        return Ok(());
    };
    let (status, refused) = call(
        &fx.app,
        &fx.token,
        "POST",
        format!("/api/v1/kbs/{}/review/{}", fx.kb, fx.review),
        Some(json!({"action": "merge", "misheard": true})),
    )
    .await?;
    assert_eq!(
        (status, refused["code"].as_str()),
        (422, Some("review_misheard_needs_name")),
        "{refused}"
    );
    fx.remove().await
}
