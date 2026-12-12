use crate::jobs::EXTRACTION_KINDS;
use chrono::{DateTime, Utc};
use pgvector::Vector;
use serde::Serialize;
use sqlx::{PgPool, Postgres, Transaction};
use utopia_core::models::{ChunkView, Document, DocumentPage, SourcedChunk};
use utopia_core::{AppError, AppResult};
use utopia_ingest::ChunkPiece;
use uuid::Uuid;

#[allow(clippy::too_many_arguments)]
pub async fn create(
    pool: &PgPool,
    kb_id: Uuid,
    filename: &str,
    mime: &str,
    size_bytes: i64,
    sha256: &str,
    source_id: Option<Uuid>,
    doc_time: Option<chrono::DateTime<chrono::Utc>>,
    external_key: Option<&str>,
) -> AppResult<Document> {
    create_with_time_source(
        pool,
        kb_id,
        filename,
        mime,
        size_bytes,
        sha256,
        source_id,
        doc_time,
        "source",
        external_key,
    )
    .await
}

/// Body detection only applies to file uploads; dates from JSON ingest and sync still use the original source semantics.
#[allow(clippy::too_many_arguments)]
pub async fn create_from_upload(
    pool: &PgPool,
    kb_id: Uuid,
    filename: &str,
    mime: &str,
    size_bytes: i64,
    sha256: &str,
    source_id: Option<Uuid>,
    content_time: Option<DateTime<Utc>>,
) -> AppResult<Document> {
    let mut tx = pool.begin().await?;
    let deleted: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM documents
          WHERE kb_id = $1 AND sha256 = $2 AND deleted_at IS NOT NULL AND purged_at IS NULL",
    )
    .bind(kb_id)
    .bind(sha256)
    .fetch_optional(&mut *tx)
    .await?;
    let document = if let Some(id) = deleted {
        // The upload may date the document anew after this: every fact citing it is recomputed
        let (document, _) = restore_tx(&mut tx, kb_id, id, false).await?;
        crate::jobs::enqueue_with_max_attempts_tx(
            &mut tx,
            "process_document",
            serde_json::json!({ "document_id": id }),
            3,
        )
        .await?;
        document
    } else {
        create_with_version_and_processing_on(
            &mut tx,
            kb_id,
            filename,
            mime,
            size_bytes,
            sha256,
            source_id,
            content_time,
            "content",
            None,
        )
        .await?
    };
    tx.commit().await?;
    Ok(document)
}

#[allow(clippy::too_many_arguments)]
async fn create_with_time_source(
    pool: &PgPool,
    kb_id: Uuid,
    filename: &str,
    mime: &str,
    size_bytes: i64,
    sha256: &str,
    source_id: Option<Uuid>,
    doc_time: Option<DateTime<Utc>>,
    time_source: &str,
    external_key: Option<&str>,
) -> AppResult<Document> {
    // The same content came back, and it had only been deleted: revive that document instead of hitting the (kb_id, sha256) unique
    // index with "already exists". This is the natural form of undoing a delete: re-uploading means "I want it back" (#268)
    if let Some((id,)) = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM documents
          WHERE kb_id = $1 AND sha256 = $2 AND deleted_at IS NOT NULL AND purged_at IS NULL",
    )
    .bind(kb_id)
    .bind(sha256)
    .fetch_optional(pool)
    .await?
    {
        return restore(pool, kb_id, id).await;
    }
    // Reading the original needs the current digest found in the version ledger: the document and its version 1 are written together, and neither can be missing (#1204 fixed
    // the file upload path; JSON pushes go through here)
    let mut tx = pool.begin().await?;
    let document: Document = sqlx::query_as(
        "INSERT INTO documents (id, kb_id, filename, mime, size_bytes, sha256, source_id,
                                doc_time, doc_time_source, external_key)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING *",
    )
    .bind(Uuid::now_v7())
    .bind(kb_id)
    .bind(filename)
    .bind(mime)
    .bind(size_bytes)
    .bind(sha256)
    .bind(source_id)
    .bind(doc_time)
    // No date means no date: the upload moment is the record time, not the document's date (0045 decision 3, #714)
    .bind(if doc_time.is_some() {
        time_source
    } else {
        "none"
    })
    .bind(external_key)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => AppError::Conflict(format!(
            "File already exists (identical content): {filename}"
        )),
        _ => AppError::Db(e),
    })?;
    sqlx::query(
        "INSERT INTO document_versions (id, document_id, version, sha256, size_bytes, doc_time)
         VALUES ($1, $2, 1, $3, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(document.id)
    .bind(sha256)
    .bind(size_bytes)
    .bind(document.doc_time)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(document)
}

#[allow(clippy::too_many_arguments)]
pub async fn create_with_version_and_processing(
    pool: &PgPool,
    kb_id: Uuid,
    filename: &str,
    mime: &str,
    size_bytes: i64,
    sha256: &str,
    source_id: Option<Uuid>,
    doc_time: Option<chrono::DateTime<chrono::Utc>>,
    external_key: Option<&str>,
) -> AppResult<Document> {
    let mut tx = pool.begin().await?;
    let document = create_with_version_and_processing_on(
        &mut tx,
        kb_id,
        filename,
        mime,
        size_bytes,
        sha256,
        source_id,
        doc_time,
        "source",
        external_key,
    )
    .await?;
    tx.commit().await?;
    Ok(document)
}

// Content reads require the current digest in the version ledger. Upload used to
// commit only the document, so a successful upload could never serve its original.
#[allow(clippy::too_many_arguments)]
async fn create_with_version_and_processing_on(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    filename: &str,
    mime: &str,
    size_bytes: i64,
    sha256: &str,
    source_id: Option<Uuid>,
    doc_time: Option<DateTime<Utc>>,
    time_source: &str,
    external_key: Option<&str>,
) -> AppResult<Document> {
    let document: Document = sqlx::query_as(
        "INSERT INTO documents (id, kb_id, filename, mime, size_bytes, sha256, source_id,
                                doc_time, doc_time_source, external_key)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING *",
    )
    .bind(Uuid::now_v7())
    .bind(kb_id)
    .bind(filename)
    .bind(mime)
    .bind(size_bytes)
    .bind(sha256)
    .bind(source_id)
    .bind(doc_time)
    // No date means no date: the sync moment is the record time, not the document's date (0045 decision 3, #714)
    .bind(if doc_time.is_some() {
        time_source
    } else {
        "none"
    })
    .bind(external_key)
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => AppError::Conflict(format!(
            "File already exists (identical content): {filename}"
        )),
        _ => AppError::Db(e),
    })?;
    sqlx::query(
        "INSERT INTO document_versions (id, document_id, version, sha256, size_bytes, doc_time)
         VALUES ($1, $2, 1, $3, $4, (SELECT doc_time FROM documents WHERE id = $2))",
    )
    .bind(Uuid::now_v7())
    .bind(document.id)
    .bind(sha256)
    .bind(size_bytes)
    .execute(&mut **tx)
    .await?;
    crate::jobs::enqueue_with_max_attempts_tx(
        tx,
        "process_document",
        serde_json::json!({ "document_id": document.id }),
        3,
    )
    .await?;
    Ok(document)
}

pub async fn replace_content_and_enqueue_processing(
    pool: &PgPool,
    id: Uuid,
    filename: &str,
    mime: &str,
    size_bytes: i64,
    sha256: &str,
    doc_time: Option<chrono::DateTime<chrono::Utc>>,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    let exists: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM documents WHERE id = $1 AND deleted_at IS NULL FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    if exists.is_none() {
        return Err(AppError::NotFound);
    }
    queue_redated_tx(&mut tx, id, doc_time).await?;
    sqlx::query(
        "UPDATE documents SET filename = $2, mime = $3, size_bytes = $4, sha256 = $5,
                doc_time = COALESCE($6, doc_time),
                doc_time_source = CASE WHEN $6 IS NULL THEN doc_time_source ELSE 'source' END,
                status = 'pending', graph_status = 'none', error = NULL,
                missing_since = NULL, updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(filename)
    .bind(mime)
    .bind(size_bytes)
    .bind(sha256)
    .bind(doc_time)
    .execute(&mut *tx)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => AppError::Conflict(format!(
            "File already exists (identical content): {filename}"
        )),
        _ => AppError::Db(e),
    })?;
    sqlx::query(
        "INSERT INTO document_versions (id, document_id, version, sha256, size_bytes, doc_time)
         VALUES ($1, $2,
                 (SELECT coalesce(max(version), 0) + 1 FROM document_versions WHERE document_id = $2),
                 $3, $4, (SELECT doc_time FROM documents WHERE id = $2))",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(sha256)
    .bind(size_bytes)
    .execute(&mut *tx)
    .await?;
    crate::jobs::enqueue_with_max_attempts_tx(
        &mut tx,
        "process_document",
        serde_json::json!({ "document_id": id }),
        3,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_source_document_tx(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    source_id: Uuid,
    external_key: &str,
    filename: &str,
    mime: &str,
    size_bytes: i64,
    sha256: &str,
    doc_time: Option<chrono::DateTime<chrono::Utc>>,
) -> AppResult<Document> {
    // Reuse the ordinary restoration transaction (including facts/chunks), not
    // a second RSS-specific tombstone update. The caller owns source fencing.
    let deleted: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM documents WHERE source_id = $1 AND external_key = $2
           AND deleted_at IS NOT NULL AND purged_at IS NULL",
    )
    .bind(source_id)
    .bind(external_key)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(id) = deleted {
        // The item may come back with a new date below: every fact citing it is recomputed
        restore_tx(tx, kb_id, id, false).await?;
    }
    let existing: Option<Document> = sqlx::query_as(
        "SELECT * FROM documents
          WHERE source_id = $1 AND external_key = $2 AND deleted_at IS NULL
          FOR UPDATE",
    )
    .bind(source_id)
    .bind(external_key)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(document) = existing {
        if document.sha256 == sha256 {
            return Ok(document);
        }
        queue_redated_tx(tx, document.id, doc_time).await?;
        sqlx::query(
            "UPDATE documents SET filename = $2, mime = $3, size_bytes = $4, sha256 = $5,
                    doc_time = COALESCE($6, doc_time), status = 'pending', graph_status = 'none',
                    error = NULL, missing_since = NULL, updated_at = now()
             WHERE id = $1",
        )
        .bind(document.id)
        .bind(filename)
        .bind(mime)
        .bind(size_bytes)
        .bind(sha256)
        .bind(doc_time)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO document_versions (id, document_id, version, sha256, size_bytes, doc_time)
             VALUES ($1, $2,
                     (SELECT coalesce(max(version), 0) + 1 FROM document_versions WHERE document_id = $2),
                     $3, $4, (SELECT doc_time FROM documents WHERE id = $2))",
        )
        .bind(Uuid::now_v7())
        .bind(document.id)
        .bind(sha256)
        .bind(size_bytes)
        .execute(&mut **tx)
        .await?;
        crate::jobs::enqueue_with_max_attempts_tx(
            tx,
            "process_document",
            serde_json::json!({ "document_id": document.id }),
            3,
        )
        .await?;
        return Ok(sqlx::query_as("SELECT * FROM documents WHERE id = $1")
            .bind(document.id)
            .fetch_one(&mut **tx)
            .await?);
    }

    if let Some(document) =
        sqlx::query_as::<_, Document>(&format!("{LEGACY_BY_FILENAME_SQL} FOR UPDATE"))
            .bind(source_id)
            .bind(filename)
            .fetch_optional(&mut **tx)
            .await?
    {
        sqlx::query("UPDATE documents SET external_key = $2, updated_at = now() WHERE id = $1")
            .bind(document.id)
            .bind(external_key)
            .execute(&mut **tx)
            .await?;
        if document.sha256 != sha256 {
            queue_redated_tx(tx, document.id, doc_time).await?;
            sqlx::query(
                "UPDATE documents SET filename = $2, mime = $3, size_bytes = $4, sha256 = $5,
                        doc_time = COALESCE($6, doc_time), status = 'pending', graph_status = 'none',
                        error = NULL, missing_since = NULL, updated_at = now()
                 WHERE id = $1",
            )
            .bind(document.id)
            .bind(filename)
            .bind(mime)
            .bind(size_bytes)
            .bind(sha256)
            .bind(doc_time)
            .execute(&mut **tx)
            .await?;
            sqlx::query(
                "INSERT INTO document_versions (id, document_id, version, sha256, size_bytes, doc_time)
                 VALUES ($1, $2,
                         (SELECT coalesce(max(version), 0) + 1 FROM document_versions WHERE document_id = $2),
                         $3, $4, (SELECT doc_time FROM documents WHERE id = $2))",
            )
            .bind(Uuid::now_v7())
            .bind(document.id)
            .bind(sha256)
            .bind(size_bytes)
            .execute(&mut **tx)
            .await?;
            crate::jobs::enqueue_with_max_attempts_tx(
                tx,
                "process_document",
                serde_json::json!({ "document_id": document.id }),
                3,
            )
            .await?;
        }
        return Ok(sqlx::query_as("SELECT * FROM documents WHERE id = $1")
            .bind(document.id)
            .fetch_one(&mut **tx)
            .await?);
    }

    let document: Document = sqlx::query_as(
        "INSERT INTO documents (id, kb_id, filename, mime, size_bytes, sha256, source_id,
                                doc_time, doc_time_source, external_key)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING *",
    )
    .bind(Uuid::now_v7())
    .bind(kb_id)
    .bind(filename)
    .bind(mime)
    .bind(size_bytes)
    .bind(sha256)
    .bind(source_id)
    .bind(doc_time)
    // No date means no date: the sync moment is the record time, not the document's date (0045 decision 3, #714)
    .bind(if doc_time.is_some() { "source" } else { "none" })
    .bind(external_key)
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(db) if db.is_unique_violation() => AppError::Conflict(format!(
            "File already exists (identical content): {filename}"
        )),
        _ => AppError::Db(e),
    })?;
    sqlx::query(
        "INSERT INTO document_versions (id, document_id, version, sha256, size_bytes, doc_time)
         VALUES ($1, $2, 1, $3, $4, (SELECT doc_time FROM documents WHERE id = $2))",
    )
    .bind(Uuid::now_v7())
    .bind(document.id)
    .bind(sha256)
    .bind(size_bytes)
    .execute(&mut **tx)
    .await?;
    crate::jobs::enqueue_with_max_attempts_tx(
        tx,
        "process_document",
        serde_json::json!({ "document_id": document.id }),
        3,
    )
    .await?;
    Ok(document)
}

