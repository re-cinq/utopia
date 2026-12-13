//! A base's glossary of what speech-to-text mishears (RC-069 decision 1).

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
