//! Re-pushing pushed entries (RC-006): once the new version is extracted, facts it no longer states are closed; a fact that another entry still states is kept.
//! Walks the real flow: push, process, extract, re-push, extract again.
use super::statements_tests::Fixture;
use axum::http::StatusCode;
use serde_json::{json, Value};
use utopia_core::models::Proposer;
use utopia_store::documents;
use uuid::Uuid;

fn item(external_id: &str, statements: &[(&str, &str)]) -> Value {
    json!({
        "external_id": external_id,
        "e": [["Ada", "person", true], ["Port Ellen", "town", true], ["Oslo", "town", true]],
        "s": statements
            .iter()
            .map(|(phrase, object)| json!([null, "Ada", phrase, object, null, {}, null, null]))
            .collect::<Vec<_>>(),
        "n": []
    })
}

async fn push_and_extract(f: &Fixture, body: &Value, action: &str) -> anyhow::Result<Uuid> {
    let (status, reply) = f.push(f.source, &f.token, body).await?;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["action"], action);
    let key = format!("statements:{}", body["external_id"].as_str().unwrap());
    let doc = documents::find_by_external_key(&f.pool, f.source, &key)
        .await?
        .expect("the push made a document under its identity");
    crate::pipeline::process_document(&f.state, doc.id).await?;
    crate::extraction::extract_document(&f.state, doc.id, Proposer::default()).await?;
    Ok(doc.id)
}

/// `(still open, ended)` of the statement `Ada <phrase>`: open means no end and no
/// invalidation; ended means its live successor carries a `valid_to`
async fn standing(
    f: &Fixture,
    phrase: &str,
) -> anyhow::Result<Vec<Option<chrono::DateTime<chrono::Utc>>>> {
    Ok(sqlx::query_scalar(
        "SELECT valid_to FROM facts WHERE kb_id = $1 AND layer = 'open' AND phrase = $2
            AND invalidated_at IS NULL ORDER BY valid_to NULLS FIRST",
    )
    .bind(f.kb)
    .bind(phrase)
    .fetch_all(&f.pool)
    .await?)
}

/// The fact the live version of `doc` remembers for the statement with this memo key
async fn remembered_fact(f: &Fixture, doc: Uuid, key: &str) -> anyhow::Result<Uuid> {
    Ok(sqlx::query_scalar(
        "SELECT w.fact_id FROM pushed_statement_memos w
         JOIN chunks c ON c.id = w.chunk_id
         WHERE c.document_id = $1 AND c.superseded_at IS NULL AND w.key = $2",
    )
    .bind(doc)
    .bind(key)
    .fetch_one(&f.pool)
    .await?)
}

/// The entity the live version of `doc` remembers for the name with this memo key
async fn remembered_entity(f: &Fixture, doc: Uuid, key: &str) -> anyhow::Result<Uuid> {
    Ok(sqlx::query_scalar(
        "SELECT h.entity_id FROM pushed_entity_memos h
         JOIN chunks c ON c.id = h.chunk_id
         WHERE c.document_id = $1 AND c.superseded_at IS NULL AND h.key = $2",
    )
    .bind(doc)
    .bind(key)
    .fetch_one(&f.pool)
    .await?)
}

#[tokio::test]
async fn a_repush_closes_the_statement_its_new_version_dropped() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let both = item(
        "obs-1",
        &[("is based in", "Port Ellen"), ("visited", "Oslo")],
    );
    let doc = push_and_extract(&f, &both, "created").await?;
    assert_eq!(standing(&f, "visited").await?, vec![None]);

    let only_based = item("obs-1", &[("is based in", "Port Ellen")]);
    push_and_extract(&f, &only_based, "updated").await?;

    let v1_ended: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "SELECT date_trunc('second', max(superseded_at), 'UTC') FROM chunks WHERE document_id = $1",
    )
    .bind(doc)
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(
        standing(&f, "visited").await?,
        vec![Some(v1_ended)],
        "the dropped statement ends when its version was replaced"
    );
    assert_eq!(
        standing(&f, "is based in").await?,
        vec![None],
        "the statement the new version restates stays open"
    );
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_keeps_a_statement_another_item_still_states() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    push_and_extract(
        &f,
        &item(
            "obs-1",
            &[("is based in", "Port Ellen"), ("visited", "Oslo")],
        ),
        "created",
    )
    .await?;
    push_and_extract(&f, &item("obs-2", &[("visited", "Oslo")]), "created").await?;

    push_and_extract(
        &f,
        &item("obs-1", &[("is based in", "Port Ellen")]),
        "updated",
    )
    .await?;

    assert_eq!(
        standing(&f, "visited").await?,
        vec![None],
        "obs-2 still attests it: nothing closes"
    );
    f.cleanup().await
}

#[tokio::test]
async fn an_extracted_item_remembers_the_fact_of_each_statement() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let body = item(
        "obs-1",
        &[("is based in", "Port Ellen"), ("visited", "Oslo")],
    );
    let doc = push_and_extract(&f, &body, "created").await?;

    let rows: Vec<(i32, String, String)> = sqlx::query_as(
        "SELECT w.ord, w.key, f.phrase
         FROM pushed_statement_memos w
         JOIN chunks c ON c.id = w.chunk_id
         JOIN facts f ON f.id = w.fact_id
         WHERE c.document_id = $1 AND c.superseded_at IS NULL AND f.invalidated_at IS NULL
         ORDER BY w.ord",
    )
    .bind(doc)
    .fetch_all(&f.pool)
    .await?;

    let expected: Vec<(i32, String, String)> = body["s"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(ord, statement)| {
            (
                ord as i32,
                serde_json::to_string(statement).unwrap(),
                statement[2].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(rows, expected);
    f.cleanup().await
}

#[tokio::test]
async fn an_extracted_item_remembers_the_entity_of_each_name() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let body = item("obs-1", &[("is based in", "Port Ellen")]);
    let doc = push_and_extract(&f, &body, "created").await?;

    let mut rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT h.key, e.canonical_name
         FROM pushed_entity_memos h
         JOIN chunks c ON c.id = h.chunk_id
         JOIN entities e ON e.id = h.entity_id
         WHERE c.document_id = $1 AND c.superseded_at IS NULL",
    )
    .bind(doc)
    .fetch_all(&f.pool)
    .await?;
    rows.sort();

    let mut expected: Vec<(String, String)> = body["e"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entity| {
            (
                serde_json::to_string(entity).unwrap(),
                entity[0].as_str().unwrap().to_string(),
            )
        })
        .collect();
    expected.sort();
    assert_eq!(rows, expected);
    f.cleanup().await
}

