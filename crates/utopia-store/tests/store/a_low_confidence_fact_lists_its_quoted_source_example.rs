//! The Low confidence tier shows the sentence a fact was read from, not just a bare quote.

use sqlx::PgPool;
use utopia_core::models::NameEvidence;
use utopia_store::graph;
use uuid::Uuid;

#[tokio::test]
async fn lists_the_quoted_adr_example_for_a_fact_at_confidence_0_2() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, ws, kb, entity, fact, document, chunk) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'low-confidence-example-test')")
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'low-confidence-example-test')",
    )
    .bind(ws)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'low-confidence-example-test')")
        .bind(kb)
        .bind(ws)
        .execute(&pool)
        .await?;

    let run = async {
        let quote = "The ADRs are mostly about how we run on Azure.";
        sqlx::query("INSERT INTO entities (id, kb_id, canonical_name) VALUES ($1, $2, 'ADRs')")
            .bind(entity)
            .bind(kb)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence) VALUES ($1, $2, $3, $3, 0.2)",
        )
        .bind(fact)
        .bind(kb)
        .bind(entity)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO documents (id, kb_id, filename, sha256) VALUES ($1, $2, 'adr.md', $1::text)",
        )
        .bind(document)
        .bind(kb)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES ($1, $2, $3, 0, $4)",
        )
        .bind(chunk)
        .bind(kb)
        .bind(document)
        .bind(quote)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO fact_evidence (fact_id, chunk_id, quote, document_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(fact)
        .bind(chunk)
        .bind(quote)
        .bind(document)
        .execute(&pool)
        .await?;

        let items = graph::low_confidence_facts(&pool, kb, 0.5, 10, 0).await?;
        let item = items.iter().find(|item| item.id == fact);

        assert_eq!(
            item.and_then(|item| item.example.clone()),
            Some(NameEvidence {
                quote: quote.into(),
                filename: "adr.md".into(),
                document_id: document,
                chunk_id: chunk,
            })
        );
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
