//! A base's glossary of what speech-to-text mishears (RC-069): entries are saved, read back by term, and saving a term again in other case updates it.

use sqlx::PgPool;
use utopia_extract::GlossaryEntry;
use utopia_store::glossary;
use uuid::Uuid;

async fn seed_kb(pool: &PgPool, org: Uuid) -> anyhow::Result<Uuid> {
    let (ws, kb) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'glossary-test')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'glossary-test')",
    )
    .bind(kb)
    .bind(ws)
    .execute(pool)
    .await?;
    Ok(kb)
}

fn entry(term: &str, note: &str, heard_as: &[&str]) -> GlossaryEntry {
    GlossaryEntry {
        term: term.into(),
        note: note.into(),
        heard_as: heard_as.iter().map(|word| word.to_string()).collect(),
    }
}

#[tokio::test]
async fn saving_lore_again_in_lower_case_updates_its_entry_and_takes_the_new_spelling(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let org = Uuid::now_v7();
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'glossary-test')")
        .bind(org)
        .execute(&pool)
        .await?;
    let kb = seed_kb(&pool, org).await?;
    let other_kb = seed_kb(&pool, org).await?;

    let run = async {
        let platform_note = "re-cinq's software factory platform";
        glossary::save(
            &pool,
            kb,
            &entry("Lore", platform_note, &["Laura", "Lord", "law"]),
        )
        .await?;
        glossary::save(
            &pool,
            kb,
            &entry("Loredana Moanga", "a person on the team", &["Laurana"]),
        )
        .await?;
        glossary::save(
            &pool,
            other_kb,
            &entry("Zed", "another base's term", &["said"]),
        )
        .await?;
        glossary::save(
            &pool,
            kb,
            &entry("lore", platform_note, &["Laura", "Lord", "law", "lower"]),
        )
        .await?;

        let listed = glossary::list(&pool, kb).await?;

        assert_eq!(
            listed,
            vec![
                entry("lore", platform_note, &["Laura", "Lord", "law", "lower"]),
                entry("Loredana Moanga", "a person on the team", &["Laurana"]),
            ]
        );
        anyhow::Ok(())
    }
    .await;

    sqlx::query("DELETE FROM knowledge_bases WHERE id = ANY($1)")
        .bind(vec![kb, other_kb])
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}