#[tokio::test]
async fn compact_memos_share_keys_and_keep_each_versions_mapping() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let doc = push_and_extract(
        &f,
        &item("memo-layout", &[("memo layout visit", "Oslo")]),
        "created",
    )
    .await?;
    push_and_extract(
        &f,
        &item(
            "memo-layout",
            &[("memo layout visit", "Oslo"), ("likes", "Oslo")],
        ),
        "updated",
    )
    .await?;
    let mut tx = f.pool.begin().await?;
    sqlx::query("UPDATE pushed_memo_storage SET compact_writes = true WHERE singleton")
        .execute(&mut *tx)
        .await?;

    let statements: Vec<(Uuid, i32, String, Uuid)> = sqlx::query_as(
        "SELECT w.chunk_id, w.ord, w.key, w.fact_id FROM pushed_statement_memos w
         JOIN chunks c ON c.id = w.chunk_id WHERE c.document_id = $1
         ORDER BY c.doc_version, w.ord",
    )
    .bind(doc)
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(statements.len(), 3);
    assert_eq!(statements[0].2, statements[1].2);
    assert_eq!(statements[0].3, statements[1].3);

    // Leave v1 in the old format and move v2's copies to the new one in this transaction.
    for (chunk, ord, key, fact) in &statements[1..] {
        sqlx::query("DELETE FROM pushed_statement_writes WHERE chunk_id = $1 AND ord = $2")
            .bind(chunk)
            .bind(ord)
            .execute(&mut *tx)
            .await?;
        sqlx::query("SELECT remember_pushed_statement($1, $2, $3, $4)")
            .bind(chunk)
            .bind(ord)
            .bind(key)
            .bind(fact)
            .execute(&mut *tx)
            .await?;
    }
    let (chunk, ord, key, fact) = &statements[1];
    sqlx::query("SELECT remember_pushed_statement($1, $2, $3, $4)")
        .bind(chunk)
        .bind(ord + 2)
        .bind(key)
        .bind(fact)
        .execute(&mut *tx)
        .await?;
    let key_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT key_id FROM compact_pushed_statement_writes WHERE chunk_id = $1 ORDER BY ord",
    )
    .bind(chunk)
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(key_ids.len(), 3);
    assert_eq!(key_ids[0], key_ids[2]);
    assert_ne!(key_ids[0], key_ids[1]);

    let mixed: Vec<(Uuid, i32, String, Uuid)> = sqlx::query_as(
        "SELECT w.chunk_id, w.ord, w.key, w.fact_id FROM pushed_statement_memos w
         JOIN chunks c ON c.id = w.chunk_id WHERE c.document_id = $1
         ORDER BY c.doc_version, w.ord",
    )
    .bind(doc)
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(&mixed[..3], statements.as_slice());
    assert_eq!(mixed[3], (*chunk, ord + 2, key.clone(), *fact));

    let entities: Vec<(Uuid, String, Uuid)> = sqlx::query_as(
        "SELECT h.chunk_id, h.key, h.entity_id FROM pushed_entity_memos h
         JOIN chunks c ON c.id = h.chunk_id WHERE c.document_id = $1
         ORDER BY c.doc_version, h.key",
    )
    .bind(doc)
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(entities.len(), 6);
    for (chunk, key, entity) in &entities {
        sqlx::query("DELETE FROM pushed_entity_handles WHERE chunk_id = $1 AND key = $2")
            .bind(chunk)
            .bind(key)
            .execute(&mut *tx)
            .await?;
        sqlx::query("SELECT remember_pushed_entity($1, $2, $3)")
            .bind(chunk)
            .bind(key)
            .bind(entity)
            .execute(&mut *tx)
            .await?;
    }
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(DISTINCT h.key_id) FROM compact_pushed_entity_handles h
         JOIN chunks c ON c.id = h.chunk_id WHERE c.document_id = $1",
    )
    .bind(doc)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(counts, (6, 3));
    let reconstructed: Vec<(Uuid, String, Uuid)> = sqlx::query_as(
        "SELECT h.chunk_id, h.key, h.entity_id FROM pushed_entity_memos h
         JOIN chunks c ON c.id = h.chunk_id WHERE c.document_id = $1
         ORDER BY c.doc_version, h.key",
    )
    .bind(doc)
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(entities, reconstructed);
    tx.rollback().await?;

    // Make v2 compact without switching the database-wide flag for other tests.
    sqlx::query(
        "WITH moved AS (
            DELETE FROM pushed_statement_writes WHERE chunk_id = $1 RETURNING *
         )
         INSERT INTO compact_pushed_statement_writes (chunk_id, ord, key_id, fact_id)
         SELECT chunk_id, ord, intern_pushed_memo_key(key), fact_id FROM moved",
    )
    .bind(chunk)
    .execute(&f.pool)
    .await?;
    sqlx::query(
        "WITH moved AS (
            DELETE FROM pushed_entity_handles WHERE chunk_id = $1 RETURNING *
         )
         INSERT INTO compact_pushed_entity_handles (chunk_id, key_id, entity_id)
         SELECT chunk_id, intern_pushed_memo_key(key), entity_id FROM moved",
    )
    .bind(chunk)
    .execute(&f.pool)
    .await?;

    let entity_key = serde_json::to_string(&json!(["Oslo", "town", true]))?;
    let original_entity = remembered_entity(&f, doc, &entity_key).await?;
    push_and_extract(
        &f,
        &item(
            "memo-layout",
            &[
                ("memo layout visit", "Oslo"),
                ("likes", "Oslo"),
                ("knows", "Oslo"),
            ],
        ),
        "updated",
    )
    .await?;
    assert_eq!(remembered_fact(&f, doc, key).await?, *fact);
    assert_eq!(
        remembered_entity(&f, doc, &entity_key).await?,
        original_entity
    );
    let pool =
        sqlx::PgPool::connect(&utopia_store::test_db::url().expect("fixture has a database"))
            .await?;
    f.cleanup().await?;
    let still_stored: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pushed_memo_keys WHERE digest = sha256(convert_to($1, 'UTF8')))",
    )
    .bind(key)
    .fetch_one(&pool)
    .await?;
    assert!(!still_stored, "purging the last reference deletes its key");
    Ok(())
}

