//! A kind-word card on the Review page shows the sentence each example name was read from.
use sqlx::PgPool;
use utopia_core::models::NameEvidence;
use utopia_store::alignment_queue::{self, AlignmentItem, KindWordExample};
use utopia_store::graph::{self, FactObject};
use uuid::Uuid;

const SENTENCE: &str = "We run on Azure for everything.";

/// Seeds a KB holding "Azure", a "cloud platform" with no class yet, read from SENTENCE, runs the body, then removes the org.
async fn with_seeded_kb<F, Fut>(body: F) -> anyhow::Result<()>
where
    F: FnOnce(PgPool, Uuid, NameEvidence) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    utopia_store::db::migrate(&pool).await?;
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (document, chunk, azure) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'kind-word-card-source')")
        .bind(org)
        .execute(&pool)
        .await?;
    let run = async {
        sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'kind-word-card-source')")
            .bind(ws)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'kind-word-card-source')",
        )
        .bind(kb)
        .bind(ws)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO entities (id, kb_id, canonical_name, specific_type)
             VALUES ($1, $2, 'Azure', 'cloud platform')",
        )
        .bind(azure)
        .bind(kb)
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO documents (id, kb_id, filename, sha256) VALUES ($1, $2, 'infra.md', 'infra-sha')")
            .bind(document)
            .bind(kb)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES ($1, $2, $3, 0, $4)")
            .bind(chunk)
            .bind(kb)
            .bind(document)
            .bind(SENTENCE)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO type_bindings (id, kb_id, kind_word, words, status)
             VALUES ($1, $2, 'cloud platform', ARRAY['cloud platform'], 'undecided')",
        )
        .bind(Uuid::now_v7())
        .bind(kb)
        .execute(&pool)
        .await?;
        let (fact, _) = graph::insert_open_statement(
            &pool,
            kb,
            azure,
            "is used for",
            FactObject::Value(&serde_json::json!({ "value": "everything" })),
            None,
            1.0,
        )
        .await?;
        graph::add_evidence_located(&pool, fact, chunk, Some(SENTENCE), None, None).await?;
        let source = NameEvidence {
            quote: SENTENCE.into(),
            filename: "infra.md".into(),
            document_id: document,
            chunk_id: chunk,
        };
        body(pool.clone(), kb, source).await
    }
    .await;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    run
}

#[tokio::test]
async fn an_undecided_kind_word_lists_each_name_with_the_sentence_it_came_from(
) -> anyhow::Result<()> {
    with_seeded_kb(|pool, kb, source| async move {
        let items = alignment_queue::list(&pool, kb, 10, 0).await?;
        let examples = items
            .into_iter()
            .find_map(|item| match item {
                AlignmentItem::KindWord { examples, .. } => Some(examples),
                _ => None,
            })
            .ok_or_else(|| anyhow::anyhow!("no kind word item listed"))?;
        assert_eq!(
            examples,
            vec![KindWordExample {
                name: "Azure".into(),
                source: Some(source),
            }]
        );
        Ok(())
    })
    .await
}
