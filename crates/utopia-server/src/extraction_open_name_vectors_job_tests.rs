//! Name-vector backfill runs in one task per database, deduplicated (#1296): previously each extracted document scanned the whole database online for name facts still without vectors,
//! so a burst of several hundred pushed documents meant several hundred full-database scans. Now a burst queues only one `embed_names`,
//! which runs once and backfills one batch; if it did not finish, it queues another, until everything is backfilled.
//!
//! Real database, scripted embedding endpoint. Without `UTOPIA_DATABASE_URL` the test is skipped rather than failed. It sets up and tears down its own database.
use super::*;
use axum::{routing::post, Json, Router};
use serde_json::{json, Value};
use std::sync::Arc;

#[tokio::test]
async fn two_pushed_documents_queue_one_embed_names_job_that_fills_the_vectors(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::PgPool::connect(&url).await?;
    utopia_store::db::migrate(&pool).await?;
    let (org, ws, kb, source) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','name-vectors-job');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','name-vectors-job');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','name-vectors-job');
         INSERT INTO sources(id,kb_id,kind,name) VALUES ('{source}','{kb}','statements','lore');"
    ))
    .execute(&pool)
    .await?;
    let router = Router::new().route(
        "/embeddings",
        post(|Json(body): Json<Value>| async move {
            let data: Vec<Value> = body["input"]
                .as_array()
                .expect("embedding input is an array")
                .iter()
                .map(|_| json!({"embedding": [1.0, 0.0, 0.0, 0.0]}))
                .collect();
            Json(json!({"data": data}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    utopia_store::settings::upsert(
        &pool,
        ws,
        None,
        None,
        None,
        Some(&base),
        None,
        Some("fake-embed"),
        Some(4),
    )
    .await?;
    let dir = tempfile::tempdir()?;
    let cfg = utopia_core::config::AppConfig {
        data_dir: dir.path().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let search = Arc::new(utopia_search::SearchIndex::open(
        &dir.path().join("search"),
    )?);
    let state = AppState::new(pool.clone(), &cfg, search, "test-only".into());

    for file in ["a", "b"] {
        let payload = json!({
            "external_id": format!("commit:{file}"),
            "e": [[format!("re-cinq/lore:src/{file}.ts"), "SourceFile", true]],
            "s": [[null, format!("re-cinq/lore:src/{file}.ts"), "path", null, format!("src/{file}.ts"), null, null, null]],
            "n": []
        });
        let (doc, chunk) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(
            "INSERT INTO documents(id,kb_id,filename,sha256,source_id) VALUES ($1,$2,$3,$4,$5)",
        )
        .bind(doc)
        .bind(kb)
        .bind(format!("{file}.json"))
        .bind(format!("x{doc}"))
        .bind(source)
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO chunks(id,kb_id,document_id,seq,text) VALUES ($1,$2,$3,0,$4)")
            .bind(chunk)
            .bind(kb)
            .bind(doc)
            .bind(serde_json::to_string_pretty(&payload)?)
            .execute(&pool)
            .await?;
        crate::extraction::extract_document(&state, doc, utopia_core::models::Proposer::default())
            .await?;
    }
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind='embed_names' AND status='queued' AND payload->>'kb_id'=$1",
    )
    .bind(kb.to_string())
    .fetch_one(&pool)
    .await?;
    let before = utopia_store::name_vectors::pending(&pool, kb, 100)
        .await?
        .len();
    embed_names_job(&state, kb).await?;
    let after = utopia_store::name_vectors::pending(&pool, kb, 100)
        .await?
        .len();

    server.abort();
    sqlx::query("DELETE FROM jobs WHERE payload->>'kb_id'=$1")
        .bind(kb.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    assert_eq!((queued, before, after), (1, 2, 0));
    Ok(())
}

/// A scripted /embeddings endpoint answering [1,0,0,0] for every text and recording the texts it was sent
async fn recording_embeddings_endpoint() -> anyhow::Result<(
    String,
    Arc<std::sync::Mutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
)> {
    let received: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let log = received.clone();
    let router = Router::new().route(
        "/embeddings",
        post(move |Json(body): Json<Value>| async move {
            let inputs = body["input"]
                .as_array()
                .expect("embedding input is an array");
            log.lock()
                .unwrap()
                .extend(inputs.iter().map(|text| text.as_str().unwrap().to_string()));
            let data: Vec<Value> = inputs
                .iter()
                .map(|_| json!({"embedding": [1.0, 0.0, 0.0, 0.0]}))
                .collect();
            Json(json!({"data": data}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Ok((base, received, server))
}

async fn record_name(
    pool: &sqlx::PgPool,
    kb: Uuid,
    entity: Uuid,
    name: &str,
) -> anyhow::Result<Uuid> {
    Ok(
        utopia_store::names::record(pool, kb, entity, name, None, None)
            .await?
            .expect("a named entity gets a name fact"),
    )
}

/// The embedding model of workspace `ws` pointed at `endpoint`, with the state that runs it. The directory must outlive the state.
async fn embedding_state(
    pool: &sqlx::PgPool,
    ws: Uuid,
    endpoint: &str,
) -> anyhow::Result<(
    AppState,
    LlmSettings,
    utopia_llm::LlmClient,
    tempfile::TempDir,
)> {
    utopia_store::settings::upsert(
        pool,
        ws,
        None,
        None,
        None,
        Some(endpoint),
        None,
        Some("fake-embed"),
        Some(4),
    )
    .await?;
    let settings = utopia_store::settings::get(pool, ws)
        .await?
        .expect("settings were just stored");
    let client = crate::llm_util::embed_client(&settings).expect("embedding is configured");
    let dir = tempfile::tempdir()?;
    let cfg = utopia_core::config::AppConfig {
        data_dir: dir.path().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let search = Arc::new(utopia_search::SearchIndex::open(
        &dir.path().join("search"),
    )?);
    let state = AppState::new(pool.clone(), &cfg, search, "test-only".into());
    Ok((state, settings, client, dir))
}

#[tokio::test]
async fn a_chunk_embeds_only_the_names_without_a_stored_vector() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::PgPool::connect(&url).await?;
    utopia_store::db::migrate(&pool).await?;
    let (org, ws, kb, entity) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','stored-vectors');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','stored-vectors');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','stored-vectors');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES ('{entity}','{kb}','Range reader');"
    ))
    .execute(&pool)
    .await?;
    let fact = record_name(&pool, kb, entity, "Range reader").await?;
    utopia_store::name_vectors::set(&pool, kb, &[(fact, entity, vec![0.0, 1.0, 0.0, 0.0])]).await?;

    let (base, received, server) = recording_embeddings_endpoint().await?;
    let (state, settings, client, _dir) = embedding_state(&pool, ws, &base).await?;
    let names = [
        ("range reader".to_string(), "Range reader".to_string()),
        ("billing export".to_string(), "Billing export".to_string()),
    ];

    let vectors = embed_names(&state, kb, &settings, &client, &names).await;

    server.abort();
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    let sent = received.lock().unwrap().clone();
    assert_eq!(
        (sent, vectors),
        (
            vec!["Billing export".to_string()],
            std::collections::HashMap::from([
                ("range reader".to_string(), vec![0.0, 1.0, 0.0, 0.0]),
                ("billing export".to_string(), vec![1.0, 0.0, 0.0, 0.0]),
            ])
        )
    );
    Ok(())
}

#[tokio::test]
async fn the_embed_names_task_copies_a_stored_vector_to_a_pending_name_with_the_same_text(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::PgPool::connect(&url).await?;
    utopia_store::db::migrate(&pool).await?;
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (stored, copied, fresh) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','copied-vectors');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','copied-vectors');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','copied-vectors');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES
           ('{stored}','{kb}','Range reader'),('{copied}','{kb}','Range reader'),('{fresh}','{kb}','Billing export');"
    ))
    .execute(&pool)
    .await?;
    let stored_fact = record_name(&pool, kb, stored, "Range reader").await?;
    utopia_store::name_vectors::set(
        &pool,
        kb,
        &[(stored_fact, stored, vec![0.0, 1.0, 0.0, 0.0])],
    )
    .await?;
    let copied_fact = record_name(&pool, kb, copied, "Range reader").await?;
    let fresh_fact = record_name(&pool, kb, fresh, "Billing export").await?;

    let (base, received, server) = recording_embeddings_endpoint().await?;
    let (state, settings, client, _dir) = embedding_state(&pool, ws, &base).await?;

    embed_pending_names(&state, &settings, &client, kb).await?;

    let stored_vector = |fact: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT embedding::text FROM name_vectors WHERE fact_id = $1",
            )
            .bind(fact)
            .fetch_one(&pool)
            .await
        }
    };
    let copied_vector = stored_vector(copied_fact).await?;
    let fresh_vector = stored_vector(fresh_fact).await?;
    server.abort();
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    let sent = received.lock().unwrap().clone();
    assert_eq!(
        (sent, copied_vector, fresh_vector),
        (
            vec!["Billing export".to_string()],
            "[0,1,0,0]".to_string(),
            "[1,0,0,0]".to_string()
        )
    );
    Ok(())
}

#[tokio::test]
async fn the_embed_names_task_embeds_a_new_name_text_once_for_all_its_pending_facts(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = sqlx::PgPool::connect(&url).await?;
    utopia_store::db::migrate(&pool).await?;
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','shared-new-text');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','shared-new-text');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','shared-new-text');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES
           ('{first}','{kb}','Billing export'),('{second}','{kb}','Billing export');"
    ))
    .execute(&pool)
    .await?;
    let first_fact = record_name(&pool, kb, first, "Billing export").await?;
    let second_fact = record_name(&pool, kb, second, "Billing export").await?;

    let (base, received, server) = recording_embeddings_endpoint().await?;
    let (state, settings, client, _dir) = embedding_state(&pool, ws, &base).await?;

    embed_pending_names(&state, &settings, &client, kb).await?;

    let stored_vector = |fact: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT embedding::text FROM name_vectors WHERE fact_id = $1",
            )
            .bind(fact)
            .fetch_one(&pool)
            .await
        }
    };
    let first_vector = stored_vector(first_fact).await?;
    let second_vector = stored_vector(second_fact).await?;
    server.abort();
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await?;
    let sent = received.lock().unwrap().clone();
    assert_eq!(
        (sent, first_vector, second_vector),
        (
            vec!["Billing export".to_string()],
            "[1,0,0,0]".to_string(),
            "[1,0,0,0]".to_string()
        )
    );
    Ok(())
}