#[tokio::test]
async fn compact_entity_keys_remain_representable_in_the_legacy_index() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let doc = push_and_extract(&f, &item("wide-key", &[("visited", "Oslo")]), "created").await?;
    let (chunk, entity): (Uuid, Uuid) = sqlx::query_as(
        "SELECT h.chunk_id, h.entity_id FROM pushed_entity_memos h
         JOIN chunks c ON c.id = h.chunk_id WHERE c.document_id = $1 LIMIT 1",
    )
    .bind(doc)
    .fetch_one(&f.pool)
    .await?;
    let mut tx = f.pool.begin().await?;
    sqlx::query("UPDATE pushed_memo_storage SET compact_writes = true WHERE singleton")
        .execute(&mut *tx)
        .await?;
    let page: i32 = sqlx::query_scalar("SELECT current_setting('block_size')::int")
        .fetch_one(&mut *tx)
        .await?;
    let compressible = "a".repeat(page as usize);
    sqlx::query("SELECT remember_pushed_entity($1, $2, $3)")
        .bind(chunk)
        .bind(&compressible)
        .bind(entity)
        .execute(&mut *tx)
        .await?;
    let stored: Uuid = sqlx::query_scalar(
        "SELECT entity_id FROM pushed_entity_handles WHERE chunk_id = $1 AND key = $2",
    )
    .bind(chunk)
    .bind(&compressible)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(stored, entity);
    let error = sqlx::query(
        "SELECT remember_pushed_entity($1,
            (SELECT string_agg(md5(i::text), '' ORDER BY i) FROM generate_series(1,$2) i), $3)",
    )
    .bind(chunk)
    .bind(page / 32)
    .bind(entity)
    .execute(&mut *tx)
    .await
    .expect_err("an uncompressible page-sized key exceeds the original index limit");
    assert_eq!(
        error.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("54000")
    );
    tx.rollback().await?;
    f.cleanup().await
}

#[tokio::test]
async fn concurrent_memo_purges_release_the_same_keys_in_either_order() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let body = item(
        "memo-purge",
        &[("covers memo purge", "Oslo"), ("tests memo purge", "Oslo")],
    );
    let left = push_and_extract(&f, &body, "created").await?;
    let mut other = body.clone();
    other["external_id"] = json!("memo-purge-peer");
    let right = push_and_extract(&f, &other, "created").await?;

    let mut chunks = Vec::new();
    for doc in [left, right] {
        let chunk: Uuid = sqlx::query_scalar("SELECT id FROM chunks WHERE document_id = $1")
            .bind(doc)
            .fetch_one(&f.pool)
            .await?;
        sqlx::query(
            "WITH moved AS (
                DELETE FROM pushed_statement_writes WHERE chunk_id = $1 RETURNING *
             )
             INSERT INTO compact_pushed_statement_writes (chunk_id, ord, key_id, fact_id)
             SELECT chunk_id, ord, intern_pushed_memo_key(key), fact_id FROM moved",
        )
        .bind(chunk)
        .execute(&f.pool)
        .await?;
        chunks.push(chunk);
    }
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT key_id FROM compact_pushed_statement_writes WHERE chunk_id = $1 ORDER BY ord",
    )
    .bind(chunks[0])
    .fetch_all(&f.pool)
    .await?;
    assert_eq!(ids.len(), 2);

    let mut first = f.pool.begin().await?;
    let mut second = f.pool.begin().await?;
    for (tx, chunk, orders) in [
        (&mut first, chunks[0], [0, 1]),
        (&mut second, chunks[1], [1, 0]),
    ] {
        for ord in orders {
            sqlx::query(
                "DELETE FROM compact_pushed_statement_writes WHERE chunk_id = $1 AND ord = $2",
            )
            .bind(chunk)
            .bind(ord)
            .execute(&mut **tx)
            .await?;
        }
    }
    tokio::try_join!(first.commit(), second.commit())?;
    let remaining: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pushed_memo_keys WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_one(&f.pool)
            .await?;
    assert_eq!(remaining, 0);
    f.cleanup().await
}

async fn wait_for_memo_lock(pool: &sqlx::PgPool, waiter: i32, holder: i32) -> anyhow::Result<()> {
    use std::time::Duration;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT $2 = ANY(pg_blocking_pids($1))")
                .bind(waiter)
                .bind(holder)
                .fetch_one(pool)
                .await?;
            if waiting {
                return Ok::<_, sqlx::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn an_import_and_a_purge_lock_shared_memo_keys_in_the_same_order() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let doc = push_and_extract(&f, &item("key-order", &[("visited", "Oslo")]), "created").await?;
    let (chunk, fact): (Uuid, Uuid) = sqlx::query_as(
        "SELECT c.id, m.fact_id FROM chunks c JOIN pushed_statement_memos m ON m.chunk_id = c.id
         WHERE c.document_id = $1",
    )
    .bind(doc)
    .fetch_one(&f.pool)
    .await?;
    let a = format!("a-{doc}");
    let b = format!("b-{doc}");
    // Seed the dictionary in reverse lexical order, exactly as independent imports can.
    for (offset, key) in [(1, &b), (2, &a)] {
        sqlx::query("INSERT INTO compact_pushed_statement_writes VALUES ($1, $2, intern_pushed_memo_key($3), $4)")
            .bind(chunk).bind(offset).bind(key).bind(fact).execute(&f.pool).await?;
    }
    let store = "SELECT remember_pushed_statement($1, $2, $3, $4)";
    let mut writer = f.pool.begin().await?;
    let original_flag: bool = sqlx::query_scalar(
        "SELECT compact_writes FROM pushed_memo_storage WHERE singleton FOR UPDATE",
    )
    .fetch_one(&mut *writer)
    .await?;
    sqlx::query("UPDATE pushed_memo_storage SET compact_writes = true WHERE singleton")
        .execute(&mut *writer)
        .await?;
    let writer_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *writer)
        .await?;
    sqlx::query(store)
        .bind(chunk)
        .bind(3)
        .bind(&a)
        .bind(fact)
        .execute(&mut *writer)
        .await?;

    let mut purge = f.pool.begin().await?;
    let purge_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *purge)
        .await?;
    sqlx::query(
        "DELETE FROM compact_pushed_statement_writes WHERE chunk_id = $1 AND ord IN (1, 2)",
    )
    .bind(chunk)
    .execute(&mut *purge)
    .await?;
    let pruning = tokio::spawn(purge.commit());
    wait_for_memo_lock(&f.pool, purge_pid, writer_pid).await?;
    // A purge in numeric ID order now holds B and waits for A; the next write deadlocks.
    sqlx::query(store)
        .bind(chunk)
        .bind(4)
        .bind(&b)
        .bind(fact)
        .execute(&mut *writer)
        .await?;
    sqlx::query("UPDATE pushed_memo_storage SET compact_writes = $1 WHERE singleton")
        .bind(original_flag)
        .execute(&mut *writer)
        .await?;
    writer.commit().await?;
    pruning.await??;
    let remaining: Vec<(i32, String)> = sqlx::query_as(
        "SELECT ord, key FROM pushed_statement_memos WHERE chunk_id = $1 AND ord > 0 ORDER BY ord",
    )
    .bind(chunk)
    .fetch_all(&f.pool)
    .await?;
    assert_eq!(remaining, vec![(3, a), (4, b)]);
    f.cleanup().await
}

