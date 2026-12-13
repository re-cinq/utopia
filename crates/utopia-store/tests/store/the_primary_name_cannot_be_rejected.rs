//! Rejecting a mishearing such as "law" drops that alias; rejecting the fact that holds the entity's primary name is refused, so the display name keeps a name fact behind it.

use sqlx::PgPool;
use utopia_store::{graph, names};
use uuid::Uuid;

async fn seed_lore_also_heard_as_law(pool: &PgPool) -> anyhow::Result<(Uuid, Uuid, Uuid)> {
    let (org, ws, kb, lore) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'primary-name-test')")
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'primary-name-test')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'primary-name-test')",
    )
    .bind(kb)
    .bind(ws)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO entities (id, kb_id, canonical_name) VALUES ($1, $2, 'Lore')")
        .bind(lore)
        .bind(kb)
        .execute(pool)
        .await?;
    for name in ["Lore", "law"] {
        names::record(pool, kb, lore, name, None, None).await?;
    }
    Ok((org, kb, lore))
}

async fn name_fact(pool: &PgPool, kb: Uuid, entity: Uuid, name: &str) -> anyhow::Result<Uuid> {
    let views = names::for_entity(pool, kb, entity, None).await?;
    let view = views.into_iter().find(|view| view.name == name);
    Ok(view.expect("the seeded name is live").fact_id)
}

#[tokio::test]
async fn rejecting_the_fact_holding_lore_is_refused_while_rejecting_law_drops_it(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, kb, lore) = seed_lore_also_heard_as_law(&pool).await?;

    let run = async {
        let primary = name_fact(&pool, kb, lore, "Lore").await?;
        let alias = name_fact(&pool, kb, lore, "law").await?;

        let primary_outcome = graph::reject_fact(&pool, kb, primary).await;
        let alias_outcome = graph::reject_fact(&pool, kb, alias).await;

        let live: Vec<String> = names::for_entity(&pool, kb, lore, None)
            .await?
            .into_iter()
            .map(|view| view.name)
            .collect();
        assert!(
            matches!(
                primary_outcome,
                Err(utopia_core::AppError::Invalid {
                    code: "primary_name_kept",
                    ..
                })
            ),
            "{primary_outcome:?}"
        );
        assert!(alias_outcome.is_ok(), "{alias_outcome:?}");
        assert_eq!(live, vec!["Lore"]);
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