/// One page of the library, **with filters and counts**.
///
/// It used to be `SELECT * FROM documents WHERE kb_id = $1` with no limit and client-side paging in the frontend.
/// 27 documents was fine; 20,000 would pull the whole table into the browser. Client-side filtering has a subtler flaw:
/// it can only filter the rows it has already fetched.
///
/// Counts are computed separately, and **scoped only by source, unaffected by name/status filters**:
/// "how many in this source can be extracted" is the scope of the two bulk buttons, unrelated to what you are searching for right now.
#[allow(clippy::too_many_arguments)]
pub async fn page(
    pool: &PgPool,
    kb_id: Uuid,
    // None = all; Some(None) = only those without a source; Some(Some(id)) = one source
    source: Option<Option<Uuid>>,
    q: Option<&str>,
    graph_status: Option<&str>,
    // true = "deleted" view: only tombstones (deleted but not purged); false = live ones
    deleted: bool,
    limit: i64,
    offset: i64,
) -> AppResult<DocumentPage> {
    // All three filters are written as "a null parameter has no effect", so one SQL covers every combination.
    // The `$2 = 'any'` branch means "don't filter by source", `'none'` means "only those without a source" —
    // two sentinel strings rather than two nullable parameters, because NULL is ambiguous here:
    // it could mean either "don't filter" or "filter to source_id IS NULL"
    const WHERE: &str = "WHERE kb_id = $1
           AND (($5::bool AND deleted_at IS NOT NULL AND purged_at IS NULL)
                OR (NOT $5::bool AND deleted_at IS NULL))
           AND ($2 = 'any'
                OR ($2 = 'none' AND source_id IS NULL)
                OR source_id::text = $2)
           AND ($3::text IS NULL OR filename ILIKE '%' || $3 || '%')
           AND ($4::text IS NULL OR graph_status = $4)";
    let scope = match source {
        None => "any".to_string(),
        Some(None) => "none".to_string(),
        Some(Some(id)) => id.to_string(),
    };

    let docs: Vec<Document> = sqlx::query_as(&format!(
        "SELECT * FROM documents {WHERE}
         ORDER BY (CASE WHEN $5::bool THEN deleted_at ELSE created_at END) DESC, id DESC
         LIMIT $6 OFFSET $7"
    ))
    .bind(kb_id)
    .bind(&scope)
    .bind(q)
    .bind(graph_status)
    .bind(deleted)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await?;

    let (total,): (i64,) = sqlx::query_as(&format!("SELECT count(*) FROM documents {WHERE}"))
        .bind(kb_id)
        .bind(&scope)
        .bind(q)
        .bind(graph_status)
        .bind(deleted)
        .fetch_one(pool)
        .await?;

    // Counts are scoped only by source: the two bulk buttons act on the whole source, not on the few rows your search returned.
    // The four numbers each map to one column: `ready` is ingestion (`status`), the last three are extraction (`graph_status`).
    // The two dimensions cannot be added: a document that is "ingested, graph still extracting" counts on both sides, so if the progress bar used
    // `ready + extracting` as the denominator, two documents would show as 2 / 4
    let stats: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
           count(*) FILTER (WHERE status = 'ready'),
           count(*) FILTER (WHERE graph_status = 'done'),
           count(*) FILTER (WHERE graph_status IN ('queued', 'extracting')),
           count(*) FILTER (WHERE graph_status = 'failed')
         FROM documents
         WHERE kb_id = $1 AND deleted_at IS NULL
           AND ($2 = 'any'
                OR ($2 = 'none' AND source_id IS NULL)
                OR source_id::text = $2)",
    )
    .bind(kb_id)
    .bind(&scope)
    .fetch_one(pool)
    .await?;

    // The tombstone count is for the whole store: that row in the left column does not change with scope
    let (deleted_total,): (i64,) = sqlx::query_as(
        "SELECT count(*) FROM documents
          WHERE kb_id = $1 AND deleted_at IS NOT NULL AND purged_at IS NULL",
    )
    .bind(kb_id)
    .fetch_one(pool)
    .await?;

    Ok(DocumentPage {
        docs,
        total,
        ready: stats.0,
        done: stats.1,
        extracting: stats.2,
        failed: stats.3,
        deleted: deleted_total,
    })
}

/// Document ids whose extraction failed in this source (or the whole store). **The one-click retry needs exactly this list**.
pub async fn failed_ids(
    pool: &PgPool,
    kb_id: Uuid,
    source: Option<Option<Uuid>>,
) -> AppResult<Vec<Uuid>> {
    let scope = match source {
        None => "any".to_string(),
        Some(None) => "none".to_string(),
        Some(Some(id)) => id.to_string(),
    };
    Ok(sqlx::query_scalar(
        "SELECT id FROM documents
          WHERE kb_id = $1 AND deleted_at IS NULL AND graph_status = 'failed'
            AND ($2 = 'any'
                 OR ($2 = 'none' AND source_id IS NULL)
                 OR source_id::text = $2)",
    )
    .bind(kb_id)
    .bind(&scope)
    .fetch_all(pool)
    .await?)
}

pub async fn get(pool: &PgPool, id: Uuid) -> AppResult<Document> {
    sqlx::query_as("SELECT * FROM documents WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::NotFound)
}

/// The input to one processing run; the version number distinguishes content A → B → A, so comparing SHAs alone is not enough.
pub struct ProcessingInput {
    pub document: Document,
    pub version: i32,
}

pub async fn processing_input(pool: &PgPool, id: Uuid) -> AppResult<ProcessingInput> {
    let mut tx = pool.begin().await?;
    let document = sqlx::query_as("SELECT * FROM documents WHERE id = $1 FOR NO KEY UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
    let version = processing_version_tx(&mut tx, id).await?;
    tx.commit().await?;
    Ok(ProcessingInput { document, version })
}

async fn processing_version_tx(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> AppResult<i32> {
    Ok(sqlx::query_scalar(
        "SELECT coalesce(max(version), 0) FROM document_versions WHERE document_id = $1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?)
}

/// Read the version after taking the lock: after waiting for the content-update transaction to commit, it must see the version it just appended.
async fn lock_processing_input_tx(
    tx: &mut Transaction<'_, Postgres>,
    input: &ProcessingInput,
) -> AppResult<bool> {
    let current: Option<(String, bool)> = sqlx::query_as(
        "SELECT sha256, deleted_at IS NOT NULL FROM documents WHERE id = $1 FOR NO KEY UPDATE",
    )
    .bind(input.document.id)
    .fetch_optional(&mut **tx)
    .await?;
    if !matches!(current, Some((ref sha, false)) if sha == &input.document.sha256) {
        return Ok(false);
    }
    Ok(processing_version_tx(tx, input.document.id).await? == input.version)
}

pub async fn processing_is_current(pool: &PgPool, input: &ProcessingInput) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    let current = lock_processing_input_tx(&mut tx, input).await?;
    tx.commit().await?;
    Ok(current)
}

/// A recorded original, with only the facts the ingestion ledger guarantees.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct DocumentVersion {
    pub version: i32,
    pub sha256: String,
    pub size_bytes: i64,
    pub ingested_at: DateTime<Utc>,
}

/// Every retained original version, oldest first.
///
/// This deliberately includes soft-deleted documents: their bytes remain part
/// of the auditable record until the separate purge action removes them.
pub async fn versions(pool: &PgPool, id: Uuid) -> AppResult<Vec<DocumentVersion>> {
    Ok(sqlx::query_as(
        "SELECT version, sha256, size_bytes, ingested_at
           FROM document_versions WHERE document_id = $1 ORDER BY version",
    )
    .bind(id)
    .fetch_all(pool)
    .await?)
}

/// Fetch a document narrowed by kb. **When the id comes from the model, only this branch may be used**: `get` looks up by id only,
/// and an id from another store would still be found.
pub async fn find_in_kb(pool: &PgPool, kb_id: Uuid, id: Uuid) -> AppResult<Option<Document>> {
    Ok(sqlx::query_as(
        "SELECT * FROM documents WHERE id = $1 AND kb_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(kb_id)
    .fetch_optional(pool)
    .await?)
}

/// Fetch a document by its logical identity within a source (used by the three-way sync decision).
pub async fn find_by_external_key(
    pool: &PgPool,
    source_id: Uuid,
    external_key: &str,
) -> AppResult<Option<Document>> {
    Ok(
        sqlx::query_as("SELECT * FROM documents WHERE source_id = $1 AND external_key = $2")
            .bind(source_id)
            .bind(external_key)
            .fetch_optional(pool)
            .await?,
    )
}

/// The live documents of a source under any of the given keys, locked in id order (RC-039).
///
/// Live is what the read by external id serves: not purged, not in the trash and not tombstoned.
/// `documents_source_key_idx` serves it, so a batch reads only the rows it asks for. The rows are held
/// `FOR KEY SHARE` until the caller has read the originals. That conflicts with the `FOR UPDATE` a
/// deletion, a purge and a replacement of the content take, so none of them can move or remove an
/// original under the read, but not with the `FOR NO KEY UPDATE` locks and updates of extraction,
/// which take documents in their own orders and so cannot deadlock with a batch.
pub(crate) const LIVE_BY_EXTERNAL_KEYS_SQL: &str = "SELECT * FROM documents
      WHERE source_id = $1 AND external_key = ANY($2)
        AND purged_at IS NULL AND deleted_at IS NULL AND missing_since IS NULL
      ORDER BY id
        FOR KEY SHARE";

/// Lock the source row, then lock and return the live documents of `source_id` filed under any of
/// `keys` (RC-039); keys with no live document are left out.
pub async fn lock_live_by_external_keys(
    tx: &mut Transaction<'_, Postgres>,
    source_id: Uuid,
    keys: &[String],
) -> AppResult<Vec<Document>> {
    // Source before document, the order a deletion or purge takes (`lock_document_source_tx`, RC-010).
    // KEY SHARE waits for those, which hold the source FOR UPDATE, but not for a push's run bookkeeping.
    // A source deleted since the caller looked it up has no row left to lock: 404, as the single read answers.
    sqlx::query("SELECT id FROM sources WHERE id = $1 FOR KEY SHARE")
        .bind(source_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(sqlx::query_as(LIVE_BY_EXTERNAL_KEYS_SQL)
        .bind(source_id)
        .bind(keys)
        .fetch_all(&mut **tx)
        .await?)
}

/// For each `(document id, current digest)`, the newest ledger version with that digest: the
/// retained current version a read without a version number serves. One query for a whole batch
/// (RC-039); a document with no ledger version for its digest is left out.
pub async fn current_versions(
    tx: &mut Transaction<'_, Postgres>,
    documents: &[(Uuid, String)],
) -> AppResult<Vec<(Uuid, DocumentVersion)>> {
    let (ids, digests): (Vec<Uuid>, Vec<String>) = documents.iter().cloned().unzip();
    let rows: Vec<(Uuid, i32, String, i64, DateTime<Utc>)> = sqlx::query_as(
        "SELECT current.id, v.version, v.sha256, v.size_bytes, v.ingested_at
           FROM unnest($1::uuid[], $2::text[]) AS current(id, sha256)
           CROSS JOIN LATERAL (
                SELECT version, sha256, size_bytes, ingested_at
                  FROM document_versions
                 WHERE document_id = current.id AND sha256 = current.sha256
                 ORDER BY version DESC
                 LIMIT 1
           ) v",
    )
    .bind(&ids)
    .bind(&digests)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, version, sha256, size_bytes, ingested_at)| {
            (
                id,
                DocumentVersion {
                    version,
                    sha256,
                    size_bytes,
                    ingested_at,
                },
            )
        })
        .collect())
}

/// A live document of a source by its content hash; `documents_source_sha_live_idx` (9019) serves it.
pub(crate) const SOURCE_SHA_SQL: &str = "SELECT * FROM documents
      WHERE source_id = $1 AND sha256 = $2 AND deleted_at IS NULL LIMIT 1";

/// A live legacy document of a source (no external key) by its file name; `documents_source_legacy_filename_idx` (9019)
/// serves it through `md5(filename)`, and the name itself is still compared, so an md5 collision cannot match.
pub(crate) const LEGACY_BY_FILENAME_SQL: &str = "SELECT * FROM documents
     WHERE source_id = $1 AND external_key IS NULL AND md5(filename) = md5($2) AND filename = $2
       AND deleted_at IS NULL LIMIT 1";

/// Fetch a document by source + content hash (used to recognize renames/moves).
pub async fn find_by_source_sha(
    pool: &PgPool,
    source_id: Uuid,
    sha256: &str,
) -> AppResult<Option<Document>> {
    Ok(sqlx::query_as(SOURCE_SHA_SQL)
        .bind(source_id)
        .bind(sha256)
        .fetch_optional(pool)
        .await?)
}

/// The document in the store holding this content (the range covered by `documents_kb_sha_idx`: not purged, including those in the trash).
pub async fn find_by_kb_sha(
    pool: &PgPool,
    kb_id: Uuid,
    sha256: &str,
) -> AppResult<Option<Document>> {
    Ok(sqlx::query_as(
        "SELECT * FROM documents WHERE kb_id = $1 AND sha256 = $2 AND purged_at IS NULL",
    )
    .bind(kb_id)
    .bind(sha256)
    .fetch_optional(pool)
    .await?)
}

/// Legacy documents from before the migration (no external_key) are claimed by file name: a one-time fallback for rows created before 0008.
pub async fn find_legacy_by_filename(
    pool: &PgPool,
    source_id: Uuid,
    filename: &str,
) -> AppResult<Option<Document>> {
    Ok(sqlx::query_as(LEGACY_BY_FILENAME_SQL)
        .bind(source_id)
        .bind(filename)
        .fetch_optional(pool)
        .await?)
}

/// Backfills a logical identity onto legacy documents.
pub async fn adopt_external_key(pool: &PgPool, id: Uuid, external_key: &str) -> AppResult<()> {
    sqlx::query("UPDATE documents SET external_key = $2, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(external_key)
        .execute(pool)
        .await?;
    Ok(())
}

/// A document's time context (0045 decision 3): its own date, the periods and calendars it defines, and the anchors the narrative sets.
/// The server fills it in during extraction and overwrites it whole; `time_context_at` records when it was last written, and later re-resolutions
/// take it as input
pub async fn set_time_context(
    pool: &PgPool,
    id: Uuid,
    context: &serde_json::Value,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE documents SET time_context = $2, time_context_at = now(), updated_at = now()
          WHERE id = $1",
    )
    .bind(id)
    .bind(context)
    .execute(pool)
    .await?;
    Ok(())
}

/// The document's own date, read from the body (0045 decision 3): `doc_time_source = 'content'`.
/// Only a date from the body or the source system counts as the document's date ([`Document::dated_at`]); the upload moment does not go here
///
/// A document that already had a date and gets another one queues the recompute of the witnesses its date can move (RC-028)
pub async fn set_content_date(pool: &PgPool, id: Uuid, date: DateTime<Utc>) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    // `NO KEY`: evidence being copied onto this document holds a key share on it, which this need not wait for
    sqlx::query("SELECT 1 FROM documents WHERE id = $1 FOR NO KEY UPDATE")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    queue_redated_tx(&mut tx, id, Some(date)).await?;
    sqlx::query(
        "UPDATE documents SET doc_time = $2, doc_time_source = 'content', updated_at = now()
          WHERE id = $1",
    )
    .bind(id)
    .bind(date)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// A document is about to take a new date (RC-028): `date` replaces its date when given, as the caller's update does next, in the same transaction.
/// The caller has locked the document row (`FOR UPDATE`): a re-date of another document that counts on this one's date as proof
/// (`FOR SHARE ... SKIP LOCKED` in the check below) then finds it changing and recomputes instead, and this one waits for a check that holds it. Queues one `reattest_facts` task with the facts whose witness the change can move.
///
/// Only rows dated by their documents are looked at (rows a person wrote, `known_as` and the like: not open statements, and not typed rows that
/// follow statements). An open statement reads the date its section or its document's version kept, which a new date of the document does
/// not change, and the dating pass that follows new content attests it; queuing it here could run the recompute before that pass writes the
/// section dates, and the pass only moves a witness earlier. Of the rows dated by their documents:
///
/// - the rows whose witness the new date is earlier than, or whose witness is empty;
/// - the rows the delete rule of RC-026 would recompute with the old date: its date is no later than the witness, or no live piece on another
///   document carries the stored witness, checked under `FOR SHARE` locks so that a re-date of the carrying document at the same time counts
///   as moving. A document dated for the first time has no old date, so only the second part applies
async fn queue_redated_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    date: Option<DateTime<Utc>>,
) -> AppResult<()> {
    let Some((kb_id, old_time)): Option<(Uuid, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT kb_id, doc_time FROM documents WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(());
    };
    let Some(new_time) = date else {
        return Ok(());
    };
    if old_time == Some(new_time) {
        return Ok(());
    }
    // the rows dated by their documents that this document cites
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT f.id
           FROM fact_evidence fe
           JOIN facts f ON f.id = fe.fact_id
          WHERE fe.document_id = $1 AND f.kb_id = $2 AND f.invalidated_at IS NULL AND f.layer <> 'open'
            AND NOT (f.implied OR EXISTS (SELECT 1 FROM typed_fact_sources ts WHERE ts.fact_id = f.id))
          ORDER BY f.id",
    )
    .bind(id)
    .bind(kb_id)
    .fetch_all(&mut **tx)
    .await?;
    // First the delete rule of RC-026 with the old date, which holds the rows it reads (`FOR SHARE`) and their proof; a first date has no old
    // date, so only the proof counts. The check holds the proving documents, so a re-date of one of them at the same time waits for this
    // transaction or makes this one recompute
    let mut moving = witnesses_that_can_move_tx(tx, kb_id, id, &rows, &[]).await?;
    // then the new date against the witnesses as held now (a row the check could not hold is in `moving` already)
    moving.extend(
        sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM facts WHERE id = ANY($1) AND ($2 < attested_from OR attested_from IS NULL)",
        )
        .bind(&rows)
        .bind(new_time)
        .fetch_all(&mut **tx)
        .await?,
    );
    moving.sort();
    moving.dedup();
    defer_reattest_tx(tx, kb_id, &moving, false, false).await?;
    Ok(())
}

