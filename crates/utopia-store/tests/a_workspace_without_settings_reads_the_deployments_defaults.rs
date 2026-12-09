//! A workspace that never saved settings runs on the deployment's default models, and its base is ready to chat.
//!
//! The defaults are installed once per process (first call wins), so this test is its own binary: they must not leak into the
//! other tests, which expect a workspace without a settings row to have no models.

use sqlx::PgPool;
use utopia_core::models::ModelDefaults;
use utopia_store::{kbs, settings};
use uuid::Uuid;

#[tokio::test]
async fn a_workspace_with_no_settings_row_reads_the_default_gemini_models_and_its_base_is_ready_to_chat(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    settings::install_model_defaults(ModelDefaults {
        chat_base_url: Some(
            "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi"
                .into(),
        ),
        chat_model: Some("google/gemini-3-flash-preview".into()),
        embed_base_url: Some(
            "https://aiplatform.googleapis.com/v1/projects/p/locations/global".into(),
        ),
        embed_model: Some("google/gemini-embedding-001".into()),
        embed_dim: Some(3072),
    });
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','model-defaults');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','model-defaults');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','model-defaults');"
    ))
    .execute(&pool)
    .await?;

    let read = settings::get(&pool, ws).await?;
    let ready = kbs::readiness(&pool, kb).await?.has_chat_model;

    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    assert_eq!(
        read.map(|s| (
            s.chat_base_url,
            s.chat_api_key,
            s.chat_model,
            s.embed_base_url,
            s.embed_api_key,
            s.embed_model,
            s.embed_dim
        )),
        Some((
            Some(
                "https://aiplatform.googleapis.com/v1/projects/p/locations/global/endpoints/openapi"
                    .to_string()
            ),
            None,
            Some("google/gemini-3-flash-preview".to_string()),
            Some("https://aiplatform.googleapis.com/v1/projects/p/locations/global".to_string()),
            None,
            Some("google/gemini-embedding-001".to_string()),
            Some(3072)
        ))
    );
    assert!(ready);
    Ok(())
}