#[tokio::test]
async fn a_deleted_chunk_rejects_a_compact_write_without_blocking_its_purge() -> anyhow::Result<()>
{
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let doc = push_and_extract(
        &f,
        &item("purged-parent", &[("visited", "Oslo")]),
        "created",
    )
    .await?;
    let (chunk, fact): (Uuid, Uuid) = sqlx::query_as(
        "SELECT c.id, m.fact_id FROM chunks c JOIN pushed_statement_memos m ON m.chunk_id = c.id
         WHERE c.document_id = $1",
    )
    .bind(doc)
    .fetch_one(&f.pool)
    .await?;
    let key = format!("purged-{doc}");
    sqlx::query("INSERT INTO compact_pushed_statement_writes VALUES ($1, 1, intern_pushed_memo_key($2), $3)")
        .bind(chunk).bind(&key).bind(fact).execute(&f.pool).await?;
    let mut purge = f.pool.begin().await?;
    let purge_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *purge)
        .await?;
    sqlx::query("DELETE FROM chunks WHERE id = $1")
        .bind(chunk)
        .execute(&mut *purge)
        .await?;

    let mut writer = f.pool.begin().await?;
    sqlx::query("UPDATE pushed_memo_storage SET compact_writes = true WHERE singleton")
        .execute(&mut *writer)
        .await?;
    let writer_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *writer)
        .await?;
    let writing = tokio::spawn(async move {
        let result = sqlx::query("SELECT remember_pushed_statement($1, 2, $2, $3)")
            .bind(chunk)
            .bind(key)
            .bind(fact)
            .execute(&mut *writer)
            .await;
        writer.rollback().await?;
        result
    });
    wait_for_memo_lock(&f.pool, writer_pid, purge_pid).await?;
    purge.commit().await?;
    let error = writing.await?.expect_err("storage requires a live chunk");
    assert_eq!(
        error.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("23503")
    );
    f.cleanup().await
}

// Turn on compact writes for a single test connection, leaving other imports alone.
async fn compact_writer_pool() -> anyhow::Result<sqlx::PgPool> {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&utopia_store::test_db::url().expect("fixture has a database"))
        .await?;
    sqlx::query(
        "CREATE TEMP TABLE pushed_memo_storage AS SELECT true AS singleton, true AS compact_writes",
    )
    .execute(&pool)
    .await?;
    Ok(pool)
}

#[tokio::test]
async fn a_repush_retry_copies_evidence_before_locking_the_purged_facts() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let body = item("purged-evidence", &[("visited", "Oslo")]);
    let doc = push_and_extract(&f, &body, "created").await?;
    push_and_extract(
        &f,
        &item("purged-evidence", &[("visited", "Oslo"), ("left", "Oslo")]),
        "updated",
    )
    .await?;
    let (chunk, key): (Uuid, String) = sqlx::query_as(
        "SELECT c.id, m.key FROM chunks c JOIN pushed_statement_memos m ON m.chunk_id = c.id
         WHERE c.document_id = $1 AND c.superseded_at IS NULL AND m.ord = 0",
    )
    .bind(doc)
    .fetch_one(&f.pool)
    .await?;
    let writer = compact_writer_pool().await?;
    let writer_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&writer)
        .await?;
    let mut purge = f.pool.begin().await?;
    let purge_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *purge)
        .await?;
    // Stop purge_graph just before deleting the facts, while it holds their evidence tuples.
    sqlx::query(
        "DELETE FROM fact_evidence WHERE fact_id IN (SELECT id FROM facts WHERE kb_id = $1)",
    )
    .bind(f.kb)
    .execute(&mut *purge)
    .await?;
    let retry = tokio::spawn(async move {
        utopia_store::pushed_memo::carry_over(&writer, doc, chunk, &[key]).await
    });
    wait_for_memo_lock(&f.pool, writer_pid, purge_pid).await?;
    sqlx::query("DELETE FROM facts WHERE kb_id = $1")
        .bind(f.kb)
        .execute(&mut *purge)
        .await?;
    purge.commit().await?;
    let Err(utopia_core::AppError::Db(error)) = retry.await? else {
        anyhow::bail!("the purged fact must reject the retried evidence");
    };
    assert_eq!(
        error.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("23503")
    );
    f.cleanup().await
}

#[tokio::test]
async fn two_losing_retries_do_not_upgrade_a_shared_dictionary_lock() -> anyhow::Result<()> {
    use std::{sync::Arc, time::Duration};
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let doc = push_and_extract(&f, &item("retry-slot", &[("visited", "Oslo")]), "created").await?;
    let (chunk, fact): (Uuid, Uuid) = sqlx::query_as(
        "SELECT c.id, m.fact_id FROM chunks c JOIN pushed_statement_memos m ON m.chunk_id = c.id
         WHERE c.document_id = $1",
    )
    .bind(doc)
    .fetch_one(&f.pool)
    .await?;
    let insert =
        "INSERT INTO compact_pushed_statement_writes VALUES ($1,$2,intern_pushed_memo_key($3),$4)";
    let shared = format!("shared-{doc}");
    sqlx::query(insert)
        .bind(chunk)
        .bind(1)
        .bind(&shared)
        .bind(fact)
        .execute(&f.pool)
        .await?;
    let mut winner = f.pool.begin().await?;
    sqlx::query(insert)
        .bind(chunk)
        .bind(2)
        .bind(format!("winner-{doc}"))
        .bind(fact)
        .execute(&mut *winner)
        .await?;
    let winner_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *winner)
        .await?;
    let together = Arc::new(tokio::sync::Barrier::new(2));
    let mut retries = Vec::new();
    for _ in 0..2 {
        let pool = compact_writer_pool().await?;
        let mut retry = pool.begin().await?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *retry)
            .await?;
        let key = shared.clone();
        let together = Arc::clone(&together);
        retries.push(tokio::spawn(async move {
            sqlx::query("SELECT remember_pushed_statement($1,2,$2,$3)")
                .bind(chunk)
                .bind(key)
                .bind(fact)
                .execute(&mut *retry)
                .await?;
            tokio::time::timeout(Duration::from_secs(10), together.wait()).await?;
            retry.commit().await?;
            Ok::<_, anyhow::Error>(())
        }));
        wait_for_memo_lock(&f.pool, pid, winner_pid).await?;
    }
    winner.commit().await?;
    for retry in retries {
        retry.await??;
    }
    let key: String =
        sqlx::query_scalar("SELECT key FROM pushed_statement_memos WHERE chunk_id=$1 AND ord=2")
            .bind(chunk)
            .fetch_one(&f.pool)
            .await?;
    assert_eq!(key, format!("winner-{doc}"));
    f.cleanup().await
}