/// Move/rename: same content at a new path; only the identity is updated, the pipeline is not rerun.
pub async fn update_location(
    pool: &PgPool,
    id: Uuid,
    filename: &str,
    external_key: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE documents SET filename = $2, external_key = $3, missing_since = NULL,
                updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(filename)
    .bind(external_key)
    .execute(pool)
    .await?;
    Ok(())
}

/// Records a content version (the version number increments).
pub async fn record_version(
    pool: &PgPool,
    document_id: Uuid,
    sha256: &str,
    size_bytes: i64,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    // Appending a version must also be mutually exclusive with processing write-backs; the foreign key's KEY SHARE lock does not block it.
    sqlx::query("SELECT id FROM documents WHERE id = $1 FOR NO KEY UPDATE")
        .bind(document_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO document_versions (id, document_id, version, sha256, size_bytes, doc_time)
         VALUES ($1, $2,
                 (SELECT coalesce(max(version), 0) + 1 FROM document_versions WHERE document_id = $2),
                 $3, $4, (SELECT doc_time FROM documents WHERE id = $2))",
    )
    .bind(Uuid::now_v7())
    .bind(document_id)
    .bind(sha256)
    .bind(size_bytes)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Full-set reconciliation (only for source types whose complete current state is visible, such as a url config list):
/// keys seen this round have their missing mark cleared, keys not seen get marked.
/// rss (sliding window) and custom's incremental responses (?since=) cannot use this function: absent ≠ deleted.
pub async fn reconcile_missing(
    pool: &PgPool,
    source_id: Uuid,
    seen_keys: &[String],
) -> AppResult<()> {
    clear_missing_keys(pool, source_id, seen_keys).await?;
    sqlx::query(
        "UPDATE documents SET missing_since = now(), updated_at = now()
         WHERE source_id = $1 AND missing_since IS NULL
           AND external_key IS NOT NULL AND NOT (external_key = ANY($2))",
    )
    .bind(source_id)
    .bind(seen_keys)
    .execute(pool)
    .await?;
    Ok(())
}

/// Entries that appear this round have their missing mark cleared (the entry came back).
pub async fn clear_missing_keys(pool: &PgPool, source_id: Uuid, keys: &[String]) -> AppResult<()> {
    sqlx::query(
        "UPDATE documents SET missing_since = NULL, updated_at = now()
         WHERE source_id = $1 AND missing_since IS NOT NULL AND external_key = ANY($2)",
    )
    .bind(source_id)
    .bind(keys)
    .execute(pool)
    .await?;
    Ok(())
}

/// Explicit tombstones (custom responses' deleted[]): marked only when the source declares a deletion, never inferred from absence.
pub async fn mark_missing_keys(pool: &PgPool, source_id: Uuid, keys: &[String]) -> AppResult<u64> {
    let res = sqlx::query(
        "UPDATE documents SET missing_since = now(), updated_at = now()
         WHERE source_id = $1 AND missing_since IS NULL AND external_key = ANY($2)",
    )
    .bind(source_id)
    .bind(keys)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

/// Ids of all documents under this source marked missing (for bulk cleanup).
pub async fn list_missing(pool: &PgPool, source_id: Uuid) -> AppResult<Vec<Uuid>> {
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM documents
          WHERE source_id = $1 AND missing_since IS NOT NULL AND deleted_at IS NULL",
    )
    .bind(source_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// At most `limit` of the source's documents marked missing and not yet deleted.
pub async fn list_missing_batch(
    pool: &PgPool,
    source_id: Uuid,
    limit: i64,
) -> AppResult<Vec<Uuid>> {
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM documents
          WHERE source_id = $1 AND missing_since IS NOT NULL AND deleted_at IS NULL
          LIMIT $2",
    )
    .bind(source_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

pub async fn set_status(pool: &PgPool, id: Uuid, status: &str) -> AppResult<()> {
    // Starting processing again: the reader model that was missing last time no longer counts; if it still can't be read, it is recorded again
    sqlx::query(
        "UPDATE documents SET status = $2, error = NULL, reader_needed = NULL, updated_at = now()
          WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn set_status_if_current(
    pool: &PgPool,
    input: &ProcessingInput,
    status: &str,
) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    if !lock_processing_input_tx(&mut tx, input).await? {
        return Ok(false);
    }
    sqlx::query(
        "UPDATE documents SET status = $2, error = NULL, reader_needed = NULL, updated_at = now()
          WHERE id = $1",
    )
    .bind(input.document.id)
    .bind(status)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Only record a reason when the current input fails; when the reader model is missing, still wait with the original semantics until it is configured, then requeue.
pub async fn set_failed_if_current(
    pool: &PgPool,
    input: &ProcessingInput,
    error: &str,
    reader: Option<&str>,
) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    if !lock_processing_input_tx(&mut tx, input).await? {
        return Ok(false);
    }
    sqlx::query(
        "UPDATE documents SET status = 'failed', error = $2,
                reader_needed = coalesce($3, reader_needed), reader_task = NULL,
                updated_at = now()
          WHERE id = $1",
    )
    .bind(input.document.id)
    .bind(error)
    .bind(reader)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// When a `reader`-type model is configured: the live documents in this workspace waiting for it are requeued for processing.
///
/// The state change and task enqueueing happen in one transaction, so there is no half-state where "status back to pending, but no task queued".
/// Returns (document, store) so the caller can push list updates one by one
pub async fn requeue_waiting_for_reader(
    pool: &PgPool,
    workspace_id: Uuid,
    reader: &str,
) -> AppResult<Vec<(Uuid, Uuid)>> {
    let mut tx = pool.begin().await?;
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "UPDATE documents d SET status = 'pending', error = NULL, reader_needed = NULL,
                reader_task = NULL, updated_at = now()
           FROM knowledge_bases k
          WHERE k.id = d.kb_id AND k.workspace_id = $1
            AND d.reader_needed = $2 AND d.deleted_at IS NULL
         RETURNING d.id, d.kb_id",
    )
    .bind(workspace_id)
    .bind(reader)
    .fetch_all(&mut *tx)
    .await?;
    for (id, _) in &rows {
        crate::jobs::enqueue_with_max_attempts_tx(
            &mut tx,
            "process_document",
            serde_json::json!({ "document_id": id }),
            3,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(rows)
}

/// Remote task currently reading this file (0040 second slice; shape in migration 0059)
pub async fn reader_task(pool: &PgPool, id: Uuid) -> AppResult<Option<serde_json::Value>> {
    Ok(
        sqlx::query_scalar("SELECT reader_task FROM documents WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?
            .flatten(),
    )
}

/// Records the remote task just submitted. **Only recorded when there is no task yet**: if the same document was queued twice and two processing tasks
/// were submitted at once, only the one recorded first counts, and the other is handed back to ask it — returns false
pub async fn claim_reader_task(
    pool: &PgPool,
    id: Uuid,
    task: &serde_json::Value,
) -> AppResult<bool> {
    let done =
        sqlx::query("UPDATE documents SET reader_task = $2 WHERE id = $1 AND reader_task IS NULL")
            .bind(id)
            .bind(task)
            .execute(pool)
            .await?;
    Ok(done.rows_affected() == 1)
}

/// Voids a remote task (read finished, file changed, or the service forgot it)
pub async fn clear_reader_task(pool: &PgPool, id: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE documents SET reader_task = NULL WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn set_ready(pool: &PgPool, id: Uuid, text_len: i32, chunk_count: i32) -> AppResult<()> {
    sqlx::query(
        "UPDATE documents SET status = 'ready', error = NULL, reader_needed = NULL, reader_task = NULL,
                text_len = $2,
                chunk_count = $3, updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(text_len)
    .bind(chunk_count)
    .execute(pool)
    .await?;
    Ok(())
}

/// Readiness, extraction state, and enqueueing commit together; a stale task must not leave follow-up work for the new version.
pub async fn finish_processing_if_current(
    pool: &PgPool,
    input: &ProcessingInput,
    text_len: i32,
    chunk_count: i32,
    graph_status: Option<&str>,
) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    if !lock_processing_input_tx(&mut tx, input).await? {
        return Ok(false);
    }
    sqlx::query(
        "UPDATE documents SET status = 'ready', error = NULL, reader_needed = NULL, reader_task = NULL,
                text_len = $2, chunk_count = $3,
                graph_status = coalesce($4, graph_status),
                graph_error = CASE WHEN $4 IS NULL THEN graph_error ELSE NULL END,
                updated_at = now() WHERE id = $1",
    )
    .bind(input.document.id)
    .bind(text_len)
    .bind(chunk_count)
    .bind(graph_status)
    .execute(&mut *tx)
    .await?;
    if graph_status == Some("queued") {
        crate::jobs::enqueue_extraction_tx(
            &mut tx,
            serde_json::json!({ "document_id": input.document.id }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// Output of one deletion, used for audit and UI notices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeletionReport {
    pub deletion_id: Uuid,
    /// Facts voided along with it: only those where "every source has been deleted"
    pub invalidated_facts: usize,
    pub superseded_chunks: usize,
}

/// Deleting a document — **an event on the epistemic axis, not a subtraction** (#268).
///
/// It used to be one `DELETE` statement here, and foreign keys cascaded away the chunks and evidence together: facts stayed in the graph, alive, but lost their
/// sources, while the privacy policy says "facts are kept together with their sources". Now the document is tombstoned, and chunks go through `replace_chunks`
/// the long-used `superseded_at`, **clearing no content at all** — the original file was never deleted either; only facts are voided
/// where "every source has been deleted". The criterion looks at `documents.deleted_at`, not the chunks'
/// `superseded_at`: a fact whose evidence rests on an **old version** of the document is stale, and per the `stale_facts` rule
/// "not mentioned again ≠ false", it is left to a person and not voided; it is voided only if the source itself is gone.
///
/// Voided facts and tagged chunks are recorded in `document_deletions`, which [`restore`] reads back the same way.
/// `actor` None = engine (bulk cleanup from source reconciliation)
pub async fn delete(
    pool: &PgPool,
    kb_id: Uuid,
    id: Uuid,
    actor: Option<Uuid>,
) -> AppResult<DeletionReport> {
    delete_settling(pool, kb_id, id, actor, true, None).await
}

/// [`delete`] for a bulk cleanup (RC-022, RC-024): deletes the document only while it is still marked missing under this source, decided in the delete's own
/// transaction, so a document a push or sync found again after the cleanup listed it is left alone (`false`). The recompute of the attestations the
/// delete leaves is left to the `narrow_reattest` task committed with it, which a worker runs, and the `reattest_facts` task that one queues: a batch of
/// deletes waits for neither the narrowing nor a recompute each, and the source row is released before either (RC-010).
pub async fn delete_marked_missing(
    pool: &PgPool,
    kb_id: Uuid,
    source_id: Uuid,
    id: Uuid,
    actor: Option<Uuid>,
) -> AppResult<bool> {
    match delete_settling(pool, kb_id, id, actor, false, Some(source_id)).await {
        Ok(_) => Ok(true),
        Err(AppError::NotFound) => Ok(false),
        Err(other) => Err(other),
    }
}

async fn delete_settling(
    pool: &PgPool,
    kb_id: Uuid,
    id: Uuid,
    actor: Option<Uuid>,
    settle: bool,
    marked_missing_in: Option<Uuid>,
) -> AppResult<DeletionReport> {
    let mut tx = pool.begin().await?;
    lock_document_source_tx(&mut tx, id).await?;
    let hit = sqlx::query(
        "UPDATE documents SET deleted_at = now(), updated_at = now()
          WHERE id = $1 AND kb_id = $2 AND deleted_at IS NULL
            AND ($3::uuid IS NULL OR (source_id = $3 AND missing_since IS NOT NULL))",
    )
    .bind(id)
    .bind(kb_id)
    .bind(marked_missing_in)
    .execute(&mut *tx)
    .await?;
    if hit.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    // Queued extraction jobs stop right away: the document is deleted, a claim would only spin to the end and hold a worker slot.
    // Running ones are left alone: the worker's copy notices the document is gone at the next chunk and ends by itself,
    // changing the row here would not stop it. Use failed rather than DELETE: a failed job leaves a trace and shows why it stopped
    sqlx::query(
        "UPDATE jobs SET status = 'failed', last_error = 'document deleted', updated_at = now()
          WHERE kind = 'extract_document' AND payload->>'document_id' = $1
            AND status = 'queued'",
    )
    .bind(id.to_string())
    .execute(&mut *tx)
    .await?;
    let chunks: Vec<(Uuid,)> = sqlx::query_as(
        "UPDATE chunks SET superseded_at = now()
          WHERE document_id = $1 AND superseded_at IS NULL RETURNING id",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    // A voided fact may be the successor of another value: when it goes, the predecessor it was closed against must reconnect; if it was not voided but only lost
    // this evidence, its ordering date may also change. The affected timelines are locked first in a fixed order, then any row is voided
    // (same order as retraction merging, see the temporal module header)
    let (cited, _timelines) = lock_cited_timelines(&mut tx, kb_id, id, &[]).await?;
    // Tombstone first, then compute: this document now counts as "deleted", so only facts whose sole source is it get caught;
    // a fact that also has evidence in another live document stays put — deleting one duplicate upload should not topple half the picture
    let facts: Vec<(Uuid,)> = sqlx::query_as(
        "UPDATE facts f SET invalidated_at = now()
          WHERE f.kb_id = $1 AND f.invalidated_at IS NULL AND f.id = ANY($3)
            AND EXISTS (SELECT 1 FROM fact_evidence fe
                        WHERE fe.fact_id = f.id AND fe.document_id = $2)
            AND NOT EXISTS (SELECT 1 FROM fact_evidence fe
                            JOIN documents d ON d.id = fe.document_id
                            WHERE fe.fact_id = f.id AND d.deleted_at IS NULL)
            -- 实体的本名不随文档走（0041）：建实体时就记下了这条名字事实，这篇文档只是
            -- 给它补过出处。删掉出处，实体还叫这个名字，名字栏里不能少了它
            AND NOT EXISTS (SELECT 1 FROM relation_types nr
                             JOIN entities ne ON ne.id = f.subject_id
                            WHERE nr.id = f.predicate_id AND nr.builtin AND nr.key = 'known_as'
                              AND lower(f.object_value->>'value') = lower(ne.canonical_name))
            -- A fact an edge set holds stays: extraction may have added this document's evidence to a row
            -- a source wrote as an edge, and the set still asserts it (RC-055)
            AND NOT EXISTS (SELECT 1 FROM edge_set_members held WHERE held.fact_id = f.id)
          RETURNING f.id",
    )
    .bind(kb_id)
    .bind(id)
    .bind(&cited)
    .fetch_all(&mut *tx)
    .await?;
    let chunk_ids: Vec<Uuid> = chunks.into_iter().map(|(c,)| c).collect();
    let fact_ids: Vec<Uuid> = facts.into_iter().map(|(f,)| f).collect();
    let narrowing =
        queue_narrowing_tx(&mut tx, kb_id, id, &cited, &fact_ids, !fact_ids.is_empty()).await?;
    let deletion_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO document_deletions
            (id, kb_id, document_id, deleted_by, invalidated_facts, superseded_chunks,
             external_key, created_at)
         VALUES ($1, $2, $3, $4, $5, $6,
                 (SELECT external_key FROM documents WHERE id = $3), clock_timestamp())",
    )
    .bind(deletion_id)
    .bind(kb_id)
    .bind(id)
    .bind(actor)
    .bind(&fact_ids)
    .bind(&chunk_ids)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if settle {
        settle_narrowing(pool, kb_id, id, narrowing).await?;
    }
    Ok(DeletionReport {
        deletion_id,
        invalidated_facts: fact_ids.len(),
        superseded_chunks: chunk_ids.len(),
    })
}

/// The witness of each live open statement in `$1`: its earliest evidence, along with that date's name ([`reattest_tx`]). Picks the
/// row from `fact_evidence_witness_idx` (9025), which holds every column the pick needs, and reads the name, free text the index
/// leaves out, by its key for the picked row alone, and only when that row carries its own date (RC-044)
pub(crate) const OPEN_WITNESS_SQL: &str =
    "UPDATE facts f SET attested_from = w.at, attested_by = w.by
           FROM (SELECT p.fact_id, p.at,
                        CASE WHEN p.attested
                             THEN (SELECT e.attested_by FROM fact_evidence e
                                    WHERE e.fact_id = p.fact_id AND e.chunk_id = p.chunk_id) END AS by
                   FROM (SELECT DISTINCT ON (fe.fact_id) fe.fact_id, fe.chunk_id,
                                COALESCE(fe.attested_at, own.at) AS at,
                                fe.attested_at IS NOT NULL AS attested
                           FROM fact_evidence fe
                           JOIN documents d ON d.id = fe.document_id
                      LEFT JOIN document_versions v ON v.document_id = fe.document_id
                                                   AND v.version = fe.doc_version
                          CROSS JOIN LATERAL (
                                SELECT CASE WHEN d.doc_time_source IN ('content', 'source')
                                            THEN COALESCE(v.doc_time, d.doc_time) END AS at) own
                          WHERE fe.fact_id = ANY($1) AND d.deleted_at IS NULL
                          ORDER BY fe.fact_id, COALESCE(fe.attested_at, own.at) NULLS LAST, fe.chunk_id) p) w
          WHERE f.id = w.fact_id AND f.layer = 'open' AND f.invalidated_at IS NULL
            AND (f.attested_from IS DISTINCT FROM w.at OR f.attested_by IS DISTINCT FROM w.by)";

/// The witness of each live row in `$1` that follows no statement: the earliest date of its live documents ([`reattest_tx`]). Reads
/// `fact_evidence` through `fact_evidence_witness_idx` (9025), which holds every column it needs (RC-044)
pub(crate) const OWN_WITNESS_SQL: &str = "UPDATE facts f SET attested_from = e.first
           FROM (SELECT fe.fact_id, min(d.doc_time) AS first
                   FROM fact_evidence fe
                   JOIN documents d ON d.id = fe.document_id
                  WHERE fe.fact_id = ANY($1) AND d.deleted_at IS NULL AND d.doc_time IS NOT NULL
                  GROUP BY fe.fact_id) e
          WHERE f.id = e.fact_id AND f.invalidated_at IS NULL AND f.layer <> 'open'
            AND NOT (f.implied
                     OR EXISTS (SELECT 1 FROM typed_fact_sources ts WHERE ts.fact_id = f.id))
            AND f.attested_from IS DISTINCT FROM e.first";

/// The evidence documents changed (one deleted, or a deletion undone): recompute these facts' attestations from the evidence still present.
///
/// The read path takes the attestation as the start date from which a fact without a start holds (`facts_holds_from`); the engine's timeline ordering uses the same
/// date (`temporal::DATED_AT`). After the earliest document is deleted, if the attestation does not move to the evidence that remains,
/// the predecessor reads up to the new anchor while it still reads from the old date, and two spans overlap by a year (#679 fourth review round).
///
/// Three kinds of rows, three origins (0064 decisions 3 and 5; 0022 revision 2026-10-03):
///
/// - **open statements**: the earliest of the remaining evidence, along with that date's name. Each piece of evidence records the moment its passage was
///   spoken (`fact_evidence.attested_at`, the section date written by time resolution); those without a record (this column
///   written before, whose document has not been re-parsed yet) are read by the document's own date, the same basis as the older `DATED_AT`.
///   If none of the remaining evidence carries a date, the attestation is empty — the deleted document's date no longer vouches for it;
/// - **typed rows that follow their statement** (materialized, rule-derived): the earliest attestation among the source statements,
///   the same sentence as at materialization (`materialize::sync_typed_attestation`). They copied the statement's evidence, so they are also in
///   this batch; the caller has already locked the timeline;
/// - **the rest** (written by people, or before this layering): the earliest document date among the remaining documents; if none of the remaining documents has a date,
///   the original value is kept — that date came from another source (written by a person)
///
/// Each step reads the evidence of its own kind only (RC-032): the open step the live open statements, the last step the live rows that
/// follow no statement, each list read from `facts` first. Typed rows that follow statements are read from their sources and never from
/// their evidence. Before, both steps read the evidence of every fact in the batch and dropped the other kinds afterwards, so each evidence
/// row was read twice, and a following row's tens of thousands of rows twice for nothing
///
/// Returns whether any witness was written (RC-033)
async fn reattest_tx(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    fact_ids: &[Uuid],
) -> AppResult<bool> {
    if fact_ids.is_empty() {
        return Ok(false);
    }
    let mut changed = false;
    let open: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM facts WHERE id = ANY($1) AND layer = 'open' AND invalidated_at IS NULL",
    )
    .bind(fact_ids)
    .fetch_all(&mut **tx)
    .await?;
    if !open.is_empty() {
        changed |= sqlx::query(OPEN_WITNESS_SQL)
            .bind(&open)
            .execute(&mut **tx)
            .await?
            .rows_affected()
            > 0;
    }
    changed |= !crate::materialize::sync_typed_attestation(&mut **tx, kb_id, Some(fact_ids))
        .await?
        .is_empty();
    // Read after the typed rows were synced to their sources
    let own: Vec<Uuid> = sqlx::query_scalar(
        "SELECT f.id FROM facts f
          WHERE f.id = ANY($1) AND f.layer <> 'open' AND f.invalidated_at IS NULL
            AND NOT (f.implied
                     OR EXISTS (SELECT 1 FROM typed_fact_sources ts WHERE ts.fact_id = f.id))",
    )
    .bind(fact_ids)
    .fetch_all(&mut **tx)
    .await?;
    if !own.is_empty() {
        changed |= sqlx::query(OWN_WITNESS_SQL)
            .bind(&own)
            .execute(&mut **tx)
            .await?
            .rows_affected()
            > 0;
    }
    Ok(changed)
}

/// A fact, and the evidence chunk or the source statement that carries its witness
type CarryingPiece = (Uuid, Option<Uuid>, Option<Uuid>);

/// Of the facts that cite this document, the ones the delete or the restore has to recompute (RC-026); the rest keep their witness. Runs in the
/// transaction of its own that the `narrow_reattest` task opens, which locks no `sources` row (RC-010): "this transaction" below is that one.
///
/// A witness is a minimum: the earliest date among a fact's evidence (open statements, and rows dated by their documents), or the
/// earliest witness among a typed row's source statements. A fact is recomputed when:
///
/// - the delete voided it or the restore revived it (`always`): its timeline changes with it;
/// - its witness is empty, and it is a typed row, or an open statement with an evidence row here that carries a date. A
///   witness is a minimum, so taking evidence away never fills an empty one, and giving evidence back fills it only with a date
///   that evidence carries (RC-062): an open statement's empty witness that nothing here can fill stays as it is. Only open
///   statements are left out. They sit on no uniqueness timeline, which a recompute also tidies, and a typed row's copied
///   evidence keeps no section date, so its own evidence does not show what its statements can give it. Before, every fact
///   with an empty witness was recomputed, an open statement over all its evidence, each time one of its documents was deleted
///   or restored: on lore-security 93 % of the live open statements have none (the documents of `test-coverage` carry no
///   date), the open step ran 19,852 times in two days, 32 hours in all, and wrote no row (2026-12-11);
/// - one of its evidence rows here is dated no later than its witness, each row read by the earliest date it could stand for (its
///   section's, its version's, its document's): taking it away or giving it back can move the minimum;
/// - it is a typed row following a statement recomputed above whose witness, or evidence here, is no later than the row's;
/// - or nothing else proves its witness: the stored date is skipped only while a live piece elsewhere still carries it, an
///   evidence row of another live document whose date is exactly the witness, or for a typed row a live source statement with
///   that witness that is not recomputed here. That piece's row is locked `FOR SHARE` until this transaction ends, so a delete
///   of it waits for this one and then sees this fact; a piece another transaction is changing right now (`SKIP LOCKED`) proves
///   nothing. A witness that an earlier pass left behind, or that a recompute running beside this one is about to replace, has no
///   such piece, so the fact is recomputed as before.
///
/// The facts themselves are locked `FOR SHARE` first, so their witnesses hold while they are read; a fact a recompute is writing right
/// now is recomputed here too.
///
/// The search for that piece is bounded: the first 200 evidence rows or sources of the fact, and the base's live documents of that
/// date (`documents_kb_doc_time_live_idx`, 9021). Not found means recomputed. A fact cited by thousands of documents, whose witness is
/// a year older than any of them, is no longer recomputed over all its evidence every time one of those documents is pushed again
/// (lore-security, 2026-12-03: one row with more than 200,000 evidence rows sat in 59% of the queued recomputes)
async fn witnesses_that_can_move_tx(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    document_id: Uuid,
    cited: &[Uuid],
    always: &[Uuid],
) -> AppResult<Vec<Uuid>> {
    if cited.is_empty() && always.is_empty() {
        return Ok(Vec::new());
    }
    // The witnesses read below hold until this transaction ends: a recompute that is writing one of these facts right now
    // (`SKIP LOCKED`) leaves it to be recomputed here too, and one that starts later waits for this transaction
    let held: std::collections::HashSet<Uuid> = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM facts WHERE id = ANY($1) ORDER BY id FOR SHARE SKIP LOCKED",
    )
    .bind(cited)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .collect();
    let narrowed: Vec<(Uuid, bool)> = sqlx::query_as(
        "WITH here AS MATERIALIZED (
             SELECT fe.fact_id, LEAST(fe.attested_at, v.doc_time, d.doc_time) AS at
               FROM fact_evidence fe
               JOIN documents d ON d.id = fe.document_id
          LEFT JOIN document_versions v ON v.document_id = fe.document_id
                                       AND v.version = fe.doc_version
              WHERE fe.document_id = $2 AND fe.fact_id = ANY($3)
         ),
         earliest AS MATERIALIZED (
             SELECT fact_id, min(at) AS at FROM here GROUP BY fact_id
         ),
         own AS MATERIALIZED (
             SELECT f.id, f.attested_from FROM facts f
              WHERE f.kb_id = $1 AND f.id = ANY($3)
                AND (f.id = ANY($4)
                     OR (f.attested_from IS NULL AND f.layer <> 'open')
                     OR EXISTS (SELECT 1 FROM earliest h
                                 WHERE h.fact_id = f.id
                                   AND (h.at <= f.attested_from
                                        OR (f.attested_from IS NULL AND h.at IS NOT NULL))))
         ),
         sources AS MATERIALIZED (
             SELECT ts.fact_id, ts.statement_id FROM typed_fact_sources ts
              WHERE ts.statement_id IN (SELECT id FROM own)
             UNION
             SELECT i.fact_id, i.statement_id FROM implied_fact_sources i
              WHERE i.statement_id IN (SELECT id FROM own)
         ),
         moving AS MATERIALIZED (
             SELECT id FROM own
             UNION
             SELECT t.id FROM sources src
               JOIN own s ON s.id = src.statement_id
               JOIN facts t ON t.id = src.fact_id
              WHERE t.kb_id = $1 AND t.id = ANY($3)
                AND (s.attested_from IS NULL
                     OR s.attested_from <= t.attested_from
                     OR EXISTS (SELECT 1 FROM earliest h
                                 WHERE h.fact_id = s.id AND h.at <= t.attested_from))
         )
         SELECT id, false FROM moving
         UNION ALL
         -- an open statement's empty witness that nothing here can fill stays empty
         SELECT f.id, true FROM facts f
          WHERE f.kb_id = $1 AND f.id = ANY($3) AND f.attested_from IS NULL AND f.layer = 'open'
            AND NOT EXISTS (SELECT 1 FROM moving m WHERE m.id = f.id)",
    )
    .bind(kb_id)
    .bind(document_id)
    .bind(cited)
    .bind(always)
    .fetch_all(&mut **tx)
    .await?;
    let mut moving: Vec<Uuid> = Vec::new();
    let mut empty: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
    for (id, stays_empty) in narrowed {
        if stays_empty {
            empty.insert(id);
        } else {
            moving.push(id);
        }
    }
    moving.extend_from_slice(always);
    moving.extend(cited.iter().filter(|id| !held.contains(id)));
    let already: std::collections::HashSet<Uuid> = moving.iter().copied().collect();
    let rest: Vec<Uuid> = cited
        .iter()
        .filter(|id| !already.contains(id) && !empty.contains(id))
        .copied()
        .collect();
    if !rest.is_empty() {
        // One live piece per fact that carries its witness (date and name): an evidence row of another document, or a source statement
        let carried: Vec<CarryingPiece> = sqlx::query_as(
            "WITH r AS (
                 SELECT f.id, f.layer, f.attested_from, f.attested_by,
                        (f.layer <> 'open'
                         AND (f.implied
                              OR EXISTS (SELECT 1 FROM typed_fact_sources ts
                                          WHERE ts.fact_id = f.id))) AS follows
                   FROM facts f
                  WHERE f.kb_id = $1 AND f.id = ANY($3) AND f.attested_from IS NOT NULL
             )
             SELECT r.id, piece.chunk_id, piece.statement_id FROM r
             CROSS JOIN LATERAL (
                 (SELECT e.chunk_id, NULL::uuid AS statement_id
                    FROM (SELECT fe.chunk_id, fe.document_id, fe.doc_version, fe.attested_at,
                                 fe.attested_by
                            FROM fact_evidence fe WHERE fe.fact_id = r.id
                           ORDER BY fe.chunk_id LIMIT 200) e
                    JOIN documents d ON d.id = e.document_id
               LEFT JOIN document_versions v ON v.document_id = e.document_id
                                            AND v.version = e.doc_version
                   WHERE NOT r.follows AND d.id <> $2 AND d.deleted_at IS NULL
                     AND (CASE WHEN r.layer = 'open'
                               THEN COALESCE(e.attested_at,
                                             CASE WHEN d.doc_time_source IN ('content', 'source')
                                                  THEN COALESCE(v.doc_time, d.doc_time) END)
                               ELSE d.doc_time END) = r.attested_from
                     AND (r.layer <> 'open'
                          OR (CASE WHEN e.attested_at IS NOT NULL THEN e.attested_by END)
                             IS NOT DISTINCT FROM r.attested_by)
                   LIMIT 1)
                 UNION ALL
                 (SELECT fe.chunk_id, NULL::uuid
                    FROM (SELECT dd.id, dd.doc_time, dd.doc_time_source FROM documents dd
                           WHERE dd.kb_id = $1 AND dd.doc_time = r.attested_from
                             AND dd.deleted_at IS NULL AND dd.id <> $2
                           LIMIT 200) d
                    JOIN chunks c ON c.document_id = d.id
                    JOIN fact_evidence fe ON fe.fact_id = r.id AND fe.chunk_id = c.id
               LEFT JOIN document_versions v ON v.document_id = d.id
                                            AND v.version = fe.doc_version
                   WHERE NOT r.follows
                     AND (CASE WHEN r.layer = 'open'
                               THEN COALESCE(fe.attested_at,
                                             CASE WHEN d.doc_time_source IN ('content', 'source')
                                                  THEN COALESCE(v.doc_time, d.doc_time) END)
                               ELSE d.doc_time END) = r.attested_from
                     AND (r.layer <> 'open'
                          OR (CASE WHEN fe.attested_at IS NOT NULL THEN fe.attested_by END)
                             IS NOT DISTINCT FROM r.attested_by)
                   LIMIT 1)
                 UNION ALL
                 (SELECT NULL::uuid, s.id
                    FROM ((SELECT ts.statement_id FROM typed_fact_sources ts
                            WHERE ts.fact_id = r.id ORDER BY ts.statement_id LIMIT 200)
                          UNION ALL
                          (SELECT i.statement_id FROM implied_fact_sources i
                            WHERE i.fact_id = r.id AND i.statement_id IS NOT NULL
                            ORDER BY i.statement_id LIMIT 200)) src
                    JOIN facts s ON s.id = src.statement_id AND s.invalidated_at IS NULL
                   WHERE r.follows AND s.attested_from = r.attested_from
                     AND s.attested_by IS NOT DISTINCT FROM r.attested_by
                     AND s.id <> ALL($4)
                   LIMIT 1)
                 LIMIT 1
             ) piece",
        )
        .bind(kb_id)
        .bind(document_id)
        .bind(&rest)
        .bind(&moving)
        .fetch_all(&mut **tx)
        .await?;
        let (evidence_facts, evidence_chunks): (Vec<Uuid>, Vec<Uuid>) = carried
            .iter()
            .filter_map(|(fact, chunk, _)| Some((*fact, (*chunk)?)))
            .unzip();
        let (statement_facts, statements): (Vec<Uuid>, Vec<Uuid>) = carried
            .iter()
            .filter_map(|(fact, _, statement)| Some((*fact, (*statement)?)))
            .unzip();
        // Hold the fact and its piece until this transaction ends, checking the piece again on the rows as locked; a row another
        // transaction is changing right now (`SKIP LOCKED`) proves nothing
        let mut proven: std::collections::HashSet<Uuid> = sqlx::query_scalar::<_, Uuid>(
            "SELECT f.id
               FROM unnest($1::uuid[], $2::uuid[]) AS p(fact, chunk)
               JOIN facts f ON f.id = p.fact
               JOIN fact_evidence fe ON fe.fact_id = p.fact AND fe.chunk_id = p.chunk
               JOIN documents d ON d.id = fe.document_id
          LEFT JOIN document_versions v ON v.document_id = fe.document_id
                                       AND v.version = fe.doc_version
              WHERE d.deleted_at IS NULL AND d.id <> $3 AND f.invalidated_at IS NULL
                AND (CASE WHEN f.layer = 'open'
                          THEN COALESCE(fe.attested_at,
                                        CASE WHEN d.doc_time_source IN ('content', 'source')
                                             THEN COALESCE(v.doc_time, d.doc_time) END)
                          ELSE d.doc_time END) = f.attested_from
                AND (f.layer <> 'open'
                     OR (CASE WHEN fe.attested_at IS NOT NULL THEN fe.attested_by END)
                        IS NOT DISTINCT FROM f.attested_by)
              ORDER BY f.id
                FOR SHARE OF f, fe, d SKIP LOCKED",
        )
        .bind(&evidence_facts)
        .bind(&evidence_chunks)
        .bind(document_id)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .collect();
        proven.extend(
            sqlx::query_scalar::<_, Uuid>(
                "SELECT t.id
                   FROM unnest($1::uuid[], $2::uuid[]) AS p(fact, statement)
                   JOIN facts t ON t.id = p.fact
                   JOIN facts s ON s.id = p.statement
                  WHERE t.invalidated_at IS NULL AND s.invalidated_at IS NULL
                    AND s.attested_from = t.attested_from
                    AND s.attested_by IS NOT DISTINCT FROM t.attested_by
                  ORDER BY t.id
                    FOR SHARE OF t, s SKIP LOCKED",
            )
            .bind(&statement_facts)
            .bind(&statements)
            .fetch_all(&mut **tx)
            .await?,
        );
        let unproven: Vec<Uuid> = rest.into_iter().filter(|id| !proven.contains(id)).collect();
        // A statement recomputed only now may move the typed rows that follow it, including one that counted on it above
        let following: Vec<Uuid> = sqlx::query_scalar(
            "SELECT ts.fact_id FROM typed_fact_sources ts
              WHERE ts.statement_id = ANY($1) AND ts.fact_id = ANY($2)
             UNION
             SELECT i.fact_id FROM implied_fact_sources i
              WHERE i.statement_id = ANY($1) AND i.fact_id = ANY($2)",
        )
        .bind(&unproven)
        .bind(cited)
        .fetch_all(&mut **tx)
        .await?;
        moving.extend(unproven);
        moving.extend(following);
    }
    moving.sort_unstable();
    moving.dedup();
    Ok(moving)
}

/// Attestation recompute scheduled by delete or undelete (RC-010): the fact ids and the task queued for those no other task was waiting with (RC-027).
#[derive(Debug)]
pub struct DeferredReattest {
    kb_id: Uuid,
    fact_ids: Vec<Uuid>,
    job_id: Option<i64>,
}

/// Attestation recompute does not run inside the delete transaction (RC-010): that transaction starts by locking the source row, and recomputing a document that references thousands of facts
/// takes tens of seconds, during which every push from the same source queues behind that lock. Neither does the narrowing that picks the facts
/// (RC-026): it runs in a transaction of its own ([`narrow_reattest_task`]), which queues one `reattest_facts`, committed together with the narrowing
/// — if the process exits after the commit, the task is still there.
///
/// A fact already in a `reattest_facts` of this base that waits for a worker and has never been tried (a failed task put back by hand keeps its error) is left out of the new task (RC-027): that task reads the
/// evidence when it runs, which is after this commit. A typed row and the source statements it follows go together, and so do the facts on one
/// uniqueness timeline: they are left to a waiting task only when one task holds all of them, because one task recomputes the statements before
/// the rows that follow them, and recomputes every fact of a timeline before it tidies that timeline. One waiting task per
/// group is enough: only that one is held `FOR SHARE` until this commit, so no worker starts it in between (a claim skips a held row). A task being
/// claimed right now is skipped here, and the next waiting task, or the new one, takes the group.
///
/// `inline`: the caller recomputes these facts itself after the commit ([`settle_reattest`]) and then removes the task. Such a task is marked and
/// never takes over another delete's or push's facts: once its recompute has read the evidence, nothing would run them again
///
/// `derive`: the delete or the restore voided or revived facts, so a derivation run is owed whether or not a witness moves (RC-033). The new task
/// is marked with it, and is queued even when a waiting task took all the facts, so the mark is not lost
async fn defer_reattest_tx(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    fact_ids: &[Uuid],
    inline: bool,
    derive: bool,
) -> AppResult<Option<DeferredReattest>> {
    if fact_ids.is_empty() {
        return Ok(None);
    }
    let groups = recompute_groups_tx(tx, fact_ids).await?;
    let waiting: Vec<i64> = sqlx::query_scalar(
        "SELECT g.ord
           FROM jsonb_array_elements($2) WITH ORDINALITY AS g(ids, ord)
          CROSS JOIN LATERAL (SELECT j.id FROM jobs j
                               WHERE j.kind = 'reattest_facts' AND j.status = 'queued' AND j.attempts = 0 AND j.last_error IS NULL
                                 AND j.payload->>'kb_id' = $1 AND NOT j.payload ? 'inline'
                                 AND j.payload->'fact_ids' @> g.ids
                               LIMIT 1
                                 FOR SHARE OF j SKIP LOCKED) w",
    )
    .bind(kb_id.to_string())
    .bind(serde_json::json!(groups))
    .fetch_all(&mut **tx)
    .await?;
    let waiting: std::collections::HashSet<usize> =
        waiting.into_iter().map(|ord| ord as usize - 1).collect();
    let fresh: Vec<Uuid> = groups
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !waiting.contains(i))
        .flat_map(|(_, group)| group)
        .collect();
    let job_id = if fresh.is_empty() && !derive {
        None
    } else {
        let mut payload = serde_json::json!({ "kb_id": kb_id, "fact_ids": fresh });
        if inline {
            payload["inline"] = true.into();
        }
        if derive {
            payload["derive"] = true.into();
        }
        Some(crate::jobs::enqueue_with_max_attempts_tx(tx, "reattest_facts", payload, 3).await?)
    };
    Ok(Some(DeferredReattest {
        kb_id,
        fact_ids: fact_ids.to_vec(),
        job_id,
    }))
}

/// The task kind that thins out the recompute tasks queued before RC-027 (RC-031); migration 9023 queues one
pub const COMPACT_REATTEST_KIND: &str = "compact_reattest_facts";

/// What [`compact_waiting_reattests`] did: tasks that lost facts, tasks removed because another task holds all of them, facts taken out,
/// bases whose pass failed
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Compacted {
    pub shrunk: usize,
    pub removed: usize,
    pub facts: usize,
    /// Bases left as they were because their pass failed (logged)
    pub failed_bases: usize,
}

/// Leaves each fact in one waiting `reattest_facts` task (RC-031): the tasks queued before RC-027 each hold their facts, so a fact sits in
/// many of them and every copy recomputes all of its evidence.
///
/// Base by base, it notes once which waiting, untried task holds which fact, with the task's place in the claim order (`run_at`, then id),
/// in a table of its connection. Then it visits every such task once, the last to be claimed first, each in its own transaction under a
/// `FOR UPDATE SKIP LOCKED` lock. Its facts split into the groups of RC-027; a group with a typed row that follows source statements stays,
/// so the row never runs before a waiting recompute of one of its statements. Another group leaves the task when a task claimed before it still
/// waits untried and holds all of the group: the first such task in claim order takes it, held `FOR SHARE` until this commit as in RC-027,
/// so no worker starts it in between and it reads the evidence after every cause of the visited task (one being claimed right now is
/// skipped and the next one is tried). A task left without facts is removed; a task skipped because another transaction held it is tried
/// once more at the end. A group only moves to a task claimed earlier, so it ends in the earliest waiting task that holds it. A fact list
/// that is not a list of ids is left alone and takes nothing over (a worker would fail on it), and a base whose pass fails is logged and
/// the next one runs
pub async fn compact_waiting_reattests(pool: &PgPool) -> AppResult<Compacted> {
    let bases: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT payload->>'kb_id' FROM jobs
          WHERE kind = 'reattest_facts' AND status = 'queued' AND payload->>'kb_id' IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;
    let mut done = Compacted::default();
    for base in bases {
        let Ok(kb_id) = base.parse::<Uuid>() else {
            continue;
        };
        // One base that fails leaves the others to run: a retry of the whole task would be due only after the backlog it is meant to thin
        match compact_waiting_reattests_of(pool, kb_id).await {
            Ok(of_base) => {
                done.shrunk += of_base.shrunk;
                done.removed += of_base.removed;
                done.facts += of_base.facts;
            }
            Err(error) => {
                tracing::warn!(%kb_id, %error, "waiting reattest tasks of this base not compacted");
                done.failed_bases += 1;
            }
        }
    }
    Ok(done)
}

/// The waiting tasks [`compact_waiting_reattests`] may thin out and hand groups to: untried (RC-027), not settled by a direct delete
macro_rules! compactable {
    () => {
        "j.kind = 'reattest_facts' AND j.status = 'queued' AND j.attempts = 0 AND j.last_error IS NULL
         AND NOT j.payload ? 'inline' AND j.payload->>'kb_id' = $1"
    };
}

/// [`compact_waiting_reattests`] for the waiting tasks of one base
pub async fn compact_waiting_reattests_of(pool: &PgPool, kb_id: Uuid) -> AppResult<Compacted> {
    let mut conn = pool.acquire().await?;
    // The notes live in a temporary table of this connection: close it rather than hand it back, so the table goes with it on every path
    conn.close_on_drop();
    let tasks: Vec<i64> = sqlx::query_scalar(concat!(
        "SELECT j.id FROM jobs j WHERE ",
        compactable!(),
        " ORDER BY j.run_at DESC, j.id DESC"
    ))
    .bind(kb_id.to_string())
    .fetch_all(&mut *conn)
    .await?;
    // Which waiting task holds which fact, in a table of this connection only: each lookup below reads the holders of one fact in claim order
    sqlx::query("DROP TABLE IF EXISTS pg_temp.reattest_holders")
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "CREATE TEMP TABLE reattest_holders (fact uuid NOT NULL, run_at timestamptz NOT NULL, task bigint NOT NULL)",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query(concat!(
        "INSERT INTO reattest_holders (fact, run_at, task)
         SELECT DISTINCT t.id::uuid, j.run_at, j.id
           FROM jobs j
          CROSS JOIN LATERAL jsonb_array_elements_text(CASE WHEN jsonb_typeof(j.payload->'fact_ids') = 'array'
                                                           THEN j.payload->'fact_ids' ELSE '[]' END) AS t(id)
          WHERE jsonb_typeof(j.payload->'fact_ids') = 'array'
            AND NOT EXISTS (SELECT 1 FROM jsonb_array_elements_text(CASE WHEN jsonb_typeof(j.payload->'fact_ids') = 'array'
                                                                    THEN j.payload->'fact_ids' ELSE '[]' END) AS e(id)
                             WHERE e.id IS NULL OR e.id !~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$') AND ",
        compactable!(),
        ""
    ))
    .bind(kb_id.to_string())
    .execute(&mut *conn)
    .await?;
    sqlx::query("CREATE INDEX ON pg_temp.reattest_holders (fact, run_at, task)")
        .execute(&mut *conn)
        .await?;
    sqlx::query("ANALYZE pg_temp.reattest_holders")
        .execute(&mut *conn)
        .await?;
    let mut done = Compacted::default();
    let mut skipped = Vec::new();
    for task in tasks {
        if !compact_one(&mut conn, kb_id, task, &mut done).await? {
            skipped.push(task);
        }
    }
    for task in skipped {
        compact_one(&mut conn, kb_id, task, &mut done).await?;
    }
    sqlx::query("DROP TABLE IF EXISTS pg_temp.reattest_holders")
        .execute(&mut *conn)
        .await?;
    Ok(done)
}

/// One task of [`compact_waiting_reattests_of`]; false when another transaction held it
async fn compact_one(
    conn: &mut sqlx::pool::PoolConnection<Postgres>,
    kb_id: Uuid,
    task: i64,
    done: &mut Compacted,
) -> AppResult<bool> {
    let mut tx = sqlx::Acquire::begin(&mut **conn).await?;
    let row: Option<(serde_json::Value, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(concat!(
        "SELECT j.payload, j.run_at FROM jobs j WHERE j.id = $2 AND ",
        compactable!(),
        " FOR UPDATE SKIP LOCKED"
    ))
    .bind(kb_id.to_string())
    .bind(task)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((payload, run_at)) = row else {
        // gone, claimed, or held by another transaction right now: only the last is worth a second look
        let waits: bool = sqlx::query_scalar(concat!(
            "SELECT EXISTS (SELECT 1 FROM jobs j WHERE j.id = $2 AND ",
            compactable!(),
            ")"
        ))
        .bind(kb_id.to_string())
        .bind(task)
        .fetch_one(&mut *tx)
        .await?;
        return Ok(!waits);
    };
    let fact_ids: Vec<Uuid> =
        serde_json::from_value(payload.get("fact_ids").cloned().unwrap_or_default())
            .unwrap_or_default();
    if fact_ids.is_empty() {
        return Ok(true);
    }
    let groups = recompute_groups_tx(&mut tx, &fact_ids).await?;
    // A typed row that follows source statements stays where it is, with its group: moved ahead, it could run before a waiting task
    // that recomputes one of its statements, and read that statement's old witness. A statement's own recompute does not redo the rows
    // that follow it
    let following: std::collections::HashSet<Uuid> = sqlx::query_scalar(
        "SELECT fact_id FROM typed_fact_sources WHERE fact_id = ANY($1)
         UNION
         SELECT fact_id FROM implied_fact_sources WHERE fact_id = ANY($1) AND statement_id IS NOT NULL",
    )
    .bind(&fact_ids)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .collect();
    let movable: Vec<&[Uuid]> = groups
        .iter()
        .map(|group| {
            if group.iter().any(|f| following.contains(f)) {
                &[][..]
            } else {
                &group[..]
            }
        })
        .collect();
    let handed: Vec<i64> = sqlx::query_scalar(concat!("SELECT g.ord
           FROM jsonb_array_elements($2) WITH ORDINALITY AS g(ids, ord)
          CROSS JOIN LATERAL (SELECT j.id FROM pg_temp.reattest_holders h JOIN jobs j ON j.id = h.task
                               WHERE h.fact = (g.ids->>0)::uuid AND (h.run_at, h.task) < ($3, $4) AND ", compactable!(), "
                                 AND j.payload->'fact_ids' @> g.ids
                               ORDER BY h.run_at, h.task
                               LIMIT 1
                                 FOR SHARE OF j SKIP LOCKED) w"))
    .bind(kb_id.to_string())
    .bind(serde_json::json!(movable))
    .bind(run_at)
    .bind(task)
    .fetch_all(&mut *tx)
    .await?;
    if handed.is_empty() {
        return Ok(true);
    }
    let handed: std::collections::HashSet<usize> =
        handed.into_iter().map(|ord| ord as usize - 1).collect();
    let kept: Vec<Uuid> = groups
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !handed.contains(i))
        .flat_map(|(_, group)| group)
        .collect();
    done.facts += fact_ids.len() - kept.len();
    // A task marked as owing a derivation stays, without facts, so the mark is not lost (RC-033)
    let owes = payload.get("derive").and_then(|v| v.as_bool()) == Some(true);
    if kept.is_empty() && !owes {
        sqlx::query("DELETE FROM jobs WHERE id = $1")
            .bind(task)
            .execute(&mut *tx)
            .await?;
        done.removed += 1;
    } else {
        sqlx::query(
            "UPDATE jobs SET payload = jsonb_set(payload, '{fact_ids}', $2), updated_at = now() WHERE id = $1",
        )
        .bind(task)
        .bind(serde_json::json!(kept))
        .execute(&mut *tx)
        .await?;
        done.shrunk += 1;
    }
    tx.commit().await?;
    Ok(true)
}

/// These facts split into groups that are left to a waiting task only as a whole (RC-027): a typed row (materialized or implied) together with
/// the source statements among these facts that it follows, and the facts on one uniqueness timeline, joined across shared members. Every other
/// fact is a group of its own
async fn recompute_groups_tx(
    tx: &mut Transaction<'_, Postgres>,
    fact_ids: &[Uuid],
) -> AppResult<Vec<Vec<Uuid>>> {
    let links: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT ts.fact_id, ts.statement_id FROM typed_fact_sources ts
          WHERE ts.fact_id = ANY($1) AND ts.statement_id = ANY($1)
         UNION
         SELECT i.fact_id, i.statement_id FROM implied_fact_sources i
          WHERE i.fact_id = ANY($1) AND i.statement_id = ANY($1)",
    )
    .bind(fact_ids)
    .fetch_all(&mut **tx)
    .await?;
    // Facts on one uniqueness timeline: a recompute tidies the whole timeline and may rewrite a row it did not recompute into a new one, which a
    // task holding the old id would then miss. The key is the timeline's lock scope (`temporal::Timeline`)
    let placed: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT f.id,
                CASE WHEN r.functional AND r.inverse_functional THEN 'both:' || f.predicate_id
                     WHEN r.functional THEN 'subject:' || f.predicate_id || ':' || f.subject_id
                     ELSE 'object:' || f.predicate_id || ':' || coalesce(f.object_id::text, '') END
           FROM facts f JOIN relation_types r ON r.id = f.predicate_id
          WHERE f.id = ANY($1) AND r.temporal = 'state' AND (r.functional OR r.inverse_functional)",
    )
    .bind(fact_ids)
    .fetch_all(&mut **tx)
    .await?;
    let mut first_on: std::collections::HashMap<String, Uuid> = Default::default();
    let mut links = links;
    for (fact, timeline) in placed {
        match first_on.get(&timeline) {
            Some(first) => links.push((fact, *first)),
            None => {
                first_on.insert(timeline, fact);
            }
        }
    }
    let index: std::collections::HashMap<Uuid, usize> =
        fact_ids.iter().enumerate().map(|(i, f)| (*f, i)).collect();
    let mut parent: Vec<usize> = (0..fact_ids.len()).collect();
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    for (row, statement) in links {
        let (a, b) = (
            root(&mut parent, index[&row]),
            root(&mut parent, index[&statement]),
        );
        parent[a.max(b)] = a.min(b);
    }
    let mut groups: std::collections::BTreeMap<usize, Vec<Uuid>> = Default::default();
    for (i, fact) in fact_ids.iter().enumerate() {
        let r = root(&mut parent, i);
        groups.entry(r).or_default().push(*fact);
    }
    Ok(groups.into_values().collect())
}

/// After commit, with the source row released, run the queued recompute right away: when it returns, attestations and timelines have caught up, same
/// promise as before; then remove the task if it has not been claimed yet. If a worker claimed it first, that is fine too: the recompute only writes values that differ.
/// No other delete or push leaves its facts to this task (it is queued `inline`, RC-027), so removing it loses nothing
async fn settle_reattest(pool: &PgPool, deferred: Option<DeferredReattest>) -> AppResult<()> {
    let Some(deferred) = deferred else {
        return Ok(());
    };
    reattest_facts(pool, deferred.kb_id, &deferred.fact_ids).await?;
    if let Some(job_id) = deferred.job_id {
        sqlx::query("DELETE FROM jobs WHERE id = $1 AND status = 'queued'")
            .bind(job_id)
            .execute(pool)
            .await?;
    }
    Ok(())
}

/// The `narrow_reattest` task a delete or a restore queued (RC-010): the lists the narrowing reads, and the task to remove once the caller has run it
#[derive(Debug)]
struct QueuedNarrowing {
    job_id: i64,
    cited: Vec<Uuid>,
    always: Vec<Uuid>,
    derive: bool,
}

/// Queues the narrowing of a delete or a restore (RC-026) as one `narrow_reattest` task, committed with the change: it takes up to 21 s, and
/// the transaction that locks the source row must not hold every push to that source for that long (RC-010). `None` when there is nothing
/// to narrow. `always`: the facts the change voided or revived, which are recomputed whatever their witness. `derive`: it did void or
/// revive some, so a derivation run is owed (RC-033)
async fn queue_narrowing_tx(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    document_id: Uuid,
    cited: &[Uuid],
    always: &[Uuid],
    derive: bool,
) -> AppResult<Option<QueuedNarrowing>> {
    if cited.is_empty() && always.is_empty() {
        return Ok(None);
    }
    let payload = serde_json::json!({
        "kb_id": kb_id,
        "document_id": document_id,
        "cited": cited,
        "always": always,
        "derive": derive,
    });
    let job_id =
        crate::jobs::enqueue_with_max_attempts_tx(tx, "narrow_reattest", payload, 3).await?;
    Ok(Some(QueuedNarrowing {
        job_id,
        cited: cited.to_vec(),
        always: always.to_vec(),
        derive,
    }))
}

/// Narrows the facts to recompute and queues their `reattest_facts` task in a transaction of its own, which never locks a `sources` row
/// (RC-010, RC-026). It locks the facts' timelines first, as the delete did and as [`reattest_facts`] does, so the narrowing's `FOR SHARE`
/// on a fact never crosses a recompute that is writing the same timeline. `inline`: the caller recomputes them itself after this
/// ([`settle_reattest`], RC-027)
async fn narrow_reattest_in_own_tx(
    pool: &PgPool,
    kb_id: Uuid,
    document_id: Uuid,
    cited: &[Uuid],
    always: &[Uuid],
    derive: bool,
    inline: bool,
) -> AppResult<Option<DeferredReattest>> {
    let mut tx = pool.begin().await?;
    let touched: Vec<Uuid> = cited.iter().chain(always).copied().collect();
    let timelines = crate::temporal::timelines_of(&mut *tx, kb_id, &touched, None).await?;
    crate::temporal::lock_timelines(&mut tx, kb_id, &timelines).await?;
    let moving = witnesses_that_can_move_tx(&mut tx, kb_id, document_id, cited, always).await?;
    let deferred = defer_reattest_tx(&mut tx, kb_id, &moving, inline, derive).await?;
    tx.commit().await?;
    Ok(deferred)
}

/// The `narrow_reattest` task (RC-010): the narrowing a delete or a restore queued, which queues the `reattest_facts` task the single
/// transaction used to queue. A document purged in between changes nothing: the narrowing reads facts and evidence, not the document row
pub async fn narrow_reattest_task(
    pool: &PgPool,
    kb_id: Uuid,
    document_id: Uuid,
    cited: &[Uuid],
    always: &[Uuid],
    derive: bool,
) -> AppResult<()> {
    narrow_reattest_in_own_tx(pool, kb_id, document_id, cited, always, derive, false).await?;
    Ok(())
}

/// After commit, run the queued narrowing and then its recompute right away, so attestations are current when the caller returns; then remove
/// the narrowing task if it has not been claimed yet. If a worker claimed it first, that is fine too: the recompute only writes values that differ
async fn settle_narrowing(
    pool: &PgPool,
    kb_id: Uuid,
    document_id: Uuid,
    narrowing: Option<QueuedNarrowing>,
) -> AppResult<()> {
    let Some(narrowing) = narrowing else {
        return Ok(());
    };
    let deferred = narrow_reattest_in_own_tx(
        pool,
        kb_id,
        document_id,
        &narrowing.cited,
        &narrowing.always,
        narrowing.derive,
        true,
    )
    .await?;
    settle_reattest(pool, deferred).await?;
    sqlx::query("DELETE FROM jobs WHERE id = $1 AND status = 'queued'")
        .bind(narrowing.job_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Recomputes these facts' attestations from the evidence still present; their timelines are then put back in order (`reattest_facts` task, RC-010).
/// Runs in its own transaction: first lock the timelines in a fixed order (the same order as delete), without touching the source row.
///
/// Returns whether it wrote anything: a witness, or a row a timeline rewrote or sent to review (RC-033)
pub async fn reattest_facts(pool: &PgPool, kb_id: Uuid, fact_ids: &[Uuid]) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    let timelines = crate::temporal::timelines_of(&mut *tx, kb_id, fact_ids, None).await?;
    crate::temporal::lock_timelines(&mut tx, kb_id, &timelines).await?;
    let moved = reattest_tx(&mut tx, kb_id, fact_ids).await?;
    let tidied = crate::temporal::tidy_timelines_tx(&mut tx, kb_id, &timelines).await?;
    tx.commit().await?;
    Ok(moved || !tidied.corrected.is_empty() || tidied.conflicts > 0)
}

/// The `reattest_facts` task (RC-010): [`reattest_facts`], then one derivation run for the base, unless one is queued already (RC-022)
/// or the base does not derive. The run is queued when the recompute wrote something, or when one is `owed`: the task's cause voided or
/// revived facts, or this is a second attempt, whose first may have written and stopped before it queued. A recompute that wrote nothing and
/// owes nothing leaves the derivations as they were and queues none (RC-033): on the internal cluster on 2026-12-04, 99 of 100 waiting
/// recomputes changed nothing, and the run each one queued read the whole of `facts`, one after the other without a pause. Returns
/// whether a run was queued
pub async fn reattest_facts_task(
    pool: &PgPool,
    kb_id: Uuid,
    fact_ids: &[Uuid],
    owed: bool,
) -> AppResult<bool> {
    let wrote = reattest_facts(pool, kb_id, fact_ids).await?;
    if !(wrote || owed) || !crate::kbs::get(pool, kb_id).await?.materialize_inferences {
        return Ok(false);
    }
    Ok(crate::jobs::enqueue_unless_queued(
        pool,
        "materialize_inferences",
        serde_json::json!({ "kb_id": kb_id }),
    )
    .await?
    .is_some())
}

/// Locks the existing facts that reference this document, and their uniqueness timelines, then returns.
///
/// **Read again after locking** (#679 third review round): while waiting for the lock, a timeline recompute may have rewritten one row into
/// a new row; the first read got the old id. Voiding with the old list would leave the new row alive while its sources were already deleted.
/// Rewrites only happen under the timeline locks, so the list does not change once locked. If a row read again lands on a timeline that is not locked
/// (a retraction merge sent it back to its source entity), lock those as well
///
/// `also`: other facts to lock together (the ones to revive on undelete). **Lock everything in one pass**: lock the referencing ones first,
/// then the ones to revive; taking the locks in two rounds would let another transaction that takes the same two locks in order deadlock with it
async fn lock_cited_timelines(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    document_id: Uuid,
    also: &[Uuid],
) -> AppResult<(Vec<Uuid>, Vec<crate::temporal::Timeline>)> {
    let cited_sql = "SELECT DISTINCT f.id FROM facts f
                       JOIN fact_evidence fe ON fe.fact_id = f.id
                      WHERE f.kb_id = $1 AND f.invalidated_at IS NULL AND fe.document_id = $2";
    let cited: Vec<Uuid> = sqlx::query_scalar(cited_sql)
        .bind(kb_id)
        .bind(document_id)
        .fetch_all(&mut **tx)
        .await?;
    let first: Vec<Uuid> = cited.iter().chain(also).copied().collect();
    let mut timelines = crate::temporal::timelines_of(&mut **tx, kb_id, &first, None).await?;
    crate::temporal::lock_timelines(tx, kb_id, &timelines).await?;
    let cited: Vec<Uuid> = sqlx::query_scalar(cited_sql)
        .bind(kb_id)
        .bind(document_id)
        .fetch_all(&mut **tx)
        .await?;
    let late: Vec<_> = crate::temporal::timelines_of(&mut **tx, kb_id, &cited, None)
        .await?
        .into_iter()
        .filter(|t| !timelines.contains(t))
        .collect();
    if !late.is_empty() {
        crate::temporal::lock_timelines(tx, kb_id, &late).await?;
        timelines.extend(late);
    }
    Ok((cited, timelines))
}

/// Undoes a delete: the document, the chunks tagged by this delete, and the facts voided by it are revived in place, same shape as `revert_merge`.
///
/// Only revives what is on the `document_deletions` list (including the list from the last shared-source deletion) —
/// older chunk versions, and facts voided before the delete,
/// are not on the list. All three paths go through here: a person clicks undo, a sync hits a tombstone, or the same content is re-uploaded
pub async fn restore(pool: &PgPool, kb_id: Uuid, id: Uuid) -> AppResult<Document> {
    let mut tx = pool.begin().await?;
    let (document, narrowing) = restore_tx(&mut tx, kb_id, id, true).await?;
    tx.commit().await?;
    settle_narrowing(pool, kb_id, id, narrowing).await?;
    Ok(document)
}

/// [`restore`] for a push that finds its document in the trash (RC-021): the document and its facts are live when this returns, and the recompute of their
/// attestations is left to the `narrow_reattest` task that was committed with the restore, which a worker runs, and the `reattest_facts` task that one queues. The caller's wait is the restore, not the
/// recompute, which on a busy store takes tens of seconds to minutes (454 s at most on the internal cluster, 2026-12-01).
///
/// `same_content`: the push brings the bytes the document held. When it does not, the caller replaces the content and its date after this,
/// so every fact citing the document is recomputed rather than only those whose witness the old date can move (RC-026)
pub async fn restore_queueing_reattest(
    pool: &PgPool,
    kb_id: Uuid,
    id: Uuid,
    same_content: bool,
) -> AppResult<Document> {
    let mut tx = pool.begin().await?;
    let (document, _queued) = restore_tx(&mut tx, kb_id, id, same_content).await?;
    // The push found the document again: its missing mark goes with the restore, in one transaction, so a cleanup running beside the push
    // never sees it live and still marked, and deletes it a second time (RC-024)
    sqlx::query(
        "UPDATE documents SET missing_since = NULL WHERE id = $1 AND missing_since IS NOT NULL",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(document)
}

/// `narrow`: queue one `narrow_reattest` task that picks the facts whose witness the restore can move (RC-026), run in a transaction of its
/// own after this one (RC-010); `false` when the caller changes the document's content or date in the same transaction after this, so the
/// witnesses would be read against a date that is about to change, and every touched fact is queued for the recompute instead. Returns the
/// queued narrowing, for a caller that runs it itself after the commit ([`settle_narrowing`])
async fn restore_tx(
    tx: &mut Transaction<'_, Postgres>,
    kb_id: Uuid,
    id: Uuid,
    narrow: bool,
) -> AppResult<(Document, Option<QueuedNarrowing>)> {
    lock_document_source_tx(tx, id).await?;
    // The document and the facts voided by this delete share the same transaction time; remember it before clearing the tombstone.
    let deleted_at = sqlx::query_scalar::<_, Option<DateTime<Utc>>>(
        "SELECT deleted_at FROM documents WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .flatten();
    let row: Option<(Uuid, Vec<Uuid>, Vec<Uuid>)> = sqlx::query_as(
        "SELECT id, invalidated_facts, superseded_chunks FROM document_deletions
          WHERE document_id = $1 AND kb_id = $2 AND reverted_at IS NULL
          ORDER BY created_at DESC LIMIT 1",
    )
    .bind(id)
    .bind(kb_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((deletion_id, fact_ids, chunk_ids)) = row else {
        return Err(AppError::Conflict("Document is not deleted".into()));
    };
    // Once restored, it no longer counts as evicted by decay (RC-003)
    sqlx::query("DELETE FROM decay_evictions WHERE document_id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    // Purged items have nothing to revive: the chunks and the original are both gone
    let purged: bool =
        sqlx::query_scalar("SELECT purged_at IS NOT NULL FROM documents WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    if purged {
        return Err(AppError::Conflict(
            "The document's content was purged; there is nothing to restore".into(),
        ));
    }
    let hit = sqlx::query(
        "UPDATE documents SET deleted_at = NULL, updated_at = now()
          WHERE id = $1 AND kb_id = $2 AND deleted_at IS NOT NULL",
    )
    .bind(id)
    .bind(kb_id)
    .execute(&mut **tx)
    .await?;
    if hit.rows_affected() == 0 {
        return Err(AppError::Conflict("Document is not deleted".into()));
    }
    // An extraction stopped by the deletion must be queued again on restore: otherwise the document stays queued/extracting
    // while its job has failed, and nobody extracts it again. Other states (no extraction, extraction done) do not queue one out of nothing
    let graph_status: Option<String> =
        sqlx::query_scalar("SELECT graph_status FROM documents WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    if matches!(graph_status.as_deref(), Some("queued" | "extracting")) {
        sqlx::query(
            "UPDATE documents SET graph_status = 'queued', graph_error = NULL, updated_at = now()
              WHERE id = $1",
        )
        .bind(id)
        .execute(&mut **tx)
        .await?;
        crate::jobs::enqueue_extraction_tx(
            tx,
            serde_json::json!({ "document_id": id, "proposed_by": null, "proposed_token": null }),
        )
        .await?;
    }
    sqlx::query("UPDATE chunks SET superseded_at = NULL WHERE id = ANY($1)")
        .bind(&chunk_ids)
        .execute(&mut **tx)
        .await?;
    // When A and B both attest a fact, only B, deleted last, records the fact in the voided list. Restoring A should also bring it back,
    // but only trusts the voided time left by the delete transaction; facts retracted separately later cannot be revived from the old list.
    let shared: Vec<(Uuid, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT DISTINCT f.id, f.invalidated_at FROM facts f
           JOIN fact_evidence fe ON fe.fact_id = f.id
          WHERE f.kb_id = $1 AND fe.document_id = $2 AND f.invalidated_at IS NOT NULL
            AND EXISTS (SELECT 1 FROM document_deletions dd
                         JOIN documents d ON d.id = dd.document_id
                        WHERE dd.kb_id = $1 AND dd.reverted_at IS NULL
                          AND f.id = ANY(dd.invalidated_facts)
                          AND f.invalidated_at = d.deleted_at)",
    )
    .bind(kb_id)
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    let (shared_ids, shared_stamps): (Vec<_>, Vec<_>) = shared.into_iter().unzip();
    let restored: Vec<Uuid> = fact_ids.iter().chain(&shared_ids).copied().collect();
    // Revived facts return to their own timelines; facts that reference this document still have their ordering dates restored.
    // Lock first, then revive, then recompute (same as delete); if a fact is voided again while waiting for the lock, do not overwrite the new decision.
    let (cited, _timelines) = lock_cited_timelines(tx, kb_id, id, &restored).await?;
    let revived: Vec<Uuid> = sqlx::query_scalar(REVIVED_FACTS_SQL)
        .bind(&fact_ids)
        .bind(&shared_ids)
        .bind(&shared_stamps)
        .bind(deleted_at)
        .bind(&restored)
        .fetch_all(&mut **tx)
        .await?;
    sqlx::query("UPDATE facts SET invalidated_at = NULL WHERE id = ANY($1)")
        .bind(&revived)
        .execute(&mut **tx)
        .await?;
    let touched: Vec<Uuid> = cited.iter().chain(&restored).copied().collect();
    let narrowing = if narrow {
        queue_narrowing_tx(tx, kb_id, id, &touched, &restored, !revived.is_empty()).await?
    } else {
        defer_reattest_tx(tx, kb_id, &touched, false, !revived.is_empty()).await?;
        None
    };
    sqlx::query("UPDATE document_deletions SET reverted_at = now() WHERE id = $1")
        .bind(deletion_id)
        .execute(&mut **tx)
        .await?;
    let document = sqlx::query_as("SELECT * FROM documents WHERE id = $1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    Ok((document, narrowing))
}

/// The output of one real delete. `blobs` are the original-content fingerprints owned exclusively by this document (including its history versions); those still referenced elsewhere
/// are not on the list. BlobStore is server-side, so file deletion is done by the caller
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeReport {
    pub blobs: Vec<String>,
    pub chunks: u64,
}

/// The facts one delete voided that a restore revives, locked: `$1` its own list at the delete's time `$4`, `$2`/`$3`
/// the facts it shares with another delete, each at the time that delete left. `$5` names every candidate, so the rows
/// are found by primary key; without it the `OR` over a subquery read every fact of every base while the restore held
/// its source's row, and every push to that source waited for it. Only the rows to revive are locked, in id order and
/// no stronger than the update needs, so two restores sharing facts take them in one order (RC-020).
pub(crate) const REVIVED_FACTS_SQL: &str = "SELECT id FROM facts
          WHERE id = ANY($5) AND invalidated_at IS NOT NULL
            AND ((id = ANY($1) AND invalidated_at = $4) OR (id, invalidated_at) IN
                 (SELECT * FROM unnest($2::uuid[], $3::timestamptz[])))
          ORDER BY id FOR NO KEY UPDATE";

async fn lock_document_source_tx(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> AppResult<()> {
    // Match RSS ordering: source, then activation/entry/document, never reverse it.
    sqlx::query("SELECT id FROM sources WHERE id = (SELECT source_id FROM documents WHERE id = $1) FOR UPDATE")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Real delete (#268, second half): actually wipes the content, **only open for documents already deleted, not reversible**.
///
/// Deleting is an event and reversible ([`delete`] / [`restore`]); this is a different action: chunk rows are removed
/// (evidence quotes cascade with the foreign key), version rows are removed, and the document row is kept as a tombstone with `purged_at` set. `external_key`
/// is cleared — the identity is released, so if the sync source still has this document, the next sync ingests it again as a new document; the same content
/// can also be uploaded again (the unique index only covers rows not purged). Facts stay voided, and the `document_deletions` entry stays on record:
/// "this document once existed, was deleted at some point, and purged at another"
pub async fn purge(pool: &PgPool, kb_id: Uuid, id: Uuid) -> AppResult<PurgeReport> {
    let mut tx = pool.begin().await?;
    lock_document_source_tx(&mut tx, id).await?;
    type Stamp = Option<chrono::DateTime<chrono::Utc>>;
    let row: Option<(String, Stamp, Stamp)> = sqlx::query_as(
        "SELECT sha256, deleted_at, purged_at FROM documents
          WHERE id = $1 AND kb_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(kb_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((sha, deleted_at, purged_at)) = row else {
        return Err(AppError::NotFound);
    };
    if purged_at.is_some() {
        return Err(AppError::Conflict("The document was already purged".into()));
    }
    if deleted_at.is_none() {
        return Err(AppError::Conflict(
            "Delete the document before purging it".into(),
        ));
    }
    let mut shas: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT sha256 FROM document_versions WHERE document_id = $1")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
    if !shas.contains(&sha) {
        shas.push(sha);
    }
    let chunks = sqlx::query("DELETE FROM chunks WHERE document_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    sqlx::query("DELETE FROM document_versions WHERE document_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE documents
            SET purged_at = clock_timestamp(), external_key = NULL, text_len = 0, chunk_count = 0,
                updated_at = now()
          WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    // Original content is addressed by content, and other documents (in any store) may share the same one: only hand back the ones no one references anymore.
    //
    // **Decide all fingerprints in one query, and it must be at this position.** The check looks at the state after the version rows are deleted: this document's old versions
    // no longer count as references, so the original content it owns exclusively can be reclaimed. Moving this check
    // before the delete would make every original look referenced, never handed back, with no error at all (#516).
    // Previously each fingerprint was queried once; a document re-parsed thirty times was thirty round trips, all inside the transaction already holding
    // the source lock and the document row lock. Now it is one round trip, and both checks use the sha index from 0043.
    // The list order follows shas: current fingerprints come after the history, as before.
    let blobs: Vec<String> = sqlx::query_scalar(
        "SELECT s FROM unnest($1::text[]) WITH ORDINALITY AS u(s, n)
          WHERE NOT EXISTS (SELECT 1 FROM documents WHERE sha256 = s AND purged_at IS NULL)
            AND NOT EXISTS (SELECT 1 FROM document_versions WHERE sha256 = s)
          ORDER BY n",
    )
    .bind(&shas)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(PurgeReport { blobs, chunks })
}

/// Rebuilds document chunks (inside a transaction, idempotent). Returns (chunk_id, text) for the full-text index.
///
/// Claim-style incremental update: each new chunk is first matched by text against the current chunks — on a match it "claims" the existing row (which only updates
/// seq/offset/version, its identity continues: embedding, extracted_at and evidence links are all refreshed in place,
/// and unchanged paragraphs are neither re-extracted nor wrongly marked "evidence stale"); only unmatched chunks are newly created. Losing old chunks are soft-deleted
/// (superseded_at set) rather than physically removed — fact_evidence references stay intact and old versions can still be replayed,
/// and the embedding is cleared (old versions are not used in retrieval; vectors are the bulk of storage and are not kept).
pub async fn replace_chunks(
    pool: &PgPool,
    kb_id: Uuid,
    document_id: Uuid,
    pieces: &[ChunkPiece],
) -> AppResult<Vec<(String, String)>> {
    Ok(
        replace_chunks_for_snapshot(pool, kb_id, document_id, pieces, None)
            .await?
            .unwrap_or_default(),
    )
}

/// A slow read must not overwrite newer-version chunks, nor refill a deleted document.
/// Returns None when the input is stale; the caller should end this processing run.
pub async fn replace_chunks_if_current(
    pool: &PgPool,
    input: &ProcessingInput,
    pieces: &[ChunkPiece],
) -> AppResult<Option<Vec<(String, String)>>> {
    replace_chunks_for_snapshot(
        pool,
        input.document.kb_id,
        input.document.id,
        pieces,
        Some(input),
    )
    .await
}

async fn replace_chunks_for_snapshot(
    pool: &PgPool,
    kb_id: Uuid,
    document_id: Uuid,
    pieces: &[ChunkPiece],
    input: Option<&ProcessingInput>,
) -> AppResult<Option<Vec<(String, String)>>> {
    let mut tx = pool.begin().await?;
    // Two tasks may process the same document at once. Lock the parent row first, even when there are no chunks yet,
    // so the second task can claim rows the first one wrote, avoiding duplicate inserts.
    //
    // **`FOR NO KEY UPDATE`, not `FOR UPDATE`**: the latter conflicts with the `FOR KEY SHARE` that foreign key checks need,
    // so while this transaction is alive, every child-table insert for this document is blocked (chunks,
    // document_versions, memory::append), and this transaction makes one round trip per chunk: a document with four thousand chunks
    // would hold the lock for four seconds. Mutual exclusion against another `replace_chunks` is the same either way
    if let Some(input) = input {
        if !lock_processing_input_tx(&mut tx, input).await? {
            return Ok(None);
        }
    } else {
        sqlx::query("SELECT id FROM documents WHERE id = $1 FOR NO KEY UPDATE")
            .bind(document_id)
            .execute(&mut *tx)
            .await?;
    }
    let (version,): (i32,) = sqlx::query_as(
        "SELECT COALESCE(MAX(version), 1) FROM document_versions WHERE document_id = $1",
    )
    .bind(document_id)
    .fetch_one(&mut *tx)
    .await?;

    // Claim pool: current chunks grouped by text (identical duplicate chunks are paired as a multiset, each claiming its own)
    // Claims are keyed by "text + source": the same sentence read from the original and recognized on a scanned page is not the same chunk (0040)
    type Stored = (
        Uuid,
        String,
        String,
        Option<String>,
        Option<serde_json::Value>,
    );
    let old: Vec<Stored> = sqlx::query_as(
        "SELECT id, text, origin, origin_model, anchor FROM chunks
              WHERE document_id = $1 AND superseded_at IS NULL",
    )
    .bind(document_id)
    .fetch_all(&mut *tx)
    .await?;
    type ClaimKey = (String, String, Option<String>, Option<String>);
    let key_of = |text: &str,
                  origin: &str,
                  model: Option<&str>,
                  anchor: Option<&serde_json::Value>|
     -> ClaimKey {
        (
            text.to_string(),
            origin.to_string(),
            model.map(str::to_string),
            anchor.map(|a| a.to_string()),
        )
    };
    let mut claim_pool: std::collections::HashMap<ClaimKey, Vec<Uuid>> =
        std::collections::HashMap::new();
    for (id, text, origin, model, anchor) in old {
        claim_pool
            .entry(key_of(&text, &origin, model.as_deref(), anchor.as_ref()))
            .or_default()
            .push(id);
    }

    // First phase: claims (in-place row updates) and the list of inserts to do. New chunks must wait until soft-deletes finish before being inserted,
    // otherwise the "losing" check would soft-delete the new chunks inserted in this round too
    let mut adopted: Vec<Uuid> = Vec::new();
    let mut to_insert: Vec<(Uuid, &ChunkPiece)> = Vec::new();
    let mut out = Vec::with_capacity(pieces.len());
    for piece in pieces {
        let p = &piece.provenance;
        let claimed = claim_pool
            .get_mut(&key_of(
                &piece.text,
                p.origin.as_str(),
                p.model.as_deref(),
                p.anchor.as_ref(),
            ))
            .and_then(|ids| ids.pop());
        if let Some(id) = claimed {
            sqlx::query(
                "UPDATE chunks SET seq = $2, char_start = $3, char_end = $4, doc_version = $5,
                        heading = $6
                 WHERE id = $1",
            )
            .bind(id)
            .bind(piece.seq)
            .bind(piece.char_start)
            .bind(piece.char_end)
            .bind(version)
            .bind(&piece.heading)
            .execute(&mut *tx)
            .await?;
            adopted.push(id);
            out.push((id.to_string(), piece.text.clone()));
        } else {
            let id = Uuid::now_v7();
            to_insert.push((id, piece));
            out.push((id.to_string(), piece.text.clone()));
        }
    }

    // Second phase: losing old chunks (no identical text in the new version) → soft-delete.
    //
    // **Vectors are kept** (0019 open question 2). Previously `embedding = NULL` was set here to save storage,
    // but what that saved was the smaller of the two halves: the chunk **text** is kept anyway (version replay needs it),
    // and a 1024-dimension vector is only a few KB. The cost was that the whole history became unsearchable: the record axis can go back in time,
    // but retrieval only knew the present, so as-of retrieval came back empty from the start.
    //
    // That is the default. In a large store that re-pushes everything on every sync, 3072-dimension vectors are the bigger half; deployments can set
    // `UTOPIA_SUPERSEDED_VECTOR_DAYS` so that `retention::prune_superseded` clears each day the vectors of superseded chunks
    // older than that many days; rows and text are kept as before (0019 revision).
    sqlx::query(
        "UPDATE chunks SET superseded_at = now()
         WHERE document_id = $1 AND superseded_at IS NULL AND NOT (id = ANY($2))",
    )
    .bind(document_id)
    .bind(&adopted)
    .execute(&mut *tx)
    .await?;

    // Third phase: insert the new chunks
    for (id, piece) in to_insert {
        sqlx::query(
            "INSERT INTO chunks
                (id, kb_id, document_id, seq, text, char_start, char_end, doc_version, heading,
                 origin, origin_model, anchor)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(id)
        .bind(kb_id)
        .bind(document_id)
        .bind(piece.seq)
        .bind(&piece.text)
        .bind(piece.char_start)
        .bind(piece.char_end)
        .bind(version)
        .bind(&piece.heading)
        .bind(piece.provenance.origin.as_str())
        .bind(&piece.provenance.model)
        .bind(&piece.provenance.anchor)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Some(out))
}

/// Marks a chunk as extracted as soon as its extraction finishes (claimed chunks carry the marker and skip re-extraction; also lets an interrupted extraction resume).
pub async fn mark_chunk_extracted(pool: &PgPool, chunk_id: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE chunks SET extracted_at = now() WHERE id = $1")
        .bind(chunk_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Single-document re-extraction queue (manual Extract = full forced re-run): clears the incremental markers, retires any running task, sets
/// queued, and creates an extraction task — same semantics as `queue_extraction`, but for one document. Returns the job id.
///
/// The whole thing is one transaction. If the steps were separate, a failure at any step would leave a half state: markers cleared but the epoch not changed,
/// so the old task never notices it has been replaced; or queued set but no task created, so the document is never picked up.
pub async fn queue_extraction_one(pool: &PgPool, document_id: Uuid) -> AppResult<i64> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE chunks SET extracted_at = NULL
         WHERE document_id = $1 AND superseded_at IS NULL",
    )
    .bind(document_id)
    .execute(&mut *tx)
    .await?;
    // Delete old tasks that never started: clicking Extract twice should not pile up two tasks extracting the same document
    sqlx::query(
        "DELETE FROM jobs WHERE kind = ANY($2) AND status = 'queued'
           AND payload->>'document_id' = $1",
    )
    .bind(document_id.to_string())
    .bind(&EXTRACTION_KINDS[..])
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE documents SET graph_status = 'queued', graph_error = NULL,
                extract_epoch = extract_epoch + 1
         WHERE id = $1",
    )
    .bind(document_id)
    .execute(&mut *tx)
    .await?;
    let payload = serde_json::json!({ "document_id": document_id });
    let job_id = crate::jobs::enqueue_extraction_tx(&mut tx, payload).await?;
    tx.commit().await?;
    Ok(job_id)
}

/// Document viewer: all chunks, in order.
pub async fn chunks_full(
    pool: &PgPool,
    document_id: Uuid,
) -> AppResult<Vec<utopia_core::models::ChunkFull>> {
    let rows = sqlx::query_as(
        "SELECT id, seq, text, origin, origin_model, anchor FROM chunks
         WHERE document_id = $1 AND superseded_at IS NULL ORDER BY seq",
    )
    .bind(document_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Chunks for extraction: text plus the embedding already computed during ingestion (reused in v2 extraction, zero extra embed calls).
#[derive(Debug, sqlx::FromRow)]
pub struct ChunkForExtract {
    pub id: Uuid,
    pub seq: i32,
    pub text: String,
    pub embedding: Option<Vector>,
    /// Where this text came from (0040): facts described from a picture cannot rewrite the ledger alone
    pub origin: String,
}

pub async fn chunks_for_extraction(
    pool: &PgPool,
    document_id: Uuid,
) -> AppResult<Vec<ChunkForExtract>> {
    // Only fetch unextracted chunks: claimed unchanged paragraphs carry extracted_at and are skipped (incremental extraction + resumable extraction)
    let rows = sqlx::query_as(
        "SELECT id, seq, text, embedding, origin FROM chunks
         WHERE document_id = $1 AND superseded_at IS NULL AND extracted_at IS NULL
         ORDER BY seq",
    )
    .bind(document_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The **start** of the file: the existing chunk with the smallest seq, whether or not it has been extracted.
///
/// Cannot substitute the first result of [`chunks_for_extraction`]: that is only the first chunk not yet extracted — when a changed file is
/// re-extracted, chunk 7 would get chunk 3, and on retry after a failure the following chunks would get the failed one
pub async fn opening_chunk(pool: &PgPool, document_id: Uuid) -> AppResult<Option<(Uuid, String)>> {
    let row = sqlx::query_as(
        "SELECT id, text FROM chunks
         WHERE document_id = $1 AND superseded_at IS NULL
         ORDER BY seq LIMIT 1",
    )
    .bind(document_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Advances extraction state (also clears the previous run's failure reason — a re-run starts fresh).
pub async fn set_graph_status(pool: &PgPool, id: Uuid, status: &str) -> AppResult<()> {
    sqlx::query(
        "UPDATE documents SET graph_status = $2, graph_error = NULL, updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .execute(pool)
    .await?;
    Ok(())
}

/// Chunks of this document that do not yet have an embedding (id + text).
pub async fn chunks_pending_embedding(
    pool: &PgPool,
    document_id: Uuid,
) -> AppResult<Vec<(Uuid, String)>> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, text FROM chunks
         WHERE document_id = $1 AND embedding IS NULL AND superseded_at IS NULL ORDER BY seq",
    )
    .bind(document_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn set_embeddings(pool: &PgPool, items: &[(Uuid, Vec<f32>)]) -> AppResult<()> {
    set_embeddings_for_input(pool, items, None).await?;
    Ok(())
}

pub async fn set_embeddings_if_current(
    pool: &PgPool,
    input: &ProcessingInput,
    items: &[(Uuid, Vec<f32>)],
) -> AppResult<bool> {
    set_embeddings_for_input(pool, items, Some(input)).await
}

async fn set_embeddings_for_input(
    pool: &PgPool,
    items: &[(Uuid, Vec<f32>)],
    input: Option<&ProcessingInput>,
) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    if let Some(input) = input {
        if !lock_processing_input_tx(&mut tx, input).await? {
            return Ok(false);
        }
    }
    for (id, emb) in items {
        sqlx::query("UPDATE chunks SET embedding = $2 WHERE id = $1")
            .bind(id)
            .bind(Vector::from(emb.clone()))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    // The first time a vector of this dimension is written, the index should be added (0035). If it already exists, this statement is just a lookup
    if let Some((_, first)) = items.first() {
        crate::vector_index::request(pool, crate::vector_index::Target::Chunks, first.len())
            .await?;
    }
    Ok(true)
}

/// Vector nearest-neighbour search (cosine distance). The dimension is written as a literal, both sides cast, `relaxed_order` — three
/// rules, see `vector_index`; whether to use the index is decided by the planner.
///
/// The order is re-sorted in an outer step (`vector_index::RESORT`): under `relaxed_order` the order from the index
/// is only approximately by distance, and when distances tie, the exact path and HNSW each sort on their own — the same question on two plans can return a different first
/// place (#652). Ties are broken by id
///
/// `documents`: only search chunks of these documents. The condition goes inside the nearest-neighbour CTE, since `LIMIT` counts only
/// allowed chunks; outside it, other chunks in the store would fill up the quota first
pub async fn vector_search(
    pool: &PgPool,
    kb_id: Uuid,
    embedding: &[f32],
    limit: i64,
    as_of: Option<DateTime<Utc>>,
    documents: Option<&[Uuid]>,
) -> AppResult<Vec<Uuid>> {
    let dims = embedding.len();
    if dims == 0 {
        return Ok(Vec::new());
    }
    let query_vec = Vector::from(embedding.to_vec());
    let mut tx = pool.begin().await?;
    crate::vector_index::relaxed_order(&mut tx).await?;
    let rows: Vec<(Uuid,)> = sqlx::query_as(&format!(
        "WITH nearest AS MATERIALIZED (
             SELECT id, {distance} AS distance FROM chunks c
             WHERE c.kb_id = $1 AND c.embedding IS NOT NULL AND {live}
               AND {same_dims}{only}
             ORDER BY {order}
             LIMIT $3
         )
         SELECT id FROM nearest ORDER BY {resort}",
        live = crate::record_axis::chunk_live_at("c", as_of.map(|_| 4)),
        only = if documents.is_some() {
            " AND c.document_id = ANY($5)"
        } else {
            ""
        },
        same_dims = crate::vector_index::same_dims("c.embedding", dims),
        distance = crate::vector_index::distance("c.embedding", 2, dims),
        order = crate::vector_index::index_order("c.embedding", 2, dims),
        resort = crate::vector_index::RESORT,
    ))
    .bind(kb_id)
    .bind(&query_vec)
    .bind(limit)
    .bind(as_of)
    .bind(documents)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// Documents allowed when retrieval filters by source: the source's documents that were alive in the store at that time; if `key_prefix` is given, only those whose
/// `external_key` starts with it. The comparison uses `starts_with`: `_` and `%` in a path become wildcards once they go into LIKE
pub async fn ids_in_source(
    pool: &PgPool,
    kb_id: Uuid,
    source_id: Uuid,
    key_prefix: Option<&str>,
    as_of: Option<DateTime<Utc>>,
) -> AppResult<Vec<Uuid>> {
    let rows: Vec<(Uuid,)> = sqlx::query_as(&format!(
        "SELECT d.id FROM documents d
         WHERE d.kb_id = $1 AND d.source_id = $2 AND {doc_live}
           AND ($3::text IS NULL OR starts_with(d.external_key, $3))",
        doc_live = crate::record_axis::document_live_at("d", as_of.map(|_| 4)),
    ))
    .bind(kb_id)
    .bind(source_id)
    .bind(key_prefix)
    .bind(as_of)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// Fetches chunks by a set of ids (with document name and source), keeping the input order.
///
/// `as_of`: record axis (0019) — chunks alive at that moment, documents not yet deleted. A document's deletion
/// is likewise an event on the record axis (#268 left a tombstone), so both conditions go back in time together.
pub async fn chunks_by_ids(
    pool: &PgPool,
    kb_id: Uuid,
    ids: &[Uuid],
    as_of: Option<DateTime<Utc>>,
) -> AppResult<Vec<SourcedChunk>> {
    let rows: Vec<SourcedChunk> = sqlx::query_as(&format!(
        "SELECT c.id, c.document_id, c.seq, c.text, d.filename, d.source_id,
                s.kind AS source_kind, d.external_key
         FROM chunks c JOIN documents d ON d.id = c.document_id
         LEFT JOIN sources s ON s.id = d.source_id
         WHERE c.kb_id = $1 AND c.id = ANY($2)
           AND {live} AND {doc_live}",
        live = crate::record_axis::chunk_live_at("c", as_of.map(|_| 3)),
        doc_live = crate::record_axis::document_live_at("d", as_of.map(|_| 3)),
    ))
    .bind(kb_id)
    .bind(ids)
    .bind(as_of)
    .fetch_all(pool)
    .await?;
    // Restore the RRF ranking order
    let mut by_id: std::collections::HashMap<Uuid, SourcedChunk> =
        rows.into_iter().map(|c| (c.chunk.id, c)).collect();
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}

/// A document's current chunks (with document name), ordered by seq. kb_id goes into the WHERE clause rather than being checked after fetching.
pub async fn chunks_in_document(
    pool: &PgPool,
    kb_id: Uuid,
    document_id: Uuid,
) -> AppResult<Vec<ChunkView>> {
    Ok(sqlx::query_as(
        "SELECT c.id, c.document_id, c.seq, c.text, d.filename
         FROM chunks c JOIN documents d ON d.id = c.document_id
         WHERE c.kb_id = $1 AND c.document_id = $2 AND c.superseded_at IS NULL
         ORDER BY c.seq",
    )
    .bind(kb_id)
    .bind(document_id)
    .fetch_all(pool)
    .await?)
}

/// Batch-queues a full re-extraction: ready documents get their incremental markers cleared → graph_status=queued → extraction task created,
/// returns the ids of documents to extract. If `source_id` is given, limit to that source; otherwise the whole store.
///
/// Documents currently being extracted are requeued too — bumping the epoch "retires" the running task (see
/// `extract_epoch`), so there is no need to skip them, and two workers never extract the same document.
/// Extract tasks that have not started yet are deleted too (payload compared as text: a historical dirty payload cannot be converted to a uuid).
///
/// Creating the task and setting the status happen in one transaction: if done separately, a mid-way error would leave a batch of documents with graph_status=queued
/// and no task — no worker will pick them up, and the UI would sit on "queued" forever.
pub async fn queue_extraction(
    pool: &PgPool,
    kb_id: Uuid,
    source_id: Option<Uuid>,
) -> AppResult<Vec<Uuid>> {
    let mut tx = pool.begin().await?;
    // Documents whose source says not to extract are not queued (the SQL version of `Source::extracts`; both check the same key).
    // This check is enforced in the store rather than at each entry point: full rebuild (`rebuild`), per-source re-extraction, and any future
    // entry point all go through here; schema documents never enter the graph (0035 decision 7, #553)
    let ids: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT d.id FROM documents d
         LEFT JOIN sources s ON s.id = d.source_id
         WHERE d.kb_id = $1 AND d.deleted_at IS NULL AND d.status = 'ready'
           AND ($2::uuid IS NULL OR d.source_id = $2)
           AND NOT coalesce(s.config -> 'extract' = 'false'::jsonb, false)
         ORDER BY d.created_at",
    )
    .bind(kb_id)
    .bind(source_id)
    .fetch_all(&mut *tx)
    .await?;
    let ids: Vec<Uuid> = ids.into_iter().map(|(id,)| id).collect();
    if ids.is_empty() {
        tx.commit().await?;
        return Ok(ids);
    }

    sqlx::query(
        "DELETE FROM jobs WHERE kind = ANY($2) AND status = 'queued'
           AND payload->>'document_id' = ANY($1)",
    )
    .bind(ids.iter().map(|i| i.to_string()).collect::<Vec<_>>())
    .bind(&EXTRACTION_KINDS[..])
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE chunks SET extracted_at = NULL
         WHERE document_id = ANY($1) AND superseded_at IS NULL",
    )
    .bind(&ids)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE documents SET graph_status = 'queued', graph_error = NULL,
                extract_epoch = extract_epoch + 1
         WHERE id = ANY($1)",
    )
    .bind(&ids)
    .execute(&mut *tx)
    .await?;
    let payloads: Vec<_> = ids
        .iter()
        .map(|id| serde_json::json!({ "document_id": id }))
        .collect();
    crate::jobs::enqueue_extractions_tx(&mut tx, &payloads).await?;
    tx.commit().await?;
    Ok(ids)
}

/// Ownership token for an extraction task: incremented on each "start a new extraction round".
///
/// Claiming by graph_status alone is not enough: when an old task reads back, the new task that took over may already have written the status back to
/// extracting, so the old task would wrongly think it is still in charge. The epoch increases monotonically, so an old task sees at once that it has been taken over.
pub async fn extract_epoch(pool: &PgPool, id: Uuid) -> AppResult<i32> {
    let (epoch,): (i32,) = sqlx::query_as("SELECT extract_epoch FROM documents WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await?;
    Ok(epoch)
}

/// All chunks in the store, grouped by document, for rebuilding the retrieval index.
///
/// **Fetches everything at once**: this runs only when startup finds the index empty, and then everything is needed;
/// after it runs, it never runs again.
pub async fn all_chunks_for_index(pool: &PgPool) -> AppResult<Vec<(Uuid, Uuid, Uuid, String)>> {
    Ok(sqlx::query_as(
        "SELECT kb_id, document_id, id, text FROM chunks
          WHERE superseded_at IS NULL
          ORDER BY document_id, seq",
    )
    .fetch_all(pool)
    .await?)
}

/// How many live chunks the store holds in total. At startup this is checked against the index.
pub async fn live_chunk_count(pool: &PgPool) -> AppResult<i64> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM chunks WHERE superseded_at IS NULL")
            .fetch_one(pool)
            .await?,
    )
}

#[cfg(test)]
#[path = "documents_source_plan_tests.rs"]
mod source_plan_tests;

#[cfg(test)]
#[path = "documents_restore_plan_tests.rs"]
mod restore_plan_tests;

#[cfg(test)]
#[path = "documents_reattest_read_tests.rs"]
mod reattest_read_tests;

#[cfg(test)]
#[path = "documents_reattest_plan_tests.rs"]
mod reattest_plan_tests;

#[cfg(test)]
#[path = "documents_external_keys_plan_tests.rs"]
mod external_keys_plan_tests;
