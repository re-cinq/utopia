//! Personal tokens read the graph (0014 decision 7): searching entities, entity details, epistemic history, fact evidence, graph overview, neighborhood, ontology,
//! class instances, documents' extraction results, the whole-database export, and chunk retrieval read routes accept any live token. The role remains the ceiling, and a database excluded by `kb_ids` answers 404; editing entities still accepts only the session.
use crate::state::AppState;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use serde_json::json;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    pool: sqlx::PgPool,
    app: axum::Router,
    org: Uuid,
    kb: Uuid,
    /// Another database that the token cannot reach
    other_kb: Uuid,
    reader: Uuid,
    person: Uuid,
    /// The person→peer relation (kind = relation)
    knows: Uuid,
    entity: Uuid,
    fact: Uuid,
    doc: Uuid,
    search: Arc<utopia_search::SearchIndex>,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> anyhow::Result<Option<Self>> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let pool = sqlx::PgPool::connect(&url).await?;
        utopia_store::db::migrate(&pool).await?;
        let id = Uuid::now_v7;
        let (org, ws, reader, kb, other_kb) = (id(), id(), id(), id(), id());
        let (person, knows, entity, peer, fact, doc) = (id(), id(), id(), id(), id(), id());
        // Only a locally generated UUID and a fixed date are inserted
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','token-read-test');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','token-read-test');
             INSERT INTO users(id,org_id,email,display_name,password_hash) VALUES
                 ('{reader}','{org}','{reader}@token-read.test','Reader','unused');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES
                 ('{kb}','{ws}','mirror'), ('{other_kb}','{ws}','other');
             INSERT INTO kb_members(kb_id,user_id,role) VALUES
                 ('{kb}','{reader}','viewer'), ('{other_kb}','{reader}','viewer');
             INSERT INTO entity_types(id,kb_id,key,label) VALUES ('{person}','{kb}','person','Person');
             INSERT INTO relation_types(id,kb_id,key,label,temporal) VALUES
                 ('{knows}','{kb}','knows','knows','state');
             INSERT INTO entities(id,kb_id,type_id,canonical_name,created_at) VALUES
                 ('{entity}','{kb}','{person}','Zhang San','2026-01-01'),
                 ('{peer}','{kb}','{person}','Li Si','2026-01-01');
             INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_id,recorded_at,confidence)
                 VALUES ('{fact}','{kb}','{entity}','{knows}','{peer}','2026-01-01',0.9);
             INSERT INTO documents(id,kb_id,filename,sha256) VALUES ('{doc}','{kb}','spec.md','x');"
        ))
        .execute(&pool)
        .await?;
        let dir = tempfile::tempdir()?;
        let cfg = utopia_core::config::AppConfig {
            data_dir: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };
        let search = Arc::new(utopia_search::SearchIndex::open(
            &dir.path().join("search"),
        )?);
        let state = AppState::new(pool.clone(), &cfg, search.clone(), "test-only".into());
        let app = super::router(state, &cfg);
        Ok(Some(Self {
            pool,
            app,
            org,
            kb,
            other_kb,
            reader,
            person,
            knows,
            entity,
            fact,
            doc,
            search,
            _dir: dir,
        }))
    }

    async fn read_token(&self, kb: Uuid) -> String {
        utopia_store::tokens::issue(&self.pool, self.reader, "ci", "read", Some(&[kb]), None)
            .await
            .expect("issuing a token")
            .1
    }

    /// Changes a person's matrix role in a base to another tier
    async fn set_role(&self, user: Uuid, kb: Uuid, role: &str) -> anyhow::Result<()> {
        sqlx::query("UPDATE kb_members SET role = $1 WHERE kb_id = $2 AND user_id = $3")
            .bind(role)
            .bind(kb)
            .bind(user)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    fn read_paths(&self) -> [(Method, String); 13] {
        let (kb, person, knows, entity, fact, doc) = (
            self.kb,
            self.person,
            self.knows,
            self.entity,
            self.fact,
            self.doc,
        );
        [
            (Method::GET, format!("/kbs/{kb}/entities?q=Zhang")),
            (Method::GET, format!("/kbs/{kb}/entities/{entity}")),
            (Method::GET, format!("/kbs/{kb}/entities/{entity}/history")),
            (Method::GET, format!("/kbs/{kb}/facts/{fact}/evidence")),
            (Method::GET, format!("/kbs/{kb}/graph/overview")),
            (
                Method::GET,
                format!("/kbs/{kb}/graph/neighborhood?entity={entity}"),
            ),
            (Method::GET, format!("/kbs/{kb}/ontology")),
            (
                Method::GET,
                format!("/kbs/{kb}/ontology/entity-types/{person}/entities"),
            ),
            (
                Method::GET,
                format!("/kbs/{kb}/ontology/entity-types/{person}/evidence"),
            ),
            (
                Method::GET,
                format!("/kbs/{kb}/ontology/relation-types/{knows}/facts"),
            ),
            (Method::GET, format!("/documents/{doc}/extractions")),
            (Method::GET, format!("/kbs/{kb}/export?format=turtle")),
            (Method::POST, format!("/kbs/{kb}/search")),
        ]
    }

    /// Every request carries the same retrieval body; the GET routes do not read it
    async fn send(&self, method: Method, path: &str, token: &str) -> anyhow::Result<StatusCode> {
        self.send_json(method, path, token, r#"{"q":"Zhang"}"#)
            .await
    }

    async fn send_json(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: &str,
    ) -> anyhow::Result<StatusCode> {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1{path}"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))?;
        Ok(self.app.clone().oneshot(request).await?.status())
    }

    async fn search(
        &self,
        token: &str,
        body: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        let request = Request::post(format!("/api/v1/kbs/{}/search", self.kb))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        Ok(json!({ "status": status, "body": body }))
    }

    /// GETs a read path and returns the JSON (for content assertions; `send` only looks at the status code)
    async fn get_json(&self, path: &str, token: &str) -> anyhow::Result<serde_json::Value> {
        let request = Request::builder()
            .method("GET")
            .uri(format!("/api/v1{path}"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        Ok(json!({ "status": status, "body": body }))
    }

    /// Gives the fixture's knows fact a current chunk, a document version and an evidence quote.
    /// The chunk has doc_version=1 and the version table also records 1, so the evidence is not stale.
    async fn seed_evidence(&self) -> anyhow::Result<()> {
        let chunk = Uuid::now_v7();
        let version = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO chunks(id,kb_id,document_id,seq,text,doc_version)
             VALUES($1,$2,$3,0,'Zhang San knows Li Si.',1)",
        )
        .bind(chunk)
        .bind(self.kb)
        .bind(self.doc)
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "INSERT INTO document_versions(id,document_id,version,sha256)
             VALUES($1,$2,1,'x')",
        )
        .bind(version)
        .bind(self.doc)
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "INSERT INTO fact_evidence(fact_id,chunk_id,quote,document_id,doc_version,proposed_predicate)
             VALUES($1,$2,'Zhang San knows Li Si.',$3,1,'knows')",
        )
        .bind(self.fact)
        .bind(chunk)
        .bind(self.doc)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn cleanup(self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM organizations WHERE id = $1")
            .bind(self.org)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[tokio::test]
async fn a_read_token_of_a_base_viewer_gets_200_on_every_graph_read() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let token = f.read_token(f.kb).await;
        for (method, path) in f.read_paths() {
            let status = f.send(method, &path, &token).await?;
            anyhow::ensure!(status == StatusCode::OK, "{path}: {status}");
        }
        Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

#[tokio::test]
async fn a_token_limited_to_another_base_gets_404_on_every_graph_read() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let token = f.read_token(f.other_kb).await;
        for (method, path) in f.read_paths() {
            let status = f.send(method, &path, &token).await?;
            anyhow::ensure!(status == StatusCode::NOT_FOUND, "{path}: {status}");
        }
        Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

#[tokio::test]
async fn an_export_by_token_is_audited_under_its_owner_with_the_token_id() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let token = f.read_token(f.kb).await;
        let token_id = utopia_store::tokens::authenticate(&f.pool, &token)
            .await?
            .token_id;
        let path = format!("/kbs/{}/export?format=turtle", f.kb);
        let status = f.send(Method::GET, &path, &token).await?;
        anyhow::ensure!(status == StatusCode::OK, "{path}: {status}");

        let audited: (Option<Uuid>, serde_json::Value) = sqlx::query_as(
            "SELECT actor_id, detail FROM audit_events WHERE kb_id = $1 AND action = 'kb.exported'",
        )
        .bind(f.kb)
        .fetch_one(&f.pool)
        .await?;
        let expected = (
            Some(f.reader),
            json!({ "format": "ttl", "scope": "all", "token_id": token_id }),
        );
        anyhow::ensure!(audited == expected, "{audited:?}");
        Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

/// Ontology export: `scope=ontology` sends only the ontology's classes, relations, attributes and constraints; no documents, entities
/// or facts go into the file; the audit row carries the scope; an unknown scope is 422.
#[tokio::test]
async fn an_ontology_scope_export_carries_only_vocabulary() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        // The export gate follows the matrix role; admin can export under any version of this gate,
        // so the test does not depend on whether the gate is viewer or a higher role
        f.set_role(f.reader, f.kb, "admin").await?;
        let token = f.read_token(f.kb).await;

        // The fixture already has person / knows; add a literal attribute and one fact,
        // and the ontology export must carry the property's datatype range but no fact
        let (age, fact_of_age) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(
            "INSERT INTO relation_types(id,kb_id,key,label,temporal,kind,datatype)
             VALUES($1,$2,'age','age','state','attribute','number')",
        )
        .bind(age)
        .bind(f.kb)
        .execute(&f.pool)
        .await?;
        sqlx::query(
            "INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_value,recorded_at,confidence)
             VALUES($1,$2,$3,$4,'{\"value\": 42}'::jsonb,'2026-01-01',0.9)",
        )
        .bind(fact_of_age)
        .bind(f.kb)
        .bind(f.entity)
        .bind(age)
        .execute(&f.pool)
        .await?;

        let path = format!("/kbs/{}/export?format=turtle&scope=ontology", f.kb);
        let request = Request::get(format!("/api/v1{path}"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())?;
        let response = f.app.clone().oneshot(request).await?;
        anyhow::ensure!(response.status() == StatusCode::OK, "{}", response.status());
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body = String::from_utf8(bytes.to_vec())?;

        // The ontology's classes and relations go into the file, and the attribute has a datatype range (xsd:decimal)
        anyhow::ensure!(body.contains("person"), "class missing: {body}");
        anyhow::ensure!(body.contains("knows"), "relation missing: {body}");
        anyhow::ensure!(body.contains("age"), "attribute missing: {body}");
        anyhow::ensure!(
            body.contains("xsd:decimal"),
            "datatype range missing ({body})"
        );
        // None of the document/entity/fact/derivation IRI families appear
        anyhow::ensure!(!body.contains(":entity:"), "entity leaked: {body}");
        anyhow::ensure!(!body.contains(":fact:"), "fact leaked: {body}");
        anyhow::ensure!(!body.contains(":document:"), "document leaked: {body}");
        anyhow::ensure!(!body.contains(":derived:"), "derived leaked: {body}");

        let audited: (Option<Uuid>, serde_json::Value) = sqlx::query_as(
            "SELECT actor_id, detail FROM audit_events WHERE kb_id = $1 AND action = 'kb.exported'",
        )
        .bind(f.kb)
        .fetch_one(&f.pool)
        .await?;
        let token_id = utopia_store::tokens::authenticate(&f.pool, &token)
            .await?
            .token_id
            .to_string();
        anyhow::ensure!(
            audited.1["scope"] == json!("ontology") && audited.1["token_id"] == json!(token_id),
            "{audited:?}"
        );

        // An unknown scope is 422 (the same as an unknown format)
        let bad = format!("/kbs/{}/export?scope=banana", f.kb);
        let status = f.send(Method::GET, &bad, &token).await?;
        anyhow::ensure!(
            status == StatusCode::UNPROCESSABLE_ENTITY,
            "{bad}: {status}"
        );
        Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

#[tokio::test]
async fn a_search_past_depth_100_or_with_an_unknown_filters_field_gets_422() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let token = f.read_token(f.kb).await;
    let path = format!("/kbs/{}/search", f.kb);
    let mut statuses = Vec::new();
    for body in [
        r#"{"q":"Zhang","top_k":50,"offset":51}"#,
        r#"{"q":"Zhang","filters":{"source_id":"x"}}"#,
    ] {
        statuses.push(f.send_json(Method::POST, &path, &token, body).await);
    }
    f.cleanup().await?;
    let statuses = statuses.into_iter().collect::<anyhow::Result<Vec<_>>>()?;
    assert_eq!(statuses, [StatusCode::UNPROCESSABLE_ENTITY; 2]);
    Ok(())
}

/// An api source pushed each document in `identities`, all of which talk about harvest; another database has a source
async fn seed_pushed_and_foreign_sources(
    f: &Fixture,
    identities: &[&str],
) -> anyhow::Result<(Uuid, Uuid, Uuid)> {
    let (pushed, custom, foreign) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (kb, other_kb) = (f.kb, f.other_kb);
    sqlx::raw_sql(&format!(
        "INSERT INTO sources(id,kb_id,kind,name) VALUES
             ('{pushed}','{kb}','api','ci'), ('{custom}','{kb}','custom','poll'),
             ('{foreign}','{other_kb}','api','ci');"
    ))
    .execute(&f.pool)
    .await?;
    for identity in identities {
        let (doc, chunk) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(
            "INSERT INTO documents(id,kb_id,source_id,external_key,filename,sha256)
             VALUES($1,$2,$3,$4,$5,$5)",
        )
        .bind(doc)
        .bind(kb)
        .bind(pushed)
        .bind(format!("api:{identity}"))
        .bind(identity)
        .execute(&f.pool)
        .await?;
        sqlx::query(
            "INSERT INTO chunks(id,kb_id,document_id,seq,text) VALUES($1,$2,$3,0,'harvest notes')",
        )
        .bind(chunk)
        .bind(kb)
        .bind(doc)
        .execute(&f.pool)
        .await?;
        f.search.reindex_document(
            &kb.to_string(),
            &doc.to_string(),
            &[(chunk.to_string(), "harvest notes".into())],
        )?;
    }
    Ok((pushed, custom, foreign))
}

fn found_external_ids(found: &serde_json::Value) -> serde_json::Value {
    let mut ids: Vec<_> = found["body"]["results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|hit| hit["external_id"].clone())
        .collect();
    ids.sort_by_key(|id| id.to_string());
    json!({ "status": found["status"], "external_ids": ids })
}

#[tokio::test]
async fn a_search_by_source_and_external_id_prefix_docs_finds_only_docs_a_md() -> anyhow::Result<()>
{
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let (pushed, _, _) =
            seed_pushed_and_foreign_sources(&f, &["docs/a.md", "code/b.rs"]).await?;
        let token = f.read_token(f.kb).await;
        let all = f
            .search(&token, json!({ "q": "harvest", "source_id": pushed }))
            .await?;
        let docs = f
            .search(
                &token,
                json!({ "q": "harvest", "source_id": pushed, "external_id_prefix": "docs/" }),
            )
            .await?;
        anyhow::Ok((all, docs))
    }
    .await;
    f.cleanup().await?;
    let (all, docs) = result?;
    assert_eq!(
        found_external_ids(&all),
        json!({ "status": 200, "external_ids": ["code/b.rs", "docs/a.md"] })
    );
    assert_eq!(
        found_external_ids(&docs),
        json!({ "status": 200, "external_ids": ["docs/a.md"] })
    );
    Ok(())
}

#[tokio::test]
async fn a_search_by_another_bases_source_gets_404_and_a_prefix_without_a_push_source_gets_422(
) -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let (_, custom, foreign) = seed_pushed_and_foreign_sources(&f, &[]).await?;
        let token = f.read_token(f.kb).await;
        let mut codes = Vec::new();
        for body in [
            json!({ "q": "harvest", "source_id": foreign }),
            json!({ "q": "harvest", "external_id_prefix": "docs/" }),
            json!({ "q": "harvest", "source_id": custom, "external_id_prefix": "docs/" }),
        ] {
            let found = f.search(&token, body).await?;
            codes.push(json!([found["status"], found["body"]["code"]]));
        }
        anyhow::Ok(codes)
    }
    .await;
    f.cleanup().await?;
    assert_eq!(
        result?,
        vec![
            json!([404, null]),
            json!([422, "prefix_needs_push_source"]),
            json!([422, "prefix_needs_push_source"]),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn an_external_id_prefix_docs_underscore_finds_docs_a_md_but_not_docsxa_md(
) -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let (pushed, _, _) = seed_pushed_and_foreign_sources(
            &f,
            &["docs_a.md", "docsXa.md", "50%off.md", "50 percent off.md"],
        )
        .await?;
        let token = f.read_token(f.kb).await;
        let mut found = Vec::new();
        for prefix in ["docs_", "50%"] {
            let body = json!({ "q": "harvest", "source_id": pushed, "external_id_prefix": prefix });
            found.push(found_external_ids(&f.search(&token, body).await?));
        }
        anyhow::Ok(found)
    }
    .await;
    f.cleanup().await?;
    assert_eq!(
        result?,
        [
            json!({ "status": 200, "external_ids": ["docs_a.md"] }),
            json!({ "status": 200, "external_ids": ["50%off.md"] }),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn an_exact_name_search_by_a_read_token_returns_only_that_entity() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        sqlx::query(
            "INSERT INTO entities(id,kb_id,type_id,canonical_name)
             VALUES ($1,$2,$3,'Zhang San Jr')",
        )
        .bind(Uuid::now_v7())
        .bind(f.kb)
        .bind(f.person)
        .execute(&f.pool)
        .await?;
        let token = f.read_token(f.kb).await;
        let mut answers = Vec::new();
        for suffix in ["", "&exact=true"] {
            let request = Request::get(format!(
                "/api/v1/kbs/{}/entities?q=zhang%20san{suffix}",
                f.kb
            ))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())?;
            let response = f.app.clone().oneshot(request).await?;
            anyhow::ensure!(
                response.status() == StatusCode::OK,
                "{suffix}: {}",
                response.status()
            );
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
            answers.push(serde_json::from_slice::<serde_json::Value>(&bytes)?);
        }
        anyhow::ensure!(
            answers[0]["total"] == 2,
            "without exact both are found: {}",
            answers[0]
        );
        anyhow::ensure!(
            answers[1]["total"] == 1 && answers[1]["entities"][0]["id"] == json!(f.entity),
            "with exact only Zhang San is found: {}",
            answers[1]
        );
        Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

/// Instance provenance endpoint: a page of instances, each with its first few facts, each fact with its first live evidence.
/// The evidence must be readable (quote, source document, version verdict), not an id without content.
#[tokio::test]
async fn the_entity_type_evidence_endpoint_returns_instances_with_facts_and_evidence(
) -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        f.seed_evidence().await?;
        let token = f.read_token(f.kb).await;
        let path = format!("/kbs/{}/ontology/entity-types/{}/evidence", f.kb, f.person);
        let out = f.get_json(&path, &token).await?;
        anyhow::ensure!(out["status"] == 200, "{out:?}");
        // Both people (Zhang San, Li Si) are person
        anyhow::ensure!(out["body"]["total"] == 2, "{out:?}");
        let entities = out["body"]["entities"].as_array().unwrap();
        let zhang = entities
            .iter()
            .find(|e| e["name"] == "Zhang San")
            .expect("Zhang San among the instances");
        anyhow::ensure!(zhang["fact_count"] == 1, "{zhang:?}");
        let facts = zhang["facts"].as_array().unwrap();
        anyhow::ensure!(facts.len() == 1, "{facts:?}");
        let fact = &facts[0];
        anyhow::ensure!(fact["direction"] == "out", "{fact:?}");
        anyhow::ensure!(fact["predicate_key"] == "knows", "{fact:?}");
        anyhow::ensure!(fact["other_name"] == "Li Si", "{fact:?}");
        anyhow::ensure!(
            fact["evidence"]["quote"] == "Zhang San knows Li Si.",
            "{fact:?}"
        );
        anyhow::ensure!(fact["evidence"]["filename"] == "spec.md", "{fact:?}");
        anyhow::ensure!(fact["evidence"]["stale"] == false, "{fact:?}");
        // The other end (Li Si as object) also reads the same fact, in the opposite direction
        let lisi = entities
            .iter()
            .find(|e| e["name"] == "Li Si")
            .expect("Li Si among the instances");
        anyhow::ensure!(
            lisi["facts"][0]["direction"] == "in" && lisi["facts"][0]["id"] == fact["id"],
            "{lisi:?}"
        );
        Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

/// Relation facts endpoint: facts with this relation as predicate, subject name + other end/value, with evidence;
/// an attribute (literal object) goes the same way, and evidence is null when there is none.
#[tokio::test]
async fn the_relation_facts_endpoint_lists_its_facts_with_evidence() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        f.seed_evidence().await?;
        let token = f.read_token(f.kb).await;
        let path = format!("/kbs/{}/ontology/relation-types/{}/facts", f.kb, f.knows);
        let out = f.get_json(&path, &token).await?;
        anyhow::ensure!(out["status"] == 200, "{out:?}");
        anyhow::ensure!(out["body"]["total"] == 1, "{out:?}");
        let facts = out["body"]["facts"].as_array().unwrap();
        anyhow::ensure!(facts[0]["subject_name"] == "Zhang San", "{facts:?}");
        anyhow::ensure!(facts[0]["other_name"] == "Li Si", "{facts:?}");
        anyhow::ensure!(facts[0]["predicate_key"] == "knows", "{facts:?}");
        anyhow::ensure!(
            facts[0]["evidence"]["quote"] == "Zhang San knows Li Si.",
            "{facts:?}"
        );

        // Attribute: the object is a literal; with no evidence row, evidence is null
        let attr = Uuid::now_v7();
        let afact = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO relation_types(id,kb_id,key,label,temporal,kind)
             VALUES($1,$2,'depth','depth','state','attribute')",
        )
        .bind(attr)
        .bind(f.kb)
        .execute(&f.pool)
        .await?;
        sqlx::query(
            "INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_value,recorded_at,confidence)
             VALUES($1,$2,$3,$4,jsonb_build_object('value','3200','unit','m'),now(),0.9)",
        )
        .bind(afact)
        .bind(f.kb)
        .bind(f.entity)
        .bind(attr)
        .execute(&f.pool)
        .await?;
        let path = format!("/kbs/{}/ontology/relation-types/{}/facts", f.kb, attr);
        let out = f.get_json(&path, &token).await?;
        anyhow::ensure!(out["status"] == 200 && out["body"]["total"] == 1, "{out:?}");
        let facts = out["body"]["facts"].as_array().unwrap();
        anyhow::ensure!(facts[0]["subject_name"] == "Zhang San", "{facts:?}");
        anyhow::ensure!(facts[0]["object_value"]["value"] == "3200", "{facts:?}");
        anyhow::ensure!(facts[0]["evidence"].is_null(), "{facts:?}");
        Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}
