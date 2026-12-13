//! A person merging "Laura" (the bigger side, a mishearing) with "Lore" picks "Lore" as the name; the larger side survives under it.

use sqlx::PgPool;
use utopia_store::names;
use utopia_store::resolution::{self, ReviewDecision, ReviewVerdict};
use uuid::Uuid;

struct Pair {
    org: Uuid,
    kb: Uuid,
    review: Uuid,
    user: Uuid,
}

async fn seed_laura_and_lore(pool: &PgPool) -> anyhow::Result<(Pair, Uuid)> {
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("INSERT INTO organizations (id, name) VALUES ($1, 'merge-name-test')")
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES ($1, $2, 'merge-name-test')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES ($1, $2, 'merge-name-test')",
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
    .bind(format!("{user}@merge-name.test"))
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
async fn merging_the_bigger_laura_with_lore_named_lore_leaves_one_entity_called_lore(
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
                misheard: None,
            },
            user_id: pair.user,
            rationale: None,
        };
        resolution::decide_review(&pool, pair.kb, pair.review, &decision).await?;

        let live: Vec<(String,)> = sqlx::query_as(
            "SELECT canonical_name FROM entities WHERE kb_id = $1 AND merged_into IS NULL",
        )
        .bind(pair.kb)
        .fetch_all(&pool)
        .await?;
        let mut known_as: Vec<String> = names::for_entity(&pool, pair.kb, laura, None)
            .await?
            .into_iter()
            .map(|view| view.name)
            .collect();
        known_as.sort();
        assert_eq!(live, vec![("Lore".to_string(),)]);
        assert_eq!(known_as, vec!["Lara", "Laura", "Lawra", "Lore"]);
        anyhow::Ok(())
    }
    .await;

    clean_up(&pool, &pair).await?;
    run
}

#[tokio::test]
async fn merging_laura_with_lore_named_lorem_is_refused_and_leaves_both_live_and_pending(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = PgPool::connect(&url).await?;
    let (pair, _) = seed_laura_and_lore(&pool).await?;

    let run = async {
        let decision = ReviewDecision {
            verdict: ReviewVerdict::Merge {
                name: Some("Lorem".into()),
                misheard: None,
            },
            user_id: pair.user,
            rationale: None,
        };
        let outcome = resolution::decide_review(&pool, pair.kb, pair.review, &decision).await;

        let mut live: Vec<String> = sqlx::query_scalar(
            "SELECT canonical_name FROM entities WHERE kb_id = $1 AND merged_into IS NULL",
        )
        .bind(pair.kb)
        .fetch_all(&pool)
        .await?;
        live.sort();
        let status: String =
            sqlx::query_scalar("SELECT status FROM resolution_reviews WHERE id = $1")
                .bind(pair.review)
                .fetch_one(&pool)
                .await?;
        assert!(
            matches!(
                outcome,
                Err(utopia_core::AppError::Invalid {
                    code: "review_name_unknown",
                    ..
                })
            ),
            "{outcome:?}"
        );
        assert_eq!(
            (live, status),
            (
                vec!["Laura".to_string(), "Lore".to_string()],
                "pending".to_string()
            )
        );
        anyhow::Ok(())
    }
    .await;

    clean_up(&pool, &pair).await?;
    run
}
