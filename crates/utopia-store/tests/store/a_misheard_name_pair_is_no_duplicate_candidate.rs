//! RC-069 decision 4: a pair already settled at extraction (a glossary heard-as word against its term) is not queued for duplicates review by the name-vector channel.
//! Skipped without `UTOPIA_DATABASE_URL`.

use sqlx::PgPool;
use utopia_extract::GlossaryEntry;
use utopia_store::names::{record, NameSource};
use utopia_store::resolution::resolve_mention;
use utopia_store::{glossary, name_vectors};
use uuid::Uuid;

#[tokio::test]
async fn laura_gets_no_proposal_against_lore_when_the_glossary_hears_lore_as_laura(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let [org, ws, kb, test, lore, document, chunk] = std::array::from_fn(|_| Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations (id, name) VALUES ('{org}', 'misheard-pair');
         INSERT INTO workspaces (id, org_id, name) VALUES ('{ws}', '{org}', 'misheard-pair');
         INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ('{kb}', '{ws}', 'misheard-pair');
         INSERT INTO entity_types (id, kb_id, key, label) VALUES ('{test}', '{kb}', 'test', 'Test');
         INSERT INTO entities (id, kb_id, type_id, canonical_name, profile_embedding, profile_n)
           VALUES ('{lore}', '{kb}', '{test}', 'Lore', '[1,0,0]'::vector, 1);
         INSERT INTO documents (id, kb_id, filename, sha256) VALUES ('{document}', '{kb}', 'd', '{document}');
         INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES ('{chunk}', '{kb}', '{document}', 0, 'text');"
    ))
    .execute(&pool)
    .await?;

    let run = async {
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
        let lore_name = record(
            &pool,
            kb,
            lore,
            "Lore",
            Some(NameSource {
                chunk_id: chunk,
                quote: "Lore",
            }),
            None,
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("no name fact"))?;
        name_vectors::set(&pool, kb, &[(lore_name, lore, vec![1.0, 0.0, 0.0])]).await?;

        let mention = resolve_mention(
            &pool,
            kb,
            Some(test),
            "Laura",
            None,
            Some(&[1.0, 0.0, 0.0]),
            None,
            &[],
        )
        .await?;

        let proposed: Vec<Uuid> = mention
            .reviews
            .iter()
            .filter(|review| review.reason.starts_with("name_vector|"))
            .map(|review| review.other_id)
            .collect();
        assert_eq!(proposed, Vec::<Uuid>::new());
        anyhow::Ok(())
    }
    .await;

    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}