#[tokio::test]
async fn a_graph_rebuild_defers_a_repush_with_compact_history_in_either_write_mode(
) -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let pairs = [("visited", "Oslo"), ("left", "Oslo")];
    let doc = push_and_extract(&f, &item("rebuild-batch", &pairs), "created").await?;
    sqlx::query(
        "WITH moved AS (
            DELETE FROM pushed_statement_writes WHERE chunk_id IN (SELECT id FROM chunks WHERE document_id=$1)
            RETURNING chunk_id, ord, key, fact_id
         ) INSERT INTO compact_pushed_statement_writes (chunk_id, ord, key_id, fact_id)
           SELECT chunk_id, ord, intern_pushed_memo_key(key), fact_id FROM moved",
    ).bind(doc).execute(&f.pool).await?;
    let historical: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM compact_pushed_statement_writes w
         JOIN chunks c ON c.id=w.chunk_id WHERE c.document_id=$1",
    )
    .bind(doc)
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(historical, 2);
    let next = item(
        "rebuild-batch",
        &[pairs[0], pairs[1], ("returned to", "Oslo")],
    );
    let (status, reply) = f.push(f.source, &f.token, &next).await?;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["action"], "updated");
    crate::pipeline::process_document(&f.state, doc).await?;

    let mut blocker = f.pool.begin().await?;
    sqlx::query("SELECT id FROM facts WHERE kb_id=$1 ORDER BY id DESC LIMIT 1 FOR UPDATE")
        .bind(f.kb)
        .execute(&mut *blocker)
        .await?;
    let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *blocker)
        .await?;
    let reset = compact_writer_pool().await?;
    let reset_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&reset)
        .await?;
    let kb = f.kb;
    let rebuilding =
        tokio::spawn(async move { utopia_store::graph::purge_graph(&reset, kb).await });
    wait_for_memo_lock(&f.pool, reset_pid, blocker_pid).await?;

    let mut extracting = f.state.clone();
    extracting.pool = compact_writer_pool().await?;
    let extract = || crate::extraction::extract_document(&extracting, doc, Proposer::default());
    for compact in [true, false] {
        sqlx::query("UPDATE pg_temp.pushed_memo_storage SET compact_writes=$1")
            .bind(compact)
            .execute(&extracting.pool)
            .await?;
        let error = tokio::time::timeout(std::time::Duration::from_secs(5), extract())
            .await?
            .expect_err("an active graph rebuild should defer extraction");
        assert_eq!(
            utopia_core::is_deferred(&error),
            Some(std::time::Duration::from_secs(10))
        );
    }

    // Use the writer's single connection while the rebuild is still blocked.
    let (status, reason): (String, Option<String>) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        sqlx::query_as("SELECT graph_status, graph_error FROM documents WHERE id=$1")
            .bind(doc)
            .fetch_one(&extracting.pool),
    )
    .await??;
    assert_ne!(status, "failed");
    assert!(reason.is_none());

    blocker.rollback().await?;
    assert!(rebuilding.await??.1 >= 2);
    tokio::time::timeout(std::time::Duration::from_secs(10), extract()).await??;
    let (status, count): (String, i64) = sqlx::query_as(
        "SELECT d.graph_status, (SELECT count(*) FROM chunks c
         JOIN pushed_statement_writes m ON m.chunk_id=c.id
         WHERE c.document_id=d.id AND c.superseded_at IS NULL AND c.extracted_at IS NOT NULL)
         FROM documents d WHERE d.id=$1",
    )
    .bind(doc)
    .fetch_one(&f.pool)
    .await?;
    assert_eq!((status.as_str(), count), ("done", 3));
    f.cleanup().await
}

#[tokio::test]
async fn a_retry_restores_a_mapping_deleted_by_an_overlapping_transaction() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let doc =
        push_and_extract(&f, &item("removed-memo", &[("visited", "Oslo")]), "created").await?;
    let (chunk, fact): (Uuid, Uuid) = sqlx::query_as(
        "SELECT c.id, m.fact_id FROM chunks c JOIN pushed_statement_memos m ON m.chunk_id=c.id
         WHERE c.document_id=$1",
    )
    .bind(doc)
    .fetch_one(&f.pool)
    .await?;
    let key = format!("removed-{doc}");
    sqlx::query("INSERT INTO pushed_statement_writes VALUES ($1,10,$2,$3)")
        .bind(chunk)
        .bind(&key)
        .bind(fact)
        .execute(&f.pool)
        .await?;
    let mut deleting = f.pool.begin().await?;
    let deleting_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *deleting)
        .await?;
    sqlx::query("DELETE FROM pushed_statement_writes WHERE chunk_id=$1 AND ord=10")
        .bind(chunk)
        .execute(&mut *deleting)
        .await?;

    let writer = compact_writer_pool().await?;
    let writer_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&writer)
        .await?;
    let original = key.clone();
    let saving = tokio::spawn(async move {
        utopia_store::pushed_memo::remember(&writer, chunk, 10, &original, fact).await
    });
    wait_for_memo_lock(&f.pool, writer_pid, deleting_pid).await?;
    deleting.commit().await?;
    saving.await??;
    let saved: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT key, fact_id FROM pushed_statement_memos WHERE chunk_id=$1 AND ord=10",
    )
    .bind(chunk)
    .fetch_all(&f.pool)
    .await?;
    assert_eq!(saved, vec![(key, fact)]);
    f.cleanup().await
}

/// `item` with one unnamed (described) place the statements can point at
fn item_with_harbour(external_id: &str, statements: &[(&str, &str)]) -> Value {
    let mut body = item(external_id, statements);
    body["e"]
        .as_array_mut()
        .unwrap()
        .push(json!(["a small harbour town", "town", false]));
    body
}

