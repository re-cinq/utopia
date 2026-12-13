//! A word the glossary says speech-to-text hears for a term (RC-069 decision 3) is never recorded as an alias of another entity,
//! yet it stays the name of an entity that is called that.

use sqlx::PgPool;
use utopia_extract::GlossaryEntry;
use utopia_store::{glossary, names, resolution};
use uuid::Uuid;

fn entry(term: &str, note: &str, heard_as: &[&str]) -> GlossaryEntry {
    GlossaryEntry {
        term: term.into(),
        note: note.into(),
        heard_as: heard_as.iter().map(|word| word.to_string()).collect(),
    }
}

async fn names_of(pool: &PgPool, kb: Uuid, entity: Uuid) -> anyhow::Result<Vec<String>> {
    let mut listed: Vec<String> = names::for_entity(pool, kb, entity, None)
        .await?
        .into_iter()
        .map(|view| view.name)
        .collect();
    listed.sort();
    Ok(listed)
}

#[tokio::test]
async fn a_heard_as_word_is_dropped_as_an_alias_but_kept_as_a_name_of_its_own() -> anyhow::Result<()>
{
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
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'misheard-test')")
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'misheard-test')")
        .bind(ws)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'misheard-test')",
    )
    .bind(kb)
    .bind(ws)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO entity_types (id, kb_id, key, label) VALUES ($1, $2, 'person', 'Person')")
        .bind(person)
        .bind(kb)
        .execute(&pool)
        .await?;

    let run = async {
        glossary::save(
            &pool,
            kb,
            &entry("Lore", "the platform", &["Laura", "Lord", "law"]),
        )
        .await?;
        glossary::save(
            &pool,
            kb,
            &entry("Loredana Moanga", "a person on the team", &["Laurana"]),
        )
        .await?;
        let mut entities = Vec::new();
        for name in ["Loredana Moanga", "Lore", "Laura"] {
            let mention =
                resolution::resolve_mention(&pool, kb, Some(person), name, None, None, None, &[])
                    .await?;
            entities.push(mention.entity_id);
        }
        let [loredana, lore, laura] = entities[..] else {
            anyhow::bail!("three mentions make three entities");
        };

        let dropped_on_loredana = names::record(&pool, kb, loredana, "Laura", None, None).await?;
        names::record(&pool, kb, lore, "LAURA", None, None).await?;
        names::record(&pool, kb, laura, "Laura", None, None).await?;
        names::record(&pool, kb, lore, "Lore", None, None).await?;

        assert_eq!(
            (
                dropped_on_loredana,
                names_of(&pool, kb, loredana).await?,
                names_of(&pool, kb, lore).await?,
                names_of(&pool, kb, laura).await?,
            ),
            (
                None,
                vec!["Loredana Moanga".to_string()],
                vec!["Lore".to_string()],
                vec!["Laura".to_string()],
            )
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
