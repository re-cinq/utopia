//! An alias recorded before the glossary listed it as a mishearing (RC-069) no longer recalls the entity it was recorded on.

use sqlx::PgPool;
use utopia_extract::GlossaryEntry;
use utopia_store::{glossary, names, resolution};
use uuid::Uuid;

#[tokio::test]
async fn a_mention_laura_does_not_attach_to_lore_whose_old_alias_laura_the_glossary_lists(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, ws, kb, person) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'old-alias-test')")
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'old-alias-test')")
        .bind(ws)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'old-alias-test')",
    )
    .bind(kb)
    .bind(ws)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO entity_types (id, kb_id, key, label) VALUES ($1, $2, 'person', 'Person')",
    )
    .bind(person)
    .bind(kb)
    .execute(&pool)
    .await?;

    let run = async {
        let lore =
            resolution::resolve_mention(&pool, kb, Some(person), "Lore", None, None, None, &[])
                .await?
                .entity_id;
        names::record(&pool, kb, lore, "Laura", None, None).await?;
        glossary::save(
            &pool,
            kb,
            &GlossaryEntry {
                term: "Lore".into(),
                note: "the platform".into(),
                heard_as: vec!["Laura".into()],
            },
        )
        .await?;

        let mention =
            resolution::resolve_mention(&pool, kb, Some(person), "Laura", None, None, None, &[])
                .await?;

        assert_ne!(mention.entity_id, lore);
        anyhow::Ok(())
    }
    .await;

    sqlx::query("DELETE FROM knowledge_bases WHERE id = $1")
        .bind(kb)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}