#[tokio::test]
async fn a_repush_keeps_the_fact_of_a_statement_it_did_not_change() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let unchanged = ("grew up in", "a small harbour town");
    let v1 = item_with_harbour("obs-1", &[unchanged, ("visited", "Oslo")]);
    let doc = push_and_extract(&f, &v1, "created").await?;
    let key = serde_json::to_string(&v1["s"][0]).unwrap();

    let first_fact = remembered_fact(&f, doc, &key).await?;

    let v2 = item_with_harbour("obs-1", &[unchanged, ("is based in", "Port Ellen")]);
    push_and_extract(&f, &v2, "updated").await?;

    let second_fact = remembered_fact(&f, doc, &key).await?;
    let (is_live, evidence_on_new_chunk): (bool, i64) = sqlx::query_as(
        "SELECT f.invalidated_at IS NULL,
                (SELECT count(*) FROM fact_evidence ev
                 JOIN chunks c ON c.id = ev.chunk_id
                 WHERE ev.fact_id = f.id AND c.document_id = $2 AND c.superseded_at IS NULL)
         FROM facts f WHERE f.id = $1",
    )
    .bind(second_fact)
    .bind(doc)
    .fetch_one(&f.pool)
    .await?;

    assert_eq!(
        (second_fact, is_live, evidence_on_new_chunk),
        (first_fact, true, 1)
    );
    f.cleanup().await
}

#[tokio::test]
async fn fixed_snapshot_purges_release_the_last_shared_key_after_retry() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let doc = push_and_extract(&f, &item("snapshot", &[("visited", "Oslo")]), "created").await?;
    let (chunk, fact): (Uuid, Uuid) = sqlx::query_as(
        "SELECT c.id, m.fact_id FROM chunks c JOIN pushed_statement_memos m ON m.chunk_id = c.id
         WHERE c.document_id = $1",
    )
    .bind(doc)
    .fetch_one(&f.pool)
    .await?;
    let repeatable = "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ";
    let delete = "DELETE FROM compact_pushed_statement_writes WHERE key_id = $1 AND ord = $2";
    for first_level in [repeatable, "SET TRANSACTION ISOLATION LEVEL READ COMMITTED"] {
        let id: i64 = sqlx::query_scalar("SELECT intern_pushed_memo_key($1)")
            .bind(format!("purge-{doc}-{first_level}"))
            .fetch_one(&f.pool)
            .await?;
        sqlx::query(
            "INSERT INTO compact_pushed_statement_writes (chunk_id, ord, key_id, fact_id)
             VALUES ($1, 1, $2, $3), ($1, 2, $2, $3)",
        )
        .bind(chunk)
        .bind(id)
        .bind(fact)
        .execute(&f.pool)
        .await?;

        let mut first = f.pool.begin().await?;
        let mut second = f.pool.begin().await?;
        sqlx::query(first_level).execute(&mut *first).await?;
        sqlx::query(repeatable).execute(&mut *second).await?;
        for (tx, ord) in [(&mut first, 1), (&mut second, 2)] {
            let removed = sqlx::query(delete)
                .bind(id)
                .bind(ord)
                .execute(&mut **tx)
                .await?;
            assert_eq!(removed.rows_affected(), 1);
        }
        // Both deletes have a snapshot that still sees the other reference.
        first.commit().await?;
        if let Err(error) = second.commit().await {
            if error.as_database_error().and_then(|e| e.code()).as_deref() != Some("40001") {
                return Err(error.into());
            }
            let retried = sqlx::query(delete)
                .bind(id)
                .bind(2)
                .execute(&f.pool)
                .await?;
            assert_eq!(retried.rows_affected(), 1);
        }
        let remains: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pushed_memo_keys WHERE id = $1)")
                .bind(id)
                .fetch_one(&f.pool)
                .await?;
        assert!(
            !remains,
            "the last reference was deleted but key {id} remains"
        );
    }
    f.cleanup().await
}

async fn claim_waiting_extraction(
    pool: &sqlx::PgPool,
    doc: Uuid,
    hours: i32,
    attempts: i32,
) -> anyhow::Result<utopia_store::jobs::Job> {
    utopia_store::jobs::enqueue_extraction(pool, json!({"document_id": doc}), 3).await?;
    Ok(sqlx::query_as(
        "UPDATE jobs SET status='running', attempts=$3, locked_at=now(),
             payload=payload || jsonb_build_object('deferred_since', now() - make_interval(hours => $2))
         WHERE status='queued' AND kind='extract_statements' AND payload->>'document_id'=$1
         RETURNING id, kind, payload, attempts, max_attempts, locked_at",
    )
    .bind(doc.to_string())
    .bind(hours)
    .bind(attempts)
    .fetch_one(pool)
    .await?)
}

