//! A base's glossary of what speech-to-text mishears (RC-069 decision 1).

use std::collections::HashSet;

use sqlx::PgPool;
use utopia_core::AppResult;
use utopia_extract::GlossaryEntry;
use uuid::Uuid;

/// Saves an entry; a term already there in any case is updated and takes the new spelling.
pub async fn save(pool: &PgPool, kb_id: Uuid, entry: &GlossaryEntry) -> AppResult<Uuid> {
    let heard_as: Vec<&str> = entry
        .heard_as
        .iter()
        .map(|word| word.trim())
        .filter(|word| !word.is_empty())
        .collect();
    let (id,) = sqlx::query_as(
        "INSERT INTO glossary_terms (id, kb_id, term, note, heard_as)
         VALUES ($1, $2, btrim($3), btrim($4), $5)
         ON CONFLICT (kb_id, lower(term)) DO UPDATE
         SET term = EXCLUDED.term, note = EXCLUDED.note, heard_as = EXCLUDED.heard_as, updated_at = now()
         RETURNING id",
    )
    .bind(Uuid::now_v7())
    .bind(kb_id)
    .bind(&entry.term)
    .bind(&entry.note)
    .bind(&heard_as)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

/// The base's entries, ordered by term without regard to case.
pub async fn list(pool: &PgPool, kb_id: Uuid) -> AppResult<Vec<GlossaryEntry>> {
    let rows: Vec<(String, String, Vec<String>)> = sqlx::query_as(
        "SELECT term, note, heard_as FROM glossary_terms WHERE kb_id = $1 ORDER BY lower(term)",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(term, note, heard_as)| GlossaryEntry { term, note, heard_as })
        .collect())
}

/// Whether `name` is a word the base's glossary says speech-to-text mishears, and not the entry's own term or the entity's own name.
pub(crate) async fn is_misheard_alias(
    pool: &PgPool,
    kb_id: Uuid,
    entity_id: Uuid,
    name: &str,
) -> AppResult<bool> {
    let (is_misheard,): (bool,) = sqlx::query_as(
        "SELECT EXISTS (
             SELECT 1 FROM glossary_terms g, entities e
             WHERE g.kb_id = $1 AND e.id = $2
               AND EXISTS (SELECT 1 FROM unnest(g.heard_as) h WHERE lower(h) = lower($3))
               AND lower(g.term) <> lower($3) AND lower(e.canonical_name) <> lower($3))",
    )
    .bind(kb_id)
    .bind(entity_id)
    .bind(name)
    .fetch_one(pool)
    .await?;
    Ok(is_misheard)
}

/// The lowercase names the glossary pairs with `name`, in either direction: the terms that hear it, and the words heard for it as a term.
pub(crate) async fn misheard_partners(
    pool: &PgPool,
    kb_id: Uuid,
    name: &str,
) -> AppResult<HashSet<String>> {
    let partners: Vec<(String,)> = sqlx::query_as(
        "SELECT lower(g.term) FROM glossary_terms g
          WHERE g.kb_id = $1 AND EXISTS (SELECT 1 FROM unnest(g.heard_as) h WHERE lower(h) = lower($2))
         UNION
         SELECT lower(h) FROM glossary_terms g, unnest(g.heard_as) h
          WHERE g.kb_id = $1 AND lower(g.term) = lower($2)",
    )
    .bind(kb_id)
    .bind(name)
    .fetch_all(pool)
    .await?;
    Ok(partners.into_iter().map(|(partner,)| partner).collect())
}
