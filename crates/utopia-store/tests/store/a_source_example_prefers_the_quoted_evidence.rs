//! A card shows one source sentence per fact, and an evidence row that quotes something beats one that does not.

use sqlx::PgPool;
use utopia_core::models::NameEvidence;
use utopia_store::names;
use uuid::Uuid;

async fn chunk_of(
    pool: &PgPool,
    kb: Uuid,
    filename: &str,
    text: &str,
) -> anyhow::Result<(Uuid, Uuid)> {
    let (document, chunk) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO documents (id, kb_id, filename, sha256) VALUES ($1, $2, $3, $1::text)",
    )
    .bind(document)
    .bind(kb)
    .bind(filename)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES ($1, $2, $3, 0, $4)",
    )
    .bind(chunk)
    .bind(kb)
    .bind(document)
    .bind(text)
    .execute(pool)
    .await?;
    Ok((document, chunk))
}

async fn evidence(
    pool: &PgPool,
    fact: Uuid,
    document: Uuid,
    chunk: Uuid,
    quote: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO fact_evidence (fact_id, chunk_id, quote, document_id) VALUES ($1, $2, $3, $4)",
    )
    .bind(fact)
    .bind(chunk)
    .bind(quote)
    .bind(document)
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
async fn returns_the_quoted_evidence_over_a_chunk_with_no_quote() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (org, ws, kb, entity, fact) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'source-example-test')")
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'source-example-test')")
        .bind(ws)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'source-example-test')")
        .bind(kb)
        .bind(ws)
        .execute(&pool)
        .await?;

    let run = async {
        sqlx::query("INSERT INTO entities (id, kb_id, canonical_name) VALUES ($1, $2, 'ADRs')")
            .bind(entity)
            .bind(kb)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO facts (id, kb_id, subject_id, object_id) VALUES ($1, $2, $3, $3)")
            .bind(fact)
            .bind(kb)
            .bind(entity)
            .execute(&pool)
            .await?;
        let quote = "The ADRs are mostly about how we run on Azure.";
        let (bare_doc, bare_chunk) = chunk_of(&pool, kb, "notes.md", "Some other text.").await?;
        let (quoted_doc, quoted_chunk) = chunk_of(&pool, kb, "adr.md", quote).await?;
        evidence(&pool, fact, bare_doc, bare_chunk, None).await?;
        evidence(&pool, fact, quoted_doc, quoted_chunk, Some(quote)).await?;

        let examples = names::source_examples_for_facts(&pool, &[fact]).await?;

        assert_eq!(
            examples.get(&fact),
            Some(&NameEvidence {
                quote: quote.into(),
                filename: "adr.md".into(),
                document_id: quoted_doc,
                chunk_id: quoted_chunk,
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