#[tokio::test]
async fn a_deferred_extraction_and_a_rebuild_leave_one_waiting_extraction() -> anyhow::Result<()> {
    use std::{sync::Arc, time::Duration};
    use utopia_store::jobs::{mark_failed, DeferredExtraction};
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let doc = push_and_extract(&f, &item("queued-once", &[("visited", "Oslo")]), "created").await?;
    // Exercise single and bulk rebuilds on either side of the deferred write-back,
    // both in the initial wait window and after normal retry backoff has taken over.
    for (batch, rebuild_first) in [(true, true), (false, true), (false, false), (true, false)] {
        let old = claim_waiting_extraction(&f.pool, doc, if batch { 0 } else { 2 }, 1).await?;
        documents::set_graph_status(&f.pool, doc, "extracting").await?;
        let err = anyhow::anyhow!("graph rebuild in progress")
            .context(utopia_core::Deferred::new(Duration::from_secs(10)))
            .context(DeferredExtraction {
                document_id: doc,
                version: 1,
                epoch: documents::extract_epoch(&f.pool, doc).await?,
                on_failure_committed: Arc::new(|| {
                    panic!("superseded extraction emitted a failure")
                }),
            });
        let rebuild = async {
            if batch {
                assert_eq!(
                    documents::queue_extraction(&f.pool, f.kb, Some(f.source)).await?,
                    vec![doc]
                );
            } else {
                documents::queue_extraction_one(&f.pool, doc).await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        if rebuild_first {
            rebuild.await?;
            mark_failed(&f.pool, &old, &err).await?;
            let retired: (String, Option<String>) =
                sqlx::query_as("SELECT status,last_error FROM jobs WHERE id=$1")
                    .bind(old.id)
                    .fetch_one(&f.pool)
                    .await?;
            assert_eq!(retired, ("done".into(), None));
        } else {
            mark_failed(&f.pool, &old, &err).await?;
            rebuild.await?;
        }
        let waiting: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM jobs WHERE kind IN ('extract_document','extract_statements')
                AND payload->>'document_id'=$1 AND status='queued'",
        )
        .bind(doc.to_string())
        .fetch_all(&f.pool)
        .await?;
        assert_eq!(waiting.len(), 1);
        assert_ne!(waiting[0], old.id);
    }
    f.cleanup().await
}

#[tokio::test]
async fn an_exhausted_rebuild_wait_fails_only_its_current_document_revision() -> anyhow::Result<()>
{
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let doc = push_and_extract(&f, &item("wait-budget", &[("visited", "Oslo")]), "created").await?;
    let updated = item("wait-budget", &[("visited", "Oslo"), ("left", "Oslo")]);
    let (status, reply) = f.push(f.source, &f.token, &updated).await?;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["action"], "updated");
    crate::pipeline::process_document(&f.state, doc).await?;
    let mut worker = f.state.clone();
    worker.pool = compact_writer_pool().await?;
    let mut rebuilding = f.pool.begin().await?;
    sqlx::query("SELECT lock_pushed_memo_graph($1, true)")
        .bind(f.kb)
        .execute(&mut *rebuilding)
        .await?;
    let err = crate::extraction::extract_document(&worker, doc, Proposer::default())
        .await
        .expect_err("rebuild in progress");
    rebuilding.rollback().await?;
    assert_eq!(
        utopia_core::is_deferred(&err),
        Some(std::time::Duration::from_secs(10))
    );

    let claim = |hours| claim_waiting_extraction(&f.pool, doc, hours, 3);
    let states = |id: i64| {
        sqlx::query_as::<_, (String,String,Option<String>)>(
        "SELECT j.status, d.graph_status, d.graph_error FROM jobs j, documents d WHERE j.id=$1 AND d.id=$2",
    ).bind(id).bind(doc).fetch_one(&f.pool)
    };
    use tokio::sync::broadcast::error::TryRecvError;
    let mut events = worker.events.subscribe();
    let pending = claim(0).await?;
    utopia_store::jobs::mark_failed(&f.pool, &pending, &err).await?;
    assert_eq!(
        states(pending.id).await?,
        ("queued".into(), "extracting".into(), None)
    );

    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
    let exhausted = claim(2).await?;
    utopia_store::jobs::mark_failed(&f.pool, &exhausted, &err).await?;
    assert_eq!(
        states(exhausted.id).await?,
        ("failed".into(), "failed".into(), Some(format!("{err:#}")))
    );

    let event = events.try_recv()?;
    assert_eq!(
        (event.kind, event.kb_id, event.document_id),
        ("document", Some(f.kb), Some(doc))
    );
    utopia_store::jobs::mark_failed(&f.pool, &exhausted, &err).await?;
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));

    // A late write-back must preserve a completed extraction and a newer revision still in progress.
    crate::extraction::extract_document(&worker, doc, Proposer::default()).await?;
    let mut events = worker.events.subscribe();
    let stale = claim(2).await?;
    utopia_store::jobs::mark_failed(&f.pool, &stale, &err).await?;
    assert_eq!(
        states(stale.id).await?,
        ("done".into(), "done".into(), None)
    );
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
    let newer = item("wait-budget", &[("returned to", "Oslo")]);
    let (status, reply) = f.push(f.source, &f.token, &newer).await?;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["action"], "updated");
    utopia_store::documents::set_graph_status(&f.pool, doc, "extracting").await?;
    let stale = claim(2).await?;
    utopia_store::jobs::mark_failed(&f.pool, &stale, &err).await?;
    assert_eq!(
        states(stale.id).await?,
        ("done".into(), "extracting".into(), None)
    );
    f.cleanup().await
}

