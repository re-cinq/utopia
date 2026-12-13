//! RC-071 decision 1: the vector a base already stored for a name is found by the name's exact text.
//! Skipped without `UTOPIA_DATABASE_URL`.

use std::collections::HashMap;

use sqlx::PgPool;
use utopia_store::{name_vectors, names};
use uuid::Uuid;

async fn base(pool: &PgPool, org: Uuid) -> anyhow::Result<Uuid> {
    let (ws, kb) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO workspaces (id, org_id, name) VALUES ('{ws}', '{org}', 'stored');
         INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ('{kb}', '{ws}', 'stored');"
    ))
    .execute(pool)
    .await?;
    Ok(kb)
}

async fn named(
    pool: &PgPool,
    kb: Uuid,
    name: &str,
    vector: Option<Vec<f32>>,
) -> anyhow::Result<()> {
    let entity = Uuid::now_v7();
    sqlx::query("INSERT INTO entities (id, kb_id, canonical_name) VALUES ($1, $2, $3)")
        .bind(entity)
        .bind(kb)
        .bind(name)
        .execute(pool)
        .await?;
    let fact = names::record(pool, kb, entity, name, None, None)
        .await?
        .expect("a named entity gets a name fact");
    if let Some(vector) = vector {
        name_vectors::set(pool, kb, &[(fact, entity, vector)]).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_stored_vector_is_found_by_its_exact_name_text() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let org = Uuid::now_v7();
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'stored')")
        .bind(org)
        .execute(&pool)
        .await?;

    let run = async {
        let (kb, other_kb) = (base(&pool, org).await?, base(&pool, org).await?);
        named(&pool, kb, "MongoDB snapshots", Some(vec![1.0, 0.0, 0.0])).await?;
        named(&pool, kb, "Range reader", Some(vec![0.0, 1.0, 0.0])).await?;
        named(&pool, kb, "Plain name", None).await?;
        named(&pool, other_kb, "Range reader", Some(vec![0.0, 0.0, 1.0])).await?;

        let asked: Vec<String> = [
            "MongoDB snapshots",
            "mongodb snapshots",
            "Range reader",
            "Plain name",
            "Unknown",
        ]
        .map(String::from)
        .to_vec();
        let found = name_vectors::stored_for(&pool, kb, &asked, Some(3)).await?;

        assert_eq!(
            found,
            HashMap::from([
                ("MongoDB snapshots".to_string(), vec![1.0, 0.0, 0.0]),
                ("Range reader".to_string(), vec![0.0, 1.0, 0.0]),
            ])
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;

    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}
