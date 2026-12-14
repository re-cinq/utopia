//! A phrase card on the Review page shows the sentence each example statement was read from.
use sqlx::PgPool;
use utopia_core::models::NameEvidence;
use utopia_store::alignment_queue::{self, AlignmentExample, AlignmentItem};
use utopia_store::graph;
use uuid::Uuid;

const SENTENCE: &str = "The ADRs are mostly about how we run on Azure.";
const STATEMENT: &str = "ADRs —is about→ Azure";

struct Seeded {
    kb: Uuid,
    fact: Uuid,
    document: Uuid,
    chunk: Uuid,
    topic: Uuid,
    platform: Uuid,
}

impl Seeded {
    fn source(&self) -> NameEvidence {
        NameEvidence {
            quote: SENTENCE.into(),
            filename: "adr.md".into(),
            document_id: self.document,
            chunk_id: self.chunk,
        }
    }
}

/// Seeds a KB holding the open statement "ADRs is about Azure", read from SENTENCE, runs the body, then removes the org.
async fn with_seeded_kb<F, Fut>(body: F) -> anyhow::Result<()>
where
    F: FnOnce(PgPool, Seeded) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    utopia_store::db::migrate(&pool).await?;
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (document, chunk) = (Uuid::now_v7(), Uuid::now_v7());
    let (topic, platform) = (Uuid::now_v7(), Uuid::now_v7());
    let (adrs, azure) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'phrase-card-source')")
        .bind(org)
        .execute(&pool)
        .await?;
    let run = async {
        sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'phrase-card-source')")
            .bind(ws)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'phrase-card-source')",
        )
        .bind(kb)
        .bind(ws)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO entity_types (id, kb_id, key, label) VALUES
                 ($1, $3, 'document', 'Document'), ($2, $3, 'platform', 'Platform')",
        )
        .bind(topic)
        .bind(platform)
        .bind(kb)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO entities (id, kb_id, type_id, canonical_name) VALUES
                 ($1, $3, $4, 'ADRs'), ($2, $3, $5, 'Azure')",
        )
        .bind(adrs)
        .bind(azure)
        .bind(kb)
        .bind(topic)
        .bind(platform)
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO documents (id, kb_id, filename, sha256) VALUES ($1, $2, 'adr.md', 'adr-sha')")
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
        let (fact, _) = graph::insert_open_statement(
            &pool,
            kb,
            adrs,
            "is about",
            graph::FactObject::Entity(azure),
            None,
            1.0,
        )
        .await?;
        graph::add_evidence_located(&pool, fact, chunk, Some(SENTENCE), None, None).await?;
        body(
            pool.clone(),
            Seeded { kb, fact, document, chunk, topic, platform },
        )
        .await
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
async fn an_undecided_phrase_lists_its_statement_with_the_sentence_it_came_from(
) -> anyhow::Result<()> {
    with_seeded_kb(|pool, seeded| async move {
        sqlx::query(
            "INSERT INTO phrase_bindings
                 (id, kb_id, phrase, subject_type_id, object_type_id, object_is_value, status, statement_count)
             VALUES ($1, $2, 'is about', $3, $4, false, 'undecided', 1)",
        )
        .bind(Uuid::now_v7())
        .bind(seeded.kb)
        .bind(seeded.topic)
        .bind(seeded.platform)
        .execute(&pool)
        .await?;

        let items = alignment_queue::list(&pool, seeded.kb, 10, 0).await?;
        let examples = items
            .into_iter()
            .find_map(|item| match item {
                AlignmentItem::Phrase { examples, .. } => Some(examples),
                _ => None,
            })
            .ok_or_else(|| anyhow::anyhow!("no phrase item listed"))?;
        assert_eq!(
            examples,
            vec![AlignmentExample {
                statement: STATEMENT.into(),
                source: Some(seeded.source()),
            }]
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_proposed_phrase_rule_lists_its_statement_with_the_sentence_it_came_from(
) -> anyhow::Result<()> {
    with_seeded_kb(|pool, seeded| async move {
        let property = Uuid::now_v7();
        sqlx::query("INSERT INTO relation_types (id, kb_id, key, label) VALUES ($1, $2, 'hosted_on', 'hosted on')")
            .bind(property)
            .bind(seeded.kb)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO implication_rules
                 (id, kb_id, trigger, phrase, subject_type_id, object_type_id, object_is_value,
                  conclude_property_id, status, statement_count)
             VALUES ($1, $2, 'phrase', 'is about', $3, $4, false, $5, 'proposed', 1)",
        )
        .bind(Uuid::now_v7())
        .bind(seeded.kb)
        .bind(seeded.topic)
        .bind(seeded.platform)
        .bind(property)
        .execute(&pool)
        .await?;

        let items = alignment_queue::list(&pool, seeded.kb, 10, 0).await?;
        let examples = items
            .into_iter()
            .find_map(|item| match item {
                AlignmentItem::Rule { examples, .. } => Some(examples),
                _ => None,
            })
            .ok_or_else(|| anyhow::anyhow!("no rule item listed"))?;
        assert_eq!(
            examples,
            vec![AlignmentExample {
                statement: STATEMENT.into(),
                source: Some(seeded.source()),
            }]
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_undecided_phrase_keeps_its_stored_statement_without_source_when_no_live_statement_is_left(
) -> anyhow::Result<()> {
    with_seeded_kb(|pool, seeded| async move {
        sqlx::query("UPDATE facts SET invalidated_at = now() WHERE id = $1")
            .bind(seeded.fact)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO phrase_bindings
                 (id, kb_id, phrase, subject_type_id, object_type_id, object_is_value, status, statement_count, examples)
             VALUES ($1, $2, 'is about', $3, $4, false, 'undecided', 1, ARRAY[$5])",
        )
        .bind(Uuid::now_v7())
        .bind(seeded.kb)
        .bind(seeded.topic)
        .bind(seeded.platform)
        .bind(STATEMENT)
        .execute(&pool)
        .await?;

        let items = alignment_queue::list(&pool, seeded.kb, 10, 0).await?;
        let examples = items
            .into_iter()
            .find_map(|item| match item {
                AlignmentItem::Phrase { examples, .. } => Some(examples),
                _ => None,
            })
            .ok_or_else(|| anyhow::anyhow!("no phrase item listed"))?;
        assert_eq!(
            examples,
            vec![AlignmentExample {
                statement: STATEMENT.into(),
                source: None,
            }]
        );
        Ok(())
    })
    .await
}