#[tokio::test]
async fn a_deferred_extraction_cannot_restart_a_failed_or_skipped_repush() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let mut worker = f.state.clone();
    worker.pool = compact_writer_pool().await?;
    for skip in [false, true] {
        let key = if skip {
            "replaced-skip"
        } else {
            "replaced-fail"
        };
        let doc = push_and_extract(&f, &item(key, &[("visited", "Oslo")]), "created").await?;
        let v2 = item(key, &[("visited", "Oslo"), ("left", "Oslo")]);
        assert_eq!(
            f.push(f.source, &f.token, &v2).await?.1["action"],
            "updated"
        );
        crate::pipeline::process_document(&f.state, doc).await?;
        let old = claim_waiting_extraction(&f.pool, doc, 0, 1).await?;
        let mut rebuilding = f.pool.begin().await?;
        sqlx::query("SELECT lock_pushed_memo_graph($1, true)")
            .bind(f.kb)
            .execute(&mut *rebuilding)
            .await?;
        let err = crate::dispatch(&worker, &old)
            .await
            .expect_err("V2 must wait for the rebuild");
        assert!(utopia_core::is_deferred(&err).is_some());
        utopia_store::jobs::mark_failed(&f.pool, &old, &err).await?;
        rebuilding.rollback().await?;

        let v3 = item(key, &[("returned to", "Oslo")]);
        assert_eq!(
            f.push(f.source, &f.token, &v3).await?.1["action"],
            "updated"
        );
        if skip {
            sqlx::query("UPDATE sources SET config=config || jsonb_build_object('extract', false) WHERE id=$1")
                .bind(f.source).execute(&f.pool).await?;
            crate::pipeline::process_document(&f.state, doc).await?;
        } else {
            let current = documents::get(&f.pool, doc).await?;
            f.state.blob.delete(&current.sha256).await?;
            assert!(crate::pipeline::process_document(&f.state, doc)
                .await
                .is_err());
        }
        let before = documents::get(&f.pool, doc).await?;
        assert_eq!(
            (before.status.as_str(), before.graph_status.as_str()),
            if skip {
                ("ready", "skipped")
            } else {
                ("failed", "none")
            }
        );
        let retry = claim_waiting_extraction(&f.pool, doc, 0, 1).await?;
        assert_eq!(retry.id, old.id);
        let mut events = worker.events.subscribe();
        crate::dispatch(&worker, &retry).await?;
        let after = documents::get(&f.pool, doc).await?;
        assert_eq!(
            (
                after.status,
                after.graph_status,
                after.error,
                after.graph_error
            ),
            (
                before.status,
                before.graph_status,
                before.error,
                before.graph_error
            )
        );
        assert!(matches!(
            events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    }
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_keeps_the_time_of_a_statement_it_did_not_change() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let with_time = |extra: (&str, &str)| {
        let mut body = item("obs-1", &[extra]);
        body["s"].as_array_mut().unwrap().insert(
            0,
            json!([
                null,
                "Ada",
                "lived in",
                "Oslo",
                null,
                {},
                "2019-05-01",
                null
            ]),
        );
        body
    };
    let doc = push_and_extract(&f, &with_time(("visited", "Oslo")), "created").await?;
    crate::time_resolution::resolve_document(&f.state, doc).await?;
    push_and_extract(&f, &with_time(("is based in", "Port Ellen")), "updated").await?;
    crate::time_resolution::resolve_document(&f.state, doc).await?;

    let (valid_from, mentions_on_live_chunk): (Option<chrono::DateTime<chrono::Utc>>, i64) =
        sqlx::query_as(
            "SELECT f.valid_from,
                    (SELECT count(*) FROM time_mentions m JOIN chunks c ON c.id = m.chunk_id
                     WHERE m.fact_id = f.id AND c.document_id = $2 AND c.superseded_at IS NULL)
             FROM facts f WHERE f.kb_id = $1 AND f.layer = 'open' AND f.phrase = 'lived in'
               AND f.invalidated_at IS NULL",
        )
        .bind(f.kb)
        .bind(doc)
        .fetch_one(&f.pool)
        .await?;

    assert_eq!(
        (
            valid_from.map(|at| at.date_naive().to_string()),
            mentions_on_live_chunk
        ),
        (Some("2019-05-01".to_string()), 1)
    );
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_keeps_the_entity_of_a_name_it_did_not_change() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    sqlx::query("UPDATE sources SET config = '{\"names\": \"identity\"}'::jsonb WHERE id = $1")
        .bind(f.source)
        .execute(&f.pool)
        .await?;
    let doc = push_and_extract(&f, &item("obs-1", &[("visited", "Oslo")]), "created").await?;
    let ada_key = serde_json::to_string(&json!(["Ada", "person", true]))?;
    let first_ada = remembered_entity(&f, doc, &ada_key).await?;

    let namesake = Uuid::now_v7();
    sqlx::query("INSERT INTO entities(id, kb_id, canonical_name) VALUES ($1, $2, 'Ada')")
        .bind(namesake)
        .bind(f.kb)
        .execute(&f.pool)
        .await?;
    for phrase in ["wrote", "built", "taught"] {
        sqlx::query(
            "INSERT INTO facts(id, kb_id, subject_id, object_value, layer, phrase, confidence)
             VALUES ($1, $2, $3, to_jsonb('x'::text), 'open', $4, 1.0)",
        )
        .bind(Uuid::now_v7())
        .bind(f.kb)
        .bind(namesake)
        .bind(phrase)
        .execute(&f.pool)
        .await?;
    }
    push_and_extract(
        &f,
        &item("obs-1", &[("is based in", "Port Ellen")]),
        "updated",
    )
    .await?;

    assert_eq!(remembered_entity(&f, doc, &ada_key).await?, first_ada);
    f.cleanup().await
}

/// A full disk once stored pushed items as empty blobs and processing failed them; the same item pushed again once there is room must repair them
#[tokio::test]
async fn an_identical_repush_repairs_a_document_whose_processing_failed() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let body = item("obs-1", &[("is based in", "Port Ellen")]);
    let (status, reply) = f.push(f.source, &f.token, &body).await?;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let doc = documents::find_by_external_key(&f.pool, f.source, "statements:obs-1")
        .await?
        .expect("the push made a document under its identity");
    f.state.blob.delete(&doc.sha256).await?;
    f.state.blob.put(&doc.sha256, b"").await?;
    let _ = crate::pipeline::process_document(&f.state, doc.id).await;
    let failed = documents::get(&f.pool, doc.id).await?;
    assert_eq!(failed.status, "failed", "the empty blob failed processing");

    let (status, reply) = f.push(f.source, &f.token, &body).await?;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let _ = crate::pipeline::process_document(&f.state, doc.id).await;

    let repaired = documents::get(&f.pool, doc.id).await?;
    assert_ne!(repaired.status, "failed", "{reply}");
    f.cleanup().await
}

/// Pushes `body`, then forces the document it made into `status`
async fn pushed_document_in_status(
    f: &Fixture,
    body: &Value,
    status: &str,
) -> anyhow::Result<Uuid> {
    let (code, reply) = f.push(f.source, &f.token, body).await?;
    assert_eq!(code, StatusCode::OK, "{reply}");
    let key = format!("statements:{}", body["external_id"].as_str().unwrap());
    let doc = documents::find_by_external_key(&f.pool, f.source, &key)
        .await?
        .expect("the push made a document under its identity");
    documents::set_status(&f.pool, doc.id, status).await?;
    Ok(doc.id)
}

#[tokio::test]
async fn an_identical_repush_of_a_ready_document_answers_unchanged() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let body = item("obs-1", &[("is based in", "Port Ellen")]);
    pushed_document_in_status(&f, &body, "ready").await?;

    let (_, reply) = f.push(f.source, &f.token, &body).await?;

    assert_eq!(reply["action"], "unchanged");
    f.cleanup().await
}

#[tokio::test]
async fn an_identical_repush_of_a_ready_document_adds_no_version() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let body = item("obs-1", &[("is based in", "Port Ellen")]);
    let doc = pushed_document_in_status(&f, &body, "ready").await?;

    f.push(f.source, &f.token, &body).await?;

    assert_eq!(documents::versions(&f.pool, doc).await?.len(), 1);
    f.cleanup().await
}

#[tokio::test]
async fn an_identical_repush_of_a_document_still_parsing_answers_unchanged() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let body = item("obs-1", &[("is based in", "Port Ellen")]);
    pushed_document_in_status(&f, &body, "parsing").await?;

    let (_, reply) = f.push(f.source, &f.token, &body).await?;

    assert_eq!(reply["action"], "unchanged");
    f.cleanup().await
}

#[tokio::test]
async fn a_changed_repush_of_a_failed_document_answers_updated() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    pushed_document_in_status(
        &f,
        &item("obs-1", &[("is based in", "Port Ellen")]),
        "failed",
    )
    .await?;

    let (_, reply) = f
        .push(f.source, &f.token, &item("obs-1", &[("visited", "Oslo")]))
        .await?;

    assert_eq!(reply["action"], "updated");
    f.cleanup().await
}
