//! A person merging "Laura" with "Lore" as Lore and ticking that Laura is a mishearing adds Laura to Lore's glossary entry and drops it as a name.

use sqlx::PgPool;
use utopia_extract::GlossaryEntry;
use utopia_store::resolution::{self, Misheard, ReviewDecision, ReviewVerdict};
use utopia_store::{glossary, names};
use uuid::Uuid;

struct Pair {
    org: Uuid,
    kb: Uuid,
    review: Uuid,
    user: Uuid,
}

async fn seed_laura_and_lore(pool: &PgPool) -> anyhow::Result<(Pair, Uuid)> {
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'merge-glossary-test')")
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'merge-glossary-test')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'merge-glossary-test')",
    )
    .bind(kb)
    .bind(ws)
    .execute(pool)
    .await?;
    let (laura, lore, user) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO users (id, org_id, email, display_name, password_hash)
         VALUES ($1, $2, $3, 'Reviewer', 'x')",
    )
    .bind(user)
    .bind(org)
    .bind(format!("{user}@merge-glossary.test"))
    .execute(pool)
    .await?;
    for (id, name) in [(laura, "Laura"), (lore, "Lore")] {
        sqlx::query("INSERT INTO entities (id, kb_id, canonical_name) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(kb)
            .bind(name)
            .execute(pool)
            .await?;
    }
    for name in ["Laura", "Lawra", "Lara"] {
        names::record(pool, kb, laura, name, None, None).await?;
    }
    names::record(pool, kb, lore, "Lore", None, None).await?;
    let review = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO resolution_reviews (id, kb_id, left_id, right_id, stage, status, score, reason)
         VALUES ($1, $2, $3, $4, 'human', 'pending', 0.8, 'namesake')",
    )
    .bind(review)
    .bind(kb)
    .bind(laura)
    .bind(lore)
    .execute(pool)
    .await?;
    Ok((
        Pair {
            org,
            kb,
            review,
            user,
        },
        laura,
    ))
}

async fn clean_up(pool: &PgPool, pair: &Pair) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM knowledge_bases WHERE id = $1")
        .bind(pair.kb)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(pair.org)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
async fn merging_laura_as_lore_marked_misheard_lists_laura_under_lore_and_drops_the_alias_laura(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (pair, laura) = seed_laura_and_lore(&pool).await?;

    let run = async {
        let decision = ReviewDecision {
            verdict: ReviewVerdict::Merge {
                name: Some("Lore".into()),
                misheard: Some(Misheard {
                    note: Some("re-cinq's software factory platform".into()),
                }),
            },
            user_id: pair.user,
            rationale: None,
        };
        resolution::decide_review(&pool, pair.kb, pair.review, &decision).await?;

        let entries = glossary::list(&pool, pair.kb).await?;
        let mut known_as: Vec<String> = names::for_entity(&pool, pair.kb, laura, None)
            .await?
            .into_iter()
            .map(|view| view.name)
            .collect();
        known_as.sort();
        assert_eq!(
            entries,
            vec![GlossaryEntry {
                term: "Lore".into(),
                note: "re-cinq's software factory platform".into(),
                heard_as: vec!["Laura".into()],
            }]
        );
        assert_eq!(known_as, vec!["Lara", "Lawra", "Lore"]);
        anyhow::Ok(())
    }
    .await;

    clean_up(&pool, &pair).await?;
    run
}
