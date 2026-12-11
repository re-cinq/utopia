//! #550: read IDs through the actual authenticated MCP handler, against PostgreSQL.
use super::*;
use std::sync::Arc;
use tools::{ToolCtx, ToolResult};

const CORRECTION: &str = "2026-03-20T12:00:00.123456Z";

struct Fixture {
    state: AppState,
    org: Uuid,
    ws: Uuid,
    kb: Uuid,
    other_kb: Uuid,
    subject: Uuid,
    object: Uuid,
    fact: Uuid,
    corrected: Uuid,
    attribute: Uuid,
    derived: Uuid,
    derived_value: Uuid,
    document: Uuid,
    chunk: Uuid,
    token: String,
    dir: std::path::PathBuf,
}

impl Fixture {
    async fn new() -> anyhow::Result<Option<Self>> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let pool = sqlx::PgPool::connect(&url).await?;
        Self::with_pool(pool).await.map(Some)
    }

    /// The same seed, with the pool supplied by the caller: tests of pool parameters (such as a minimal pool) go through here
    async fn with_pool(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        utopia_store::db::migrate(&pool).await?;
        let dir = std::env::temp_dir().join(format!("utopia-mcp-{}", Uuid::now_v7()));
        let search = Arc::new(utopia_search::SearchIndex::open(&dir.join("search"))?);
        let config = utopia_core::config::AppConfig {
            data_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut f = Self {
            state: AppState::new(pool.clone(), &config, search, "test-only".into()),
            org: Uuid::now_v7(),
            ws: Uuid::now_v7(),
            kb: Uuid::now_v7(),
            other_kb: Uuid::now_v7(),
            subject: Uuid::now_v7(),
            object: Uuid::now_v7(),
            fact: Uuid::now_v7(),
            corrected: Uuid::now_v7(),
            attribute: Uuid::now_v7(),
            derived: Uuid::now_v7(),
            derived_value: Uuid::now_v7(),
            document: Uuid::now_v7(),
            chunk: Uuid::now_v7(),
            token: String::new(),
            dir,
        };
        let (user, ty, relation, attr, rule, business, chunk2) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        // Interpolation is limited to locally generated UUIDs and the fixed timestamp.
        sqlx::raw_sql(&format!(
            r#"
            INSERT INTO organizations(id,name) VALUES ('{org}','mcp-test');
            INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','mcp-test');
            INSERT INTO users(id,org_id,email,password_hash,display_name)
                VALUES ('{user}','{org}','{user}@example.test','unused','MCP reader');
            INSERT INTO knowledge_bases(id,workspace_id,name) VALUES
                ('{kb}','{ws}','mcp-test'), ('{other_kb}','{ws}','other-base');
            INSERT INTO kb_members(kb_id,user_id,role) VALUES ('{kb}','{user}','viewer');
            INSERT INTO entity_types(id,kb_id,key,label) VALUES ('{ty}','{kb}','thing','Thing');
            INSERT INTO relation_types(id,kb_id,key,label,kind,datatype) VALUES
                ('{relation}','{kb}','works_for','works for','relation',NULL),
                ('{attr}','{kb}','weight','weight','attribute','number');
            INSERT INTO entities(id,kb_id,type_id,canonical_name,created_at) VALUES
                ('{subject}','{kb}','{ty}','Alice','2026-01-01'),
                ('{object}','{kb}','{ty}','Acme','2026-01-01');
            INSERT INTO documents(id,kb_id,filename,sha256,created_at)
                VALUES ('{document}','{kb}','orchard.md',repeat('0',64),'2026-01-01');
            INSERT INTO chunks(id,kb_id,document_id,seq,text,created_at) VALUES
                ('{chunk}','{kb}','{document}',0,repeat('orchard ',120),'2026-01-01'),
                ('{chunk2}','{kb}','{document}',1,'Alice works for Acme.','2026-01-01');
            INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_id,valid_from,
                valid_from_precision,recorded_at,invalidated_at) VALUES
                ('{fact}','{kb}','{subject}','{relation}','{object}','2026-01-01',
                 'day','2026-03-10','{correction}');
            INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_id,valid_from,
                valid_from_precision,recorded_at,supersedes) VALUES
                ('{corrected}','{kb}','{subject}','{relation}','{object}','2026-02-01',
                 'day','{correction}','{fact}');
            INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_value,valid_from,
                valid_from_precision,recorded_at) VALUES
                ('{attribute}','{kb}','{subject}','{attr}','{{"value":7,"unit":"kg"}}',
                 '2026-01-01','year','2026-03-10');
            INSERT INTO fact_evidence(fact_id,chunk_id,document_id,doc_version,quote) VALUES
                ('{fact}','{chunk}','{document}',1,'Alice works for Acme.'),
                ('{corrected}','{chunk}','{document}',1,'Alice works for Acme.'),
                ('{corrected}','{chunk2}','{document}',1,'Alice works for Acme.');
            INSERT INTO fact_qualifiers(fact_id,qualifier_type_id,value)
                VALUES ('{corrected}','{attr}','{{"value":3,"unit":"kg"}}');
            INSERT INTO rules(id,kb_id,predicate_id,kind)
                VALUES ('{rule}','{kb}','{relation}','symmetric');
            INSERT INTO derived_facts(id,kb_id,subject_id,predicate_id,object_id,rule_id,
                derived_at,invalidated_at,valid_from,valid_from_precision) VALUES
                ('{derived}','{kb}','{object}','{relation}','{subject}','{rule}',
                 '2026-03-15','2026-04-01','2026-01-01','day');
            INSERT INTO fact_derivations(derived_fact_id,premise_fact_id,seq)
                VALUES ('{derived}','{fact}',0);
            INSERT INTO attribute_rules(id,kb_id,name,subject_type_id,conclusion,
                conclude_predicate_id,conclude_value) VALUES
                ('{business}','{kb}','Weight rule','{ty}','attribute','{attr}',
                 '{{"value":8,"unit":"kg"}}');
            INSERT INTO derived_facts(id,kb_id,subject_id,predicate_id,object_value,
                attribute_rule_id,derived_at,valid_from,valid_from_precision) VALUES
                ('{derived_value}','{kb}','{subject}','{attr}','{{"value":8,"unit":"kg"}}',
                 '{business}','2026-03-15','2026-01-01','day');
            INSERT INTO fact_derivations(derived_fact_id,premise_fact_id,seq)
                VALUES ('{derived_value}','{attribute}',0);
        "#,
            org = f.org,
            ws = f.ws,
            kb = f.kb,
            other_kb = f.other_kb,
            subject = f.subject,
            object = f.object,
            document = f.document,
            chunk = f.chunk,
            fact = f.fact,
            corrected = f.corrected,
            attribute = f.attribute,
            derived = f.derived,
            derived_value = f.derived_value,
            correction = CORRECTION
        ))
        .execute(&pool)
        .await?;
        f.token = utopia_store::tokens::issue(&pool, user, "MCP test", "read", Some(&[f.kb]), None)
            .await?
            .1;
        f.state.search.reindex_document(
            &f.kb.to_string(),
            &f.document.to_string(),
            &[(f.chunk.to_string(), "orchard ".repeat(120))],
        )?;
        Ok(f)
    }

    async fn request(
        &self,
        kb: Uuid,
        method: &str,
        params: Value,
    ) -> crate::error::ApiResult<Json<Value>> {
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            format!("Bearer {}", self.token).parse().unwrap(),
        );
        respond(
            State(self.state.clone()),
            Path(kb),
            headers,
            Json(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})),
        )
        .await
    }

    /// A notification (no `id`), sent through the handler the route actually mounts
    async fn notify(&self, token: &str, method: &str) -> axum::response::Response {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        match handle(
            State(self.state.clone()),
            Path(self.kb),
            headers,
            Json(json!({"jsonrpc":"2.0","method":method})),
        )
        .await
        {
            Ok(response) => response,
            Err(e) => axum::response::IntoResponse::into_response(e),
        }
    }

    async fn call(&self, name: &str, args: Value) -> anyhow::Result<Value> {
        let response = self
            .request(self.kb, "tools/call", json!({"name":name,"arguments":args}))
            .await
            .map_err(|_| anyhow::anyhow!("MCP request failed"))?
            .0;
        assert!(response.get("error").is_none(), "{response}");
        Ok(response["result"].clone())
    }

    async fn clean(self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM organizations WHERE id=$1")
            .bind(self.org)
            .execute(&self.state.pool)
            .await?;
        let dir = self.dir.clone();
        drop(self);
        // Tantivy can finish a background file operation after the state is dropped.
        // Retry only that teardown race; persistent or unrelated IO errors still fail.
        for attempt in 0..10 {
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty && attempt < 9 => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

fn uuid(value: &Value) -> Uuid {
    value.as_str().unwrap().parse().unwrap()
}

/// Call a tool, taking the step that hands its result to the UI (#942). The MCP reply has no such step, so call it directly
async fn step_of(
    f: &Fixture,
    sources: &[utopia_core::models::DataSourceView],
    name: &str,
    args: Value,
) -> Value {
    let ctx = ToolCtx {
        state: &f.state,
        kb_id: f.kb,
        workspace_id: f.ws,
        mounted_sources: sources,
        can_write: false,
        actor: None,
        via_token: None,
        question: None,
    };
    tools::dispatch(&ctx, &mut ToolSink::default(), name, &args)
        .await
        .step
}

/// Every item in `want` must be present at this step and equal; an item written as null must be absent
fn step_has(step: &Value, want: Value) -> anyhow::Result<()> {
    for (key, value) in want.as_object().expect("the fields to check") {
        anyhow::ensure!(
            step.get(key).unwrap_or(&Value::Null) == value,
            "`{key}` should be {value} in {step}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn record_axis_subseconds_survive_authenticated_rdf_export() -> anyhow::Result<()> {
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use oxrdf::{vocab::xsd, Term};
    use tower::ServiceExt;

    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    async fn check(f: &Fixture) -> anyhow::Result<()> {
        let generated: chrono::DateTime<chrono::Utc> = "2026-03-01T00:00:00.100001Z".parse()?;
        let invalidated: chrono::DateTime<chrono::Utc> = "2026-03-01T00:00:00.100002Z".parse()?;
        for (table, created, deleted, id) in [
            ("facts", "recorded_at", "invalidated_at", f.fact),
            ("derived_facts", "derived_at", "invalidated_at", f.derived),
            ("documents", "created_at", "deleted_at", f.document),
        ] {
            sqlx::query(&format!(
                "UPDATE {table} SET {created}=$2,{deleted}=$3 WHERE id=$1"
            ))
            .bind(id)
            .bind(generated)
            .bind(invalidated)
            .execute(&f.state.pool)
            .await?;
        }
        let snapshot_sql = "SELECT jsonb_build_array(
            (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM facts t WHERE kb_id=$1),
            (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM documents t WHERE kb_id=$1),
            (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM derived_facts t WHERE kb_id=$1))";
        let before: Value = sqlx::query_scalar(snapshot_sql)
            .bind(f.kb)
            .fetch_one(&f.state.pool)
            .await?;
        let auth = utopia_store::tokens::authenticate(&f.state.pool, &f.token).await?;
        let jwt = crate::auth::issue_token(&f.state, auth.user_id)?;
        let app = crate::api::router(f.state.clone(), &Default::default());
        let names = crate::rdf::Names::new(f.kb, None).map_err(anyhow::Error::msg)?;
        let subjects = [
            names.fact(f.fact),
            names.derived(f.derived),
            names.document(f.document),
        ];
        let mut exports = Vec::new();
        for (format, parser_format) in [
            ("turtle", oxrdfio::RdfFormat::Turtle),
            (
                "jsonld",
                oxrdfio::RdfFormat::JsonLd {
                    profile: oxrdfio::JsonLdProfileSet::empty(),
                },
            ),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("/api/v1/kbs/{}/export?format={format}", f.kb))
                        .header("authorization", format!("Bearer {jwt}"))
                        .body(Body::empty())?,
                )
                .await?;
            anyhow::ensure!(response.status() == StatusCode::OK, "export rejected");
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await?;
            let quads = oxrdfio::RdfParser::from_format(parser_format)
                .for_slice(&bytes)
                .collect::<Result<std::collections::HashSet<_>, _>>()?;
            for subject in &subjects {
                for (predicate, expected) in [
                    ("generatedAtTime", generated),
                    ("invalidatedAtTime", invalidated),
                ] {
                    let q = quads
                        .iter()
                        .find(|q| {
                            q.subject == subject.clone().into()
                                && q.predicate.as_str()
                                    == format!("http://www.w3.org/ns/prov#{predicate}")
                        })
                        .ok_or_else(|| anyhow::anyhow!("missing {predicate} for {subject}"))?;
                    let Term::Literal(literal) = &q.object else {
                        anyhow::bail!("timestamp is not literal");
                    };
                    anyhow::ensure!(
                        literal.datatype() == xsd::DATE_TIME,
                        "timestamp type changed"
                    );
                    let actual: chrono::DateTime<chrono::Utc> = literal.value().parse()?;
                    anyhow::ensure!(
                        actual == expected,
                        "record timestamp truncated: {actual} != {expected}"
                    );
                }
            }
            exports.push(quads);
        }
        anyhow::ensure!(exports[0] == exports[1], "formats disagree");
        let after: Value = sqlx::query_scalar(snapshot_sql)
            .bind(f.kb)
            .fetch_one(&f.state.pool)
            .await?;
        anyhow::ensure!(before == after, "export changed records");
        Ok(())
    }
    let result = check(&f).await;
    let cleanup = f.clean().await;
    result.and(cleanup)
}

/// Disputes and violations must be exported as **separate resources** (0062), rather than hiding the dispute in a footnote of the fact;
/// the export itself is read-only: after it runs, the two rows in the KB are still there unchanged
#[tokio::test]
async fn contest_state_survives_authenticated_rdf_export() -> anyhow::Result<()> {
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use oxrdf::Term;
    use tower::ServiceExt;

    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    async fn check(f: &Fixture) -> anyhow::Result<()> {
        let (conflict, settled, violation, retired, cycle) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        sqlx::raw_sql(&format!(
            "INSERT INTO fact_conflicts (id, kb_id, old_fact_id, new_fact_id, reason)
             VALUES ('{conflict}', '{kb}', '{fact}', '{corrected}', 'simultaneous');
             INSERT INTO fact_conflicts
                 (id, kb_id, old_fact_id, new_fact_id, reason, status, resolution, resolved_at)
             VALUES ('{settled}', '{kb}', '{attribute}', '{corrected}', 'no_time',
                     'resolved', 'kept_both', '2026-03-21');
             INSERT INTO axiom_violations (id, kb_id, kind, left_fact, right_fact)
             VALUES ('{violation}', '{kb}', 'asymmetry', '{fact}', '{corrected}');
             INSERT INTO axiom_violations
                 (id, kb_id, kind, left_fact, right_fact, status, resolution, decided_at)
             VALUES ('{retired}', '{kb}', 'functional', '{fact}', '{fact}',
                     'resolved', 'criterion_changed', '2026-03-22');
             INSERT INTO axiom_violations (id, kb_id, kind, left_fact, right_fact, path)
             VALUES ('{cycle}', '{kb}', 'cycle', '{fact}', '{attribute}',
                     '{{{fact},{corrected},{attribute}}}');",
            kb = f.kb,
            fact = f.fact,
            corrected = f.corrected,
            attribute = f.attribute,
        ))
        .execute(&f.state.pool)
        .await?;
        // The export must not touch these two tables: it is a read-only snapshot, not a trigger for cleanup
        let snapshot_sql = "SELECT jsonb_build_array(
            (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM fact_conflicts t WHERE kb_id=$1),
            (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM axiom_violations t WHERE kb_id=$1))";
        let before: Value = sqlx::query_scalar(snapshot_sql)
            .bind(f.kb)
            .fetch_one(&f.state.pool)
            .await?;
        let auth = utopia_store::tokens::authenticate(&f.state.pool, &f.token).await?;
        let jwt = crate::auth::issue_token(&f.state, auth.user_id)?;
        let app = crate::api::router(f.state.clone(), &Default::default());
        let names = crate::rdf::Names::new(f.kb, None).map_err(anyhow::Error::msg)?;
        let rdf_type = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
        let has = |quads: &std::collections::HashSet<oxrdf::Quad>,
                   s: &oxrdf::NamedNode,
                   p: &str,
                   o: &str| {
            quads.iter().any(|q| {
                q.subject == s.clone().into()
                    && q.predicate.as_str() == p
                    && (q.object.to_string() == o || q.object.to_string() == format!("<{o}>"))
            })
        };
        for (format, parser_format) in [
            ("turtle", oxrdfio::RdfFormat::Turtle),
            (
                "jsonld",
                oxrdfio::RdfFormat::JsonLd {
                    profile: oxrdfio::JsonLdProfileSet::empty(),
                },
            ),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("/api/v1/kbs/{}/export?format={format}", f.kb))
                        .header("authorization", format!("Bearer {jwt}"))
                        .body(Body::empty())?,
                )
                .await?;
            anyhow::ensure!(response.status() == StatusCode::OK, "export rejected");
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await?;
            let quads = oxrdfio::RdfParser::from_format(parser_format)
                .for_slice(&bytes)
                .collect::<Result<std::collections::HashSet<_>, _>>()?;

            // Disputes: each of the two resource kinds is its own class, each linked to two facts; an open violation points back to its criterion
            let c = names.fact_conflict(conflict);
            anyhow::ensure!(has(&quads, &c, rdf_type, "urn:utopia:ns:FactConflict"));
            for (pred, fact) in [
                ("priorStatement", f.fact),
                ("incomingStatement", f.corrected),
            ] {
                anyhow::ensure!(
                    has(
                        &quads,
                        &c,
                        &format!("urn:utopia:ns:{pred}"),
                        &names.fact(fact).to_string()
                    ),
                    "conflict lost its {pred}"
                );
            }
            let s = names.fact_conflict(settled);
            anyhow::ensure!(
                has(&quads, &s, "urn:utopia:ns:resolution", "\"kept_both\""),
                "resolved conflict lost its disposition"
            );

            let v = names.axiom_violation(violation);
            anyhow::ensure!(has(&quads, &v, rdf_type, "urn:utopia:ns:AxiomViolation"));
            anyhow::ensure!(has(
                &quads,
                &v,
                "urn:utopia:ns:onStatement",
                &names.fact(f.fact).to_string()
            ));
            anyhow::ensure!(
                has(
                    &quads,
                    &v,
                    "urn:utopia:ns:criterion",
                    "http://www.w3.org/2002/07/owl#AsymmetricProperty"
                ),
                "open violation lost its criterion"
            );
            // The fixture's works_for has no import IRI, so the criterion hangs off its own stable identifier
            let relation_iri = format!("urn:utopia:kb:{}:relation:works_for", f.kb);
            anyhow::ensure!(
                has(&quads, &v, "urn:utopia:ns:onRelation", &relation_iri),
                "open violation lost the relation its criterion lives on"
            );
            // A closed row does not report its criterion: the ontology version that produced it may no longer exist
            let r = names.axiom_violation(retired);
            anyhow::ensure!(
                quads.iter().all(|q| {
                    !(q.subject == r.clone().into()
                        && (q.predicate.as_str() == "urn:utopia:ns:criterion"
                            || q.predicate.as_str() == "urn:utopia:ns:onRelation"))
                }),
                "resolved violation claimed a criterion"
            );

            // The ring's path is ordered evidence: walk it along rdf:List, and the order must not change
            let cy = names.axiom_violation(cycle);
            let mut node = quads
                .iter()
                .find(|q| {
                    q.subject == cy.clone().into()
                        && q.predicate.as_str() == "urn:utopia:ns:evidencePath"
                })
                .map(|q| q.object.clone())
                .ok_or_else(|| anyhow::anyhow!("cycle lost its path"))?;
            let nil = Term::from(oxrdf::NamedNode::new_unchecked(
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#nil",
            ));
            let mut walked = Vec::new();
            while node != nil {
                let first = quads
                    .iter()
                    .find(|q| {
                        q.subject.to_string() == node.to_string()
                            && q.predicate.as_str()
                                == "http://www.w3.org/1999/02/22-rdf-syntax-ns#first"
                    })
                    .map(|q| q.object.clone())
                    .ok_or_else(|| anyhow::anyhow!("list node without first"))?;
                walked.push(first.to_string());
                node = quads
                    .iter()
                    .find(|q| {
                        q.subject.to_string() == node.to_string()
                            && q.predicate.as_str()
                                == "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest"
                    })
                    .map(|q| q.object.clone())
                    .ok_or_else(|| anyhow::anyhow!("list node without rest"))?;
            }
            let expected: Vec<String> = [f.fact, f.corrected, f.attribute]
                .iter()
                .map(|x| names.fact(*x).to_string())
                .collect();
            anyhow::ensure!(walked == expected, "cycle order did not survive {format}");

            // Contested facts stay ordinary facts: the dispute is a separate resource alongside, not a label
            for fact in [f.fact, f.corrected] {
                anyhow::ensure!(
                    has(
                        &quads,
                        &names.fact(fact),
                        rdf_type,
                        "http://www.w3.org/1999/02/22-rdf-syntax-ns#Statement"
                    ),
                    "contested fact stopped being a statement"
                );
            }
        }
        let after: Value = sqlx::query_scalar(snapshot_sql)
            .bind(f.kb)
            .fetch_one(&f.state.pool)
            .await?;
        anyhow::ensure!(before == after, "export changed conflict/violation records");
        Ok(())
    }
    let result = check(&f).await;
    let cleanup = f.clean().await;
    result.and(cleanup)
}

/// `criterion_changed` is written by the system (0062: the ontology-change transaction absorbs old criterion rows), and is not a verdict
/// that a person can submit; the verdict endpoint accepting it would mean having a person sign on the machine's behalf
#[tokio::test]
async fn criterion_changed_is_not_a_human_disposition() -> anyhow::Result<()> {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    async fn check(f: &Fixture) -> anyhow::Result<()> {
        // A verdict needs edit rights: the member in the fixture is a viewer
        sqlx::query("UPDATE kb_members SET role = 'editor' WHERE kb_id = $1")
            .bind(f.kb)
            .execute(&f.state.pool)
            .await?;
        let violation = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO axiom_violations (id, kb_id, kind, left_fact, right_fact)
             VALUES ($1, $2, 'functional', $3, $3)",
        )
        .bind(violation)
        .bind(f.kb)
        .bind(f.fact)
        .execute(&f.state.pool)
        .await?;
        let auth = utopia_store::tokens::authenticate(&f.state.pool, &f.token).await?;
        let jwt = crate::auth::issue_token(&f.state, auth.user_id)?;
        let app = crate::api::router(f.state.clone(), &Default::default());
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/v1/kbs/{}/review/violations/{violation}",
                        f.kb
                    ))
                    .header("authorization", format!("Bearer {jwt}"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"resolution":"criterion_changed"}"#))?,
            )
            .await?;
        anyhow::ensure!(
            response.status() == StatusCode::UNPROCESSABLE_ENTITY,
            "a system disposition was accepted as a human decision: {}",
            response.status()
        );
        let still_open: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM axiom_violations
                            WHERE id = $1 AND status = 'open' AND resolution IS NULL)",
        )
        .bind(violation)
        .fetch_one(&f.state.pool)
        .await?;
        anyhow::ensure!(still_open, "rejected decision still touched the row");
        Ok(())
    }
    let result = check(&f).await;
    let cleanup = f.clean().await;
    result.and(cleanup)
}

/// A criterion that cannot be resolved for an open violation makes the whole export refused (0062): a resource with a dangling criterion
/// must not be emitted, since the reader would get a criterion that points at no relation. A deterministic error
/// is better than a half-lying file
#[tokio::test]
async fn an_unresolvable_criterion_fails_the_export_closed() -> anyhow::Result<()> {
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    async fn check(f: &Fixture) -> anyhow::Result<()> {
        // detail.predicate_id points at a predicate that does not exist: the open row's criterion cannot be resolved,
        // so contest_integrity must stop it before the first byte
        let dangling = Uuid::now_v7();
        sqlx::query(&format!(
            "INSERT INTO axiom_violations (id, kb_id, kind, left_fact, right_fact, detail)
             VALUES ('{}', '{}', 'derived_contradiction', '{}', '{}',
                     '{{\"axiom\":\"self_loop\",\"predicate_id\":\"{dangling}\"}}'::jsonb)",
            Uuid::now_v7(),
            f.kb,
            f.fact,
            f.fact,
        ))
        .execute(&f.state.pool)
        .await?;
        let auth = utopia_store::tokens::authenticate(&f.state.pool, &f.token).await?;
        let jwt = crate::auth::issue_token(&f.state, auth.user_id)?;
        let app = crate::api::router(f.state.clone(), &Default::default());
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/kbs/{}/export?format=turtle", f.kb))
                    .header("authorization", format!("Bearer {jwt}"))
                    .body(axum::body::Body::empty())?,
            )
            .await?;
        anyhow::ensure!(
            response.status() == StatusCode::UNPROCESSABLE_ENTITY,
            "expected the contested-state contract to refuse the export, got {}",
            response.status()
        );
        Ok(())
    }
    let result = check(&f).await;
    let cleanup = f.clean().await;
    result.and(cleanup)
}

/// Each export's snapshot transaction is busy for the whole stream: it holds one connection until the file has been sent. If the ledger were written
/// after the transaction, it would ask the pool for a second connection while already holding one: on a minimal pool
/// (2 connections) two concurrent exports would starve each other's audit into timeout. So the order must be:
/// write the ledger first and release the connection, and only then start the long transaction that holds on. Both exports should land
/// kb.exported on the next line, rather than waiting on a connection that will never come
#[tokio::test]
async fn concurrent_exports_on_a_minimum_pool_still_record_their_audits() -> anyhow::Result<()> {
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    // The minimal supported pool: two connections. The short acquire timeout is only so a failing probe does not wait too long -
    // the assertion does not depend on the clock, only on whether the ledger row exists
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(std::time::Duration::from_millis(400))
        .connect(&url)
        .await?;
    let f = Fixture::with_pool(pool).await?;

    let auth = utopia_store::tokens::authenticate(&f.state.pool, &f.token).await?;
    let jwt = crate::auth::issue_token(&f.state, auth.user_id)?;
    let app = crate::api::router(f.state.clone(), &Default::default());
    let uri = format!("/api/v1/kbs/{}/export?format=turtle", f.kb);

    let export = |app: axum::Router| {
        let uri = uri.clone();
        let jwt = jwt.clone();
        async move {
            let response = app
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header("authorization", format!("Bearer {jwt}"))
                        .body(Body::empty())?,
                )
                .await?;
            let status = response.status();
            let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024).await?;
            Ok::<(StatusCode, axum::body::Bytes), anyhow::Error>((status, bytes))
        }
    };
    // One-shot failure ceiling: even if truly starved it only waits a few more seconds, and must not hang
    let (a, b) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let (a, b) = tokio::join!(export(app.clone()), export(app));
        (a.unwrap(), b.unwrap())
    })
    .await?;
    anyhow::ensure!(a.0 == StatusCode::OK, "export A rejected: {}", a.0);
    anyhow::ensure!(b.0 == StatusCode::OK, "export B rejected: {}", b.0);
    anyhow::ensure!(!a.1.is_empty() && !b.1.is_empty(), "export body empty");

    // Two exports, two ledger rows: if either one's audit is starved by the pool, it shows up here
    let audits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_events WHERE kb_id = $1 AND action = 'kb.exported'",
    )
    .bind(f.kb)
    .fetch_one(&f.state.pool)
    .await?;
    anyhow::ensure!(
        audits == 2,
        "two exports must each record kb.exported, got {audits}"
    );

    // After both streams have sent, the connections must go home: borrowing the whole pool (two) should succeed at once
    // If the snapshot transaction has not released, this would hit the acquire timeout
    let c1 = f.state.pool.acquire().await?;
    let c2 = f.state.pool.acquire().await?;
    drop(c2);
    drop(c1);
    f.clean().await
}

/// `authorize` and the audit row read through the main pool, so the pool a tool query uses is observed by calling `tools::dispatch` directly
async fn find_alice_through(state: &AppState, f: &Fixture) -> ToolResult {
    let ctx = ToolCtx {
        state,
        kb_id: f.kb,
        workspace_id: f.ws,
        mounted_sources: &[],
        can_write: false,
        actor: None,
        via_token: None,
        question: None,
    };
    tools::dispatch(
        &ctx,
        &mut ToolSink::default(),
        "find_entities",
        &json!({"name":"Alice"}),
    )
    .await
}

async fn two_connection_pool(url: &str) -> anyhow::Result<sqlx::PgPool> {
    Ok(sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(std::time::Duration::from_millis(400))
        .connect(url)
        .await?)
}

#[tokio::test]
async fn find_entities_answers_while_every_main_connection_is_held() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let f = Fixture::with_pool(two_connection_pool(&url).await?).await?;
    let state = f
        .state
        .clone()
        .with_interactive_pool(sqlx::PgPool::connect(&url).await?);
    let held = (f.state.pool.acquire().await?, f.state.pool.acquire().await?);

    let result = find_alice_through(&state.for_interactive_reads(), &f).await;
    drop(held);
    assert_eq!(
        (result.is_error, result.text),
        (
            false,
            format!("Best match: {} | Alice | Thing | 2 facts", f.subject)
        )
    );
    f.clean().await
}

#[tokio::test]
async fn find_entities_returns_a_tool_error_when_every_interactive_connection_is_held(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let f = Fixture::new().await?.unwrap();
    let interactive = two_connection_pool(&url).await?;
    let state = f.state.clone().with_interactive_pool(interactive.clone());
    let held = (interactive.acquire().await?, interactive.acquire().await?);

    let result = find_alice_through(&state.for_interactive_reads(), &f).await;
    drop(held);
    assert!(result.is_error);
    f.clean().await
}

#[tokio::test]
async fn a_notification_is_accepted_with_no_body_and_still_needs_a_token() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    for method in [
        "notifications/initialized",
        "notifications/cancelled",
        "notifications/roots/list_changed",
    ] {
        let response = f.notify(&f.token.clone(), method).await;
        assert_eq!(
            response.status(),
            axum::http::StatusCode::ACCEPTED,
            "{method}"
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        assert!(body.is_empty(), "{method}: {body:?}");
    }
    let refused = f.notify("not-a-token", "notifications/initialized").await;
    assert_eq!(refused.status(), axum::http::StatusCode::UNAUTHORIZED);
    // A request with an id still gets a JSON-RPC answer
    let pong = f
        .request(f.kb, "ping", json!({}))
        .await
        .map_err(|_| anyhow::anyhow!("ping"))?
        .0;
    assert_eq!(pong["id"], 1);
    f.clean().await
}

#[tokio::test]
async fn refused_and_executed_calls_are_each_audited_once() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let auth = utopia_store::tokens::authenticate(&f.state.pool, &f.token).await?;
    for (args, is_error, count) in [(json!({}), true, 1), (json!({"query":"orchard"}), false, 2)] {
        let result = f.call("search_chunks", args).await?;
        assert_eq!(result["isError"], is_error);
        if is_error {
            assert!(result.get("structuredContent").is_none());
        }
        let rows: Vec<(Uuid, Uuid, String, Uuid, Value)> = sqlx::query_as(
            "SELECT kb_id, actor_id, target_kind, target_id, detail FROM audit_events
             WHERE kb_id=$1 AND action='mcp.tool_called'",
        )
        .bind(f.kb)
        .fetch_all(&f.state.pool)
        .await?;
        assert_eq!(rows.len(), count);
        for row in rows {
            assert_eq!(
                row,
                (
                    f.kb,
                    auth.user_id,
                    "personal_token".into(),
                    auth.token_id,
                    json!({"tool":"search_chunks"}),
                )
            );
        }
    }
    f.clean().await
}

#[tokio::test]
async fn find_entities_returns_ranked_ids_and_keeps_text() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = f.call("find_entities", json!({"name":"Alice"})).await?;
    assert_eq!(result["isError"], false);
    assert_eq!(
        uuid(&result["structuredContent"]["entities"][0]["id"]),
        f.subject
    );
    assert_eq!(
        result["structuredContent"]["entities"][0]["type_key"],
        "thing"
    );
    assert_eq!(
        result["content"][0]["text"],
        format!("Best match: {} | Alice | Thing | 2 facts", f.subject)
    );
    let empty = f.call("find_entities", json!({"name":"Nobody"})).await?;
    assert_eq!(empty["isError"], false);
    assert_eq!(empty["structuredContent"]["entities"], json!([]));
    assert_eq!(empty["content"][0]["text"], "No matching entities.");
    let invalid = f.call("find_entities", json!({})).await?;
    assert_eq!(invalid["isError"], true);
    assert!(invalid.get("structuredContent").is_none());
    assert!(f
        .request(
            f.other_kb,
            "tools/call",
            json!({"name":"find_entities","arguments":{"name":"Alice"}})
        )
        .await
        .is_err());
    let listed = f
        .request(f.kb, "tools/list", json!({}))
        .await
        .map_err(|e| e.0)?
        .0;
    assert!(!listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "remember"));
    f.clean().await
}

#[tokio::test]
async fn wrong_string_types_are_refused_and_audited_without_writing_memory() -> anyhow::Result<()> {
    let Some(mut f) = Fixture::new().await? else {
        return Ok(());
    };
    let auth = utopia_store::tokens::authenticate(&f.state.pool, &f.token).await?;
    sqlx::query("UPDATE kb_members SET role='editor' WHERE kb_id=$1 AND user_id=$2")
        .bind(f.kb)
        .bind(auth.user_id)
        .execute(&f.state.pool)
        .await?;
    f.token = utopia_store::tokens::issue(
        &f.state.pool,
        auth.user_id,
        "argument types",
        "write",
        Some(&[f.kb]),
        None,
    )
    .await?
    .1;
    let mut calls = 0_i64;
    for (name, key) in [("search_chunks", "query"), ("remember", "text")] {
        for value in [
            json!(123),
            json!(false),
            json!(["pressure"]),
            json!({"text":"pressure"}),
        ] {
            let response = f.call(name, json!({key:value})).await?;
            assert_eq!(response["isError"], true, "{response}");
            assert!(response["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("must be a string"));
            assert!(response.get("structuredContent").is_none());
            calls += 1;
            let audited: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM audit_events WHERE kb_id=$1 AND action='mcp.tool_called'",
            )
            .bind(f.kb)
            .fetch_one(&f.state.pool)
            .await?;
            assert_eq!(audited, calls);
        }
    }
    let memories: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM documents WHERE kb_id=$1 AND external_key='memory:log'",
    )
    .bind(f.kb)
    .fetch_one(&f.state.pool)
    .await?;
    assert_eq!(memories, 0);
    let good = f.call("search_chunks", json!({"query":"orchard"})).await?;
    assert_eq!(good["isError"], false);
    assert!(!good["structuredContent"]["chunks"]
        .as_array()
        .unwrap()
        .is_empty());
    f.clean().await
}

#[tokio::test]
async fn search_chunks_returns_chunk_and_document_ids_with_the_same_excerpt() -> anyhow::Result<()>
{
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = f.call("search_chunks", json!({"query":"orchard"})).await?;
    assert_eq!(result["isError"], false);
    assert_eq!(result["structuredContent"]["limit"], 6);
    assert_eq!(result["structuredContent"]["limit_reached"], false);
    let chunk = &result["structuredContent"]["chunks"][0];
    assert_eq!(uuid(&chunk["chunk_id"]), f.chunk);
    assert_eq!(uuid(&chunk["document_id"]), f.document);
    assert_eq!(chunk["seq"], 0);
    assert_eq!(chunk["truncated"], true);
    assert_eq!(
        result["content"][0]["text"],
        format!(
            "[1] \"orchard.md\" section 1 (document_id: {}):\n{}",
            f.document,
            chunk["text"].as_str().unwrap()
        )
    );
    let empty = f
        .call(
            "search_chunks",
            json!({"query":"orchard","as_of":"2025-01-01"}),
        )
        .await?;
    assert_eq!(empty["structuredContent"]["chunks"], json!([]));
    assert_eq!(empty["isError"], false);
    assert_eq!(empty["structuredContent"]["limit_reached"], false);
    assert_eq!(empty["content"][0]["text"], "No results.");
    let mut indexed = vec![(f.chunk.to_string(), "orchard ".repeat(120))];
    for seq in 2..8 {
        let id = Uuid::now_v7();
        let text = format!("orchard section {seq}");
        sqlx::query("INSERT INTO chunks(id,kb_id,document_id,seq,text) VALUES ($1,$2,$3,$4,$5)")
            .bind(id)
            .bind(f.kb)
            .bind(f.document)
            .bind(seq)
            .bind(&text)
            .execute(&f.state.pool)
            .await?;
        indexed.push((id.to_string(), text));
    }
    f.state
        .search
        .reindex_document(&f.kb.to_string(), &f.document.to_string(), &indexed)?;
    let capped = f.call("search_chunks", json!({"query":"orchard"})).await?;
    assert_eq!(capped["isError"], false);
    assert_eq!(capped["structuredContent"]["limit"], 6);
    assert_eq!(capped["structuredContent"]["limit_reached"], true);
    let chunks = capped["structuredContent"]["chunks"].as_array().unwrap();
    assert_eq!(chunks.len(), 6);
    let ids: std::collections::HashSet<Uuid> =
        chunks.iter().map(|c| uuid(&c["chunk_id"])).collect();
    assert_eq!(ids.len(), 6);
    for chunk in chunks {
        assert_eq!(uuid(&chunk["document_id"]), f.document);
        assert!(indexed.iter().any(|(id, _)| chunk["chunk_id"] == *id));
    }
    f.clean().await
}

#[tokio::test]
async fn entity_fact_qualifier_text_preserves_the_stored_string() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let value = json!({"value":"等级 \"A\" / C:\\reports\\a.txt\n第二行\""});
    sqlx::query("UPDATE fact_qualifiers SET value=$2 WHERE fact_id=$1")
        .bind(f.corrected)
        .bind(&value)
        .execute(&f.state.pool)
        .await?;
    let result = f
        .call("entity_facts", json!({"entity_id":f.subject}))
        .await?;
    assert_eq!(result["isError"], false);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains(&format!("[weight: {}]", value["value"].as_str().unwrap())),
        "{text}"
    );
    let fact = result["structuredContent"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|fact| fact["id"] == f.corrected.to_string())
        .unwrap();
    assert_eq!(fact["qualifiers"][0]["value"], value);
    let stored: Value = sqlx::query_scalar("SELECT value FROM fact_qualifiers WHERE fact_id=$1")
        .bind(f.corrected)
        .fetch_one(&f.state.pool)
        .await?;
    assert_eq!(stored, value);
    f.clean().await
}

#[tokio::test]
async fn entity_facts_reads_back_a_statements_role_words() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    sqlx::query(
        "INSERT INTO statement_qualifiers(fact_id,role,value,chunk_id)
         VALUES ($1,'lines','{\"value\":\"10-42\"}'::jsonb,$2)",
    )
    .bind(f.corrected)
    .bind(f.chunk)
    .execute(&f.state.pool)
    .await?;
    let result = f
        .call("entity_facts", json!({"entity_id":f.subject}))
        .await?;
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("lines: 10-42]"), "{text}");
    let fact = result["structuredContent"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|fact| uuid(&fact["id"]) == f.corrected)
        .unwrap();
    assert_eq!(
        fact["statement_qualifiers"],
        json!([{"role":"lines","value":{"value":"10-42"},"entity_id":null,"entity_name":null,
            "chunk_ids":[f.chunk]}])
    );
    f.clean().await
}

/// Gives `fact` one document and one chunk per source, each citing it.
async fn cite(f: &Fixture, fact: Uuid, sources: i64) -> anyhow::Result<()> {
    sqlx::query(
        "WITH docs AS (
             INSERT INTO documents (id, kb_id, filename, sha256)
             SELECT gen_random_uuid(), $1, 'doc-' || n, gen_random_uuid()::text
               FROM generate_series(1, $3) n
             RETURNING id),
         chunks AS (
             INSERT INTO chunks (id, kb_id, document_id, seq, text)
             SELECT gen_random_uuid(), $1, id, 0, 'cited' FROM docs
             RETURNING id, document_id)
         INSERT INTO fact_evidence (fact_id, chunk_id, document_id, quote)
         SELECT $2, id, document_id, 'cited' FROM chunks",
    )
    .bind(f.kb)
    .bind(fact)
    .bind(sources as i32)
    .execute(&f.state.pool)
    .await?;
    Ok(())
}

#[tokio::test]
async fn the_entity_detail_and_entity_facts_say_when_a_names_document_list_is_partial(
) -> anyhow::Result<()> {
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use tower::ServiceExt;
    use utopia_store::names::{record, NAME_EVIDENCE_READ};

    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let pool = &f.state.pool;
    let over = record(pool, f.kb, f.subject, "Alice B.", None, None)
        .await?
        .unwrap();
    let at = record(pool, f.kb, f.subject, "A. B.", None, None)
        .await?
        .unwrap();
    record(pool, f.kb, f.subject, "AB", None, None).await?;
    cite(&f, over, NAME_EVIDENCE_READ + 8).await?;
    cite(&f, at, NAME_EVIDENCE_READ).await?;

    let auth = utopia_store::tokens::authenticate(pool, &f.token).await?;
    let jwt = crate::auth::issue_token(&f.state, auth.user_id)?;
    let response = crate::api::router(f.state.clone(), &Default::default())
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/kbs/{}/entities/{}", f.kb, f.subject))
                .header("authorization", format!("Bearer {jwt}"))
                .body(Body::empty())?,
        )
        .await?;
    let detail: Value = serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await?)?;
    let tool = f
        .call("entity_facts", json!({"entity_id":f.subject}))
        .await?;
    // The entity detail route and the MCP tool give the same answer per name
    for (read, names) in [
        ("entity detail", &detail["names"]),
        ("entity_facts", &tool["structuredContent"]["names"]),
    ] {
        let names = names
            .as_array()
            .unwrap_or_else(|| panic!("{read}: {names}"));
        let name = |value: &str| names.iter().find(|n| n["name"] == value).unwrap();
        let listed = |value: &str| name(value)["document_ids"].as_array().unwrap().len() as i64;
        assert_eq!(
            name("Alice B.")["evidence_count"],
            json!(NAME_EVIDENCE_READ + 8),
            "{read}"
        );
        assert_eq!(listed("Alice B."), NAME_EVIDENCE_READ, "{read}");
        assert_eq!(
            name("Alice B.")["document_ids_partial"],
            json!(true),
            "{read}"
        );
        // As many sources as the list reads: every one is listed, so the list is complete
        assert_eq!(
            name("A. B.")["evidence_count"],
            json!(NAME_EVIDENCE_READ),
            "{read}"
        );
        assert_eq!(listed("A. B."), NAME_EVIDENCE_READ, "{read}");
        assert_eq!(
            name("A. B.")["document_ids_partial"],
            json!(false),
            "{read}"
        );
        assert_eq!(name("AB")["evidence_count"], json!(0), "{read}");
        assert_eq!(name("AB")["document_ids_partial"], json!(false), "{read}");
    }
    f.clean().await
}

#[tokio::test]
async fn entity_facts_keeps_identity_values_filters_and_both_clocks() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let broker = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO relation_types(id,kb_id,key,label,kind)
         VALUES ($1,$2,'broker','Broker','relation')",
    )
    .bind(broker)
    .bind(f.kb)
    .execute(&f.state.pool)
    .await?;
    sqlx::query(
        "INSERT INTO fact_qualifiers(fact_id,qualifier_type_id,entity_id)
         VALUES ($1,$2,$3)",
    )
    .bind(f.corrected)
    .bind(broker)
    .bind(f.object)
    .execute(&f.state.pool)
    .await?;
    let result = f
        .call("entity_facts", json!({"entity_id":f.subject}))
        .await?;
    let data = &result["structuredContent"];
    assert_eq!(uuid(&data["entity"]["id"]), f.subject);
    let facts = data["facts"].as_array().unwrap();
    let corrected = facts
        .iter()
        .find(|r| uuid(&r["id"]) == f.corrected)
        .unwrap();
    assert_eq!(corrected["recorded_at"], CORRECTION);
    let qualifiers = corrected["qualifiers"].as_array().unwrap();
    let weight = qualifiers.iter().find(|q| q["key"] == "weight").unwrap();
    assert_eq!(weight["value"], json!({"value":3,"unit":"kg"}));
    assert!(weight["entity_id"].is_null());
    assert!(weight["entity_name"].is_null());
    assert_eq!(
        qualifiers.iter().find(|q| q["key"] == "broker").unwrap(),
        &json!({
            "qualifier_type_id":broker,"key":"broker","label":"Broker",
            "value":null,"entity_id":f.object,"entity_name":"Acme",
        })
    );
    assert!(result["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("broker: Acme"));
    assert_eq!(uuid(&corrected["supersedes"]), f.fact);
    assert_eq!(
        corrected["document_ids"],
        json!([f.document]),
        "same source is deduplicated"
    );
    let attribute = facts
        .iter()
        .find(|r| uuid(&r["id"]) == f.attribute)
        .unwrap();
    assert_eq!(attribute["object_value"], json!({"value":7,"unit":"kg"}));
    assert_eq!(attribute["valid_from_precision"], "year");
    let derived = &data["derived_facts"][0];
    assert_eq!(uuid(&derived["id"]), f.derived_value);
    assert_eq!(derived["object_value"], json!({"value":8,"unit":"kg"}));
    assert_eq!(derived["rule"], "business");
    assert!(derived["rule_id"].is_null());
    uuid(&derived["attribute_rule_id"]);
    // The same UUID is the RDF statement's identity, not a newly minted response ID.
    let exported =
        utopia_store::export::facts_page(&mut f.state.pool.begin().await?, f.kb, None).await?;
    assert!(exported
        .iter()
        .any(|r| r.id == uuid(&corrected["id"]) && r.documents == vec![f.document]));
    let incoming = f
        .call("entity_facts", json!({"entity_id":f.object}))
        .await?;
    assert_eq!(incoming["structuredContent"]["facts"][0]["direction"], "in");
    assert_eq!(
        uuid(&incoming["structuredContent"]["facts"][0]["other_id"]),
        f.subject
    );
    let limited = f
        .call("entity_facts", json!({"entity_id":f.subject,"limit":1}))
        .await?;
    assert_eq!(
        limited["structuredContent"]["facts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(limited["structuredContent"]["truncated"], true);
    let filtered = f
        .call(
            "entity_facts",
            json!({"entity_id":f.subject,"predicate":"weight"}),
        )
        .await?;
    assert_eq!(
        filtered["structuredContent"]["facts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        uuid(&filtered["structuredContent"]["facts"][0]["id"]),
        f.attribute
    );
    let empty = f
        .call(
            "entity_facts",
            json!({"entity_id":f.subject,"at":"2025-01-01","as_of":CORRECTION}),
        )
        .await?;
    assert_eq!(empty["structuredContent"]["facts"], json!([]));
    assert_eq!(empty["structuredContent"]["derived_facts"], json!([]));
    assert_eq!(empty["isError"], false);
    let history = f
        .call(
            "entity_facts",
            json!({"entity_id":f.subject,"before":CORRECTION,"as_of":"2026-05-01"}),
        )
        .await?;
    let old = history["structuredContent"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| uuid(&r["id"]) == f.fact)
        .unwrap();
    assert_eq!(old["invalidated_at"], CORRECTION);
    assert_eq!(
        history["structuredContent"]["as_of"],
        "2026-03-20T12:00:00.123455Z"
    );
    assert!(history["structuredContent"]["derived_facts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| uuid(&r["id"]) == f.derived));
    let early = f
        .call(
            "entity_facts",
            json!({"entity_id":f.subject,"as_of":"2026-03-12"}),
        )
        .await?;
    assert_eq!(early["structuredContent"]["derived_facts"], json!([]));
    // Supplying a foreign entity UUID must not reveal its name or facts.
    sqlx::query("INSERT INTO entities(id,kb_id,canonical_name) VALUES ($1,$2,'Hidden')")
        .bind(f.other_kb)
        .bind(f.other_kb)
        .execute(&f.state.pool)
        .await?;
    let foreign = f
        .call("entity_facts", json!({"entity_id":f.other_kb}))
        .await?;
    assert_eq!(foreign["isError"], true);
    assert_eq!(foreign["content"][0]["text"], "Entity not found.");
    assert!(foreign.get("structuredContent").is_none());
    f.clean().await
}

#[tokio::test]
async fn changes_shows_the_superseded_value_even_outside_the_window() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let previous_employer = Uuid::now_v7();
    sqlx::query("INSERT INTO entities(id,kb_id,canonical_name) VALUES ($1,$2,'Former employer')")
        .bind(previous_employer)
        .bind(f.kb)
        .execute(&f.state.pool)
        .await?;
    sqlx::query("UPDATE facts SET object_id=$1 WHERE id=$2")
        .bind(previous_employer)
        .bind(f.fact)
        .execute(&f.state.pool)
        .await?;

    // The assertion before 3 March 10 is both outside the window and excluded by kinds, so the previous value cannot be found by looking at neighboring events
    let args = json!({"since":"2026-03-20","until":"2026-03-20","kinds":["corrected"]});
    let result = f.call("changes", args).await?;
    let changes = result["structuredContent"]["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("Alice works for old: Former employer → new: Acme"),
        "{text}"
    );
    assert_eq!(changes[0]["previous_object_name"], "Former employer");
    assert_eq!(changes[0]["object_name"], "Acme");
    assert_eq!(changes[0].get("previous_object_value"), Some(&Value::Null));
    f.clean().await
}

#[tokio::test]
async fn entity_facts_pages_filtered_rows_without_repeating_time_ties() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    async fn check(f: &Fixture) -> anyhow::Result<()> {
        let extra: Vec<Uuid> = (0..4).map(|_| Uuid::new_v4()).collect();
        sqlx::query(
            "INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_value,
                               valid_from,valid_from_precision,recorded_at)
             SELECT extra.id,f.kb_id,f.subject_id,f.predicate_id,
                    jsonb_build_object('value',extra.n),f.valid_from,
                    f.valid_from_precision,f.recorded_at
             FROM facts f CROSS JOIN unnest($2::uuid[]) WITH ORDINALITY extra(id,n)
             WHERE f.id=$1",
        )
        .bind(f.attribute)
        .bind(&extra)
        .execute(&f.state.pool)
        .await?;
        let mut expected = extra;
        expected.push(f.attribute);
        expected.sort();
        for offset in [0, 2, 3, 4, 5, 99] {
            let page = f
                .call(
                    "entity_facts",
                    json!({"entity_id":f.subject,"predicate":"weight","limit":2,
                           "offset":offset,"at":"2026-01-01","before":CORRECTION}),
                )
                .await?;
            let data = &page["structuredContent"];
            assert_eq!(page["isError"], false);
            assert_eq!(data["offset"], offset);
            assert_eq!(data["matched_facts"], 5);
            let ids: Vec<Uuid> = data["facts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|fact| uuid(&fact["id"]))
                .collect();
            assert_eq!(ids, expected[offset.min(5)..(offset + 2).min(5)]);
            let next = (offset + 2 < 5).then_some(offset + 2);
            assert_eq!(data["next_offset"], json!(next));
            assert_eq!(data["truncated"], next.is_some());
            if let Some(next) = next {
                assert!(page["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("offset={next}")));
            }
        }
        Ok(())
    }
    let result = check(&f).await;
    f.clean().await?;
    result
}

#[tokio::test]
async fn paged_tools_advertise_offsets_and_refuse_invalid_values() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let listed = f
        .request(f.kb, "tools/list", json!({}))
        .await
        .map_err(|e| e.0)?
        .0;
    for name in ["entity_facts", "changes"] {
        let tool = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap();
        assert_eq!(
            tool["inputSchema"]["properties"]["offset"]["type"],
            "integer"
        );
        assert_eq!(tool["inputSchema"]["properties"]["offset"]["minimum"], 0);
    }
    for offset in [
        json!(-1),
        json!(1.5),
        json!("2"),
        json!(null),
        json!(u64::MAX),
    ] {
        for tool in ["entity_facts", "changes"] {
            let result = f
                .call(
                    tool,
                    json!({"entity_id":f.subject,"since":"2026","offset":offset}),
                )
                .await?;
            assert_eq!(result["isError"], true, "{tool}: {result}");
            assert!(result.get("structuredContent").is_none());
        }
    }
    f.clean().await
}

#[tokio::test]
async fn changes_returns_fact_ids_and_a_reusable_correction_timestamp() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = f
        .call(
            "changes",
            json!({"since":"2026-03-20","until":"2026-03-20","kinds":["corrected"]}),
        )
        .await?;
    let change = &result["structuredContent"]["changes"][0];
    assert_eq!(uuid(&change["fact_id"]), f.corrected);
    assert_eq!(uuid(&change["document_id"]), f.document);
    assert_eq!(change["at"], CORRECTION);
    assert_eq!(result["structuredContent"]["until"], "2026-03-21T00:00:00Z");
    assert!(result["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains(CORRECTION));
    let before = f
        .call(
            "entity_facts",
            json!({"entity_id":f.object,"before":change["at"]}),
        )
        .await?;
    assert_eq!(uuid(&before["structuredContent"]["facts"][0]["id"]), f.fact);
    let empty = f
        .call("changes", json!({"since":"2025","until":"2025"}))
        .await?;
    assert_eq!(empty["structuredContent"]["changes"], json!([]));
    assert_eq!(empty["structuredContent"]["limit_reached"], false);
    assert_eq!(empty["isError"], false);
    let started = chrono::Utc::now();
    let open = f.call("changes", json!({"since":"2026-03-20"})).await?;
    let finished = chrono::Utc::now();
    let data = &open["structuredContent"];
    let until: chrono::DateTime<chrono::Utc> = data["until"].as_str().unwrap().parse()?;
    let since: chrono::DateTime<chrono::Utc> = data["since"].as_str().unwrap().parse()?;
    assert_eq!(open["isError"], false);
    assert_eq!(data["since"], "2026-03-20T00:00:00Z");
    assert!(started <= until && until <= finished);
    assert_eq!(data["limit_reached"], false);
    let changes = data["changes"].as_array().unwrap();
    assert!(changes
        .iter()
        .any(|c| uuid(&c["fact_id"]) == f.corrected && c["at"] == CORRECTION));
    for change in changes {
        let at: chrono::DateTime<chrono::Utc> = change["at"].as_str().unwrap().parse()?;
        assert!(since <= at && at < until);
    }
    sqlx::query(
        "INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_value,recorded_at)
                 SELECT gen_random_uuid(),kb_id,subject_id,predicate_id,
                        jsonb_build_object('value',n),'2026-03-21'::timestamptz
                 FROM facts CROSS JOIN generate_series(1,41) n WHERE id=$1",
    )
    .bind(f.attribute)
    .execute(&f.state.pool)
    .await?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM facts WHERE kb_id=$1 AND recorded_at='2026-03-21' ORDER BY id",
    )
    .bind(f.kb)
    .fetch_all(&f.state.pool)
    .await?;
    // Two kinds of event for the same fact at the same moment happen to straddle a page; sorting by time or by fact id alone is not enough
    sqlx::query("UPDATE facts SET invalidated_at=recorded_at WHERE id=$1")
        .bind(ids[39])
        .execute(&f.state.pool)
        .await?;
    let capped = f
        .call(
            "changes",
            json!({"since":"2026-03-21","until":"2026-03-21"}),
        )
        .await?;
    assert_eq!(
        capped["structuredContent"]["changes"]
            .as_array()
            .unwrap()
            .len(),
        40
    );
    assert_eq!(capped["structuredContent"]["limit_reached"], true);
    assert_eq!(capped["structuredContent"]["offset"], 0);
    assert_eq!(capped["structuredContent"]["next_offset"], 40);
    assert!(capped["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("offset=40"));
    assert_eq!(
        capped["structuredContent"]["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| (uuid(&event["fact_id"]), event["kind"].as_str().unwrap()))
            .collect::<Vec<_>>(),
        ids[..40]
            .iter()
            .map(|id| (*id, "asserted"))
            .collect::<Vec<_>>()
    );
    let last = f
        .call(
            "changes",
            json!({"since":"2026-03-21","until":"2026-03-21","offset":40}),
        )
        .await?;
    let events = last["structuredContent"]["changes"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(uuid(&events[0]["fact_id"]), ids[39]);
    assert_eq!(events[0]["kind"], "rejected");
    assert_eq!(uuid(&events[1]["fact_id"]), ids[40]);
    assert_eq!(last["structuredContent"]["offset"], 40);
    assert!(last["structuredContent"]["next_offset"].is_null());
    assert_eq!(last["structuredContent"]["limit_reached"], false);
    let exhausted = f
        .call(
            "changes",
            json!({"since":"2026-03-21","until":"2026-03-21","offset":42}),
        )
        .await?;
    assert_eq!(exhausted["structuredContent"]["changes"], json!([]));
    assert!(exhausted["structuredContent"]["next_offset"].is_null());
    assert_eq!(exhausted["isError"], false);
    // Forty items does not mean there is a next page; after filtering, offset again, and assert exactly forty events remain
    let full_last = f
        .call(
            "changes",
            json!({"since":"2026-03-21","until":"2026-03-21","offset":1,
                   "entity_id":f.subject,"kinds":["asserted"]}),
        )
        .await?;
    assert_eq!(full_last["structuredContent"]["limit_reached"], true);
    assert!(full_last["structuredContent"]["next_offset"].is_null());
    assert_eq!(
        full_last["structuredContent"]["changes"]
            .as_array()
            .unwrap()
            .len(),
        40
    );
    f.clean().await
}

#[tokio::test]
async fn opposite_directions_reach_authenticated_path_output() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    async fn check(f: &Fixture) -> anyhow::Result<()> {
        let (a, b, p) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(
            "INSERT INTO relation_types(id,kb_id,key,label) VALUES ($1,$2,'supplies','supplies')",
        )
        .bind(p)
        .bind(f.kb)
        .execute(&f.state.pool)
        .await?;
        for (id, name) in [(a, "A"), (b, "B")] {
            sqlx::query("INSERT INTO entities(id,kb_id,canonical_name) VALUES ($1,$2,$3)")
                .bind(id)
                .bind(f.kb)
                .bind(name)
                .execute(&f.state.pool)
                .await?;
        }
        for (s, o) in [(a, b), (b, a)] {
            utopia_store::graph::insert_fact(
                &f.state.pool,
                f.kb,
                s,
                Some(p),
                o,
                utopia_store::graph::Validity::starting(
                    Some("2026-01-01T00:00:00Z".parse()?),
                    Some("day"),
                ),
                0.9,
            )
            .await?;
        }
        let snapshot_sql = "SELECT jsonb_build_array(
            (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM facts t WHERE kb_id=$1),
            (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM entities t WHERE kb_id=$1),
            (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM relation_types t WHERE kb_id=$1),
            (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM derived_facts t WHERE kb_id=$1),
            (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM rules t WHERE kb_id=$1),
            (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM jobs t WHERE payload->>'kb_id'=$1::text))";
        let before: Value = sqlx::query_scalar(snapshot_sql)
            .bind(f.kb)
            .fetch_one(&f.state.pool)
            .await?;
        for (from, to, left, right) in [
            (a, b, "A —supplies→ B", "A ←supplies— B"),
            (b, a, "B —supplies→ A", "B ←supplies— A"),
        ] {
            let result = f
                .call(
                    "paths_between",
                    json!({"from":from,"to":to,"max_hops":1,"at":"2026-06-01"}),
                )
                .await?;
            let text = result["content"][0]["text"].as_str().unwrap_or_default();
            anyhow::ensure!(
                text.contains(left) && text.contains(right),
                "opposite path lost: {text}"
            );
            anyhow::ensure!(text.contains("2 paths"), "unexpected path count: {text}");
        }
        let after: Value = sqlx::query_scalar(snapshot_sql)
            .bind(f.kb)
            .fetch_one(&f.state.pool)
            .await?;
        anyhow::ensure!(before == after, "path read changed business data");
        Ok(())
    }
    let result = check(&f).await;
    let cleanup = f.clean().await;
    result.and(cleanup)
}

/// An end given by id must really be in this KB. Before, a nonexistent id (mistyped, or from another KB) produced
/// "no path between them", which reads like a fact about the graph; the names in the result were also just the id string
#[tokio::test]
async fn a_path_to_an_unknown_id_says_so() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (missing, foreign, loner) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO entities(id,kb_id,canonical_name) VALUES ($1,$2,'Elsewhere'), ($3,$4,'Loner')",
    )
    .bind(foreign)
    .bind(f.other_kb)
    .bind(loner)
    .bind(f.kb)
    .execute(&f.state.pool)
    .await?;
    for (args, text) in [
        (
            json!({"from":missing,"to":f.object}),
            format!("Unknown `from`: no entity with id {missing} in this base."),
        ),
        (
            json!({"from":f.subject,"to":foreign}),
            format!("Unknown `to`: no entity with id {foreign} in this base."),
        ),
    ] {
        let result = f.call("paths_between", args).await?;
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(result["content"][0]["text"], text.as_str());
    }
    // An id that is in the KB: when there is no path, still say so, and say it by name
    let none = f
        .call("paths_between", json!({"from":f.subject,"to":loner}))
        .await?;
    assert_eq!(none["isError"], false);
    let text = none["content"][0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("No path of up to 3 hops between Alice and Loner."),
        "{text}"
    );
    // When a path is found, the opening line also writes the names
    let found = f
        .call("paths_between", json!({"from":f.subject,"to":f.object}))
        .await?;
    let header = found["content"][0]["text"]
        .as_str()
        .unwrap()
        .lines()
        .next()
        .unwrap();
    assert!(header.contains(" between Alice and Acme "), "{header}");
    f.clean().await
}

#[tokio::test]
async fn missing_entities_and_empty_graph_reads_keep_their_results() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let isolated = Uuid::now_v7();
    sqlx::query("INSERT INTO entities(id,kb_id,canonical_name) VALUES ($1,$2,'Isolated')")
        .bind(isolated)
        .bind(f.kb)
        .execute(&f.state.pool)
        .await?;
    for (name, args, is_error, text) in [
        (
            "entity_facts",
            json!({"entity_id":"Nobody"}),
            true,
            "Invalid entity: no entity named \"Nobody\" in this base (expected a name, or the uuid returned by find_entities).",
        ),
        (
            "neighbors",
            json!({"entity":"Nobody"}),
            false,
            "Unknown entity: no entity named \"Nobody\" in this base.",
        ),
        (
            "timeline",
            json!({"entity":"Nobody"}),
            false,
            "Unknown entity: no entity named \"Nobody\" in this base.",
        ),
        (
            "paths_between",
            json!({"from":"Nobody","to":f.object}),
            false,
            "Unknown `from`: no entity named \"Nobody\" in this base.",
        ),
        (
            "paths_between",
            json!({"from":f.subject,"to":"Nobody"}),
            false,
            "Unknown `to`: no entity named \"Nobody\" in this base.",
        ),
        ("neighbors", json!({"entity":f.other_kb}), false, "Entity not found."),
        ("timeline", json!({"entity":f.other_kb}), false, "Entity not found."),
        (
            "neighbors",
            json!({"entity":isolated}),
            false,
            "Isolated (untyped): no linked entities.",
        ),
        (
            "timeline",
            json!({"entity":isolated}),
            false,
            "Isolated (untyped): no dated facts; 0 facts carry no date (entity_facts lists them).",
        ),
    ] {
        let result = f.call(name, args).await?;
        assert_eq!(result["isError"], is_error, "{name}: {result}");
        assert_eq!(result["content"][0]["text"], text, "{name}");
        assert!(result.get("structuredContent").is_none());
    }
    let empty = f
        .call("paths_between", json!({"from":f.subject,"to":isolated}))
        .await?;
    assert_eq!(empty["isError"], false);
    assert!(empty["content"][0]["text"]
        .as_str()
        .unwrap()
        .starts_with("No path of up to 3 hops between "));
    assert!(empty.get("structuredContent").is_none());
    f.clean().await
}

#[tokio::test]
async fn remembered_clock_times_do_not_receive_the_date_only_offset() -> anyhow::Result<()> {
    let Some(mut f) = Fixture::new().await? else {
        return Ok(());
    };
    let auth = utopia_store::tokens::authenticate(&f.state.pool, &f.token).await?;
    sqlx::query("UPDATE kb_members SET role='editor' WHERE kb_id=$1 AND user_id=$2")
        .bind(f.kb)
        .bind(auth.user_id)
        .execute(&f.state.pool)
        .await?;
    f.token = utopia_store::tokens::issue(
        &f.state.pool,
        auth.user_id,
        "memory time test",
        "write",
        Some(&[f.kb]),
        None,
    )
    .await?
    .1;
    for (input, stored, echoed) in [
        ("2026", "2026-01-01 12:00", "2026"),
        ("2026-09", "2026-09-01 12:00", "2026-09"),
        ("2026-09-20", "2026-09-20 12:00", "2026-09-20"),
        (
            "2026-09-20T18:30:00Z",
            "2026-09-20 18:30",
            "2026-09-20T18:30:00Z",
        ),
        (
            "2026-09-20T18:30:45.123Z",
            "2026-09-20 18:30",
            "2026-09-20T18:30:45Z",
        ),
        (
            "2026-09-20T18:30:00+08:00",
            "2026-09-20 10:30",
            "2026-09-20T10:30:00Z",
        ),
        (
            "2026-09-20T18:30:00-04:00",
            "2026-09-20 22:30",
            "2026-09-20T22:30:00Z",
        ),
        ("2026-09-20T23Z", "2026-09-20 23:00", "2026-09-20T23Z"),
        ("2026-09-20T23:45Z", "2026-09-20 23:45", "2026-09-20T23:45Z"),
        ("2026-09-20T23+02:00", "2026-09-20 21:00", "2026-09-20T21Z"),
        (
            "2026-09-20T23:45-02:00",
            "2026-09-21 01:45",
            "2026-09-21T01:45Z",
        ),
        // The shared parser deliberately falls back to day precision without a zone.
        ("2026-09-20T18:30:00", "2026-09-20 12:00", "2026-09-20"),
    ] {
        let sentence = format!("inspection at {input}");
        let result = f
            .call("remember", json!({"text":sentence,"occurred_at":input}))
            .await?;
        assert_eq!(result["isError"], false);
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(&format!("(effective {echoed})")));
        let text: String = sqlx::query_scalar(
            "SELECT text FROM chunks WHERE kb_id=$1 ORDER BY created_at DESC,seq DESC LIMIT 1",
        )
        .bind(f.kb)
        .fetch_one(&f.state.pool)
        .await?;
        assert_eq!(text, format!("[{stored}] {sentence}"), "input: {input}");
    }
    // Missing/invalid input keeps the existing 'now' fallback.
    for input in [Value::Null, json!(""), json!("not-a-date")] {
        let before = chrono::Utc::now();
        let result = f
            .call("remember", json!({"text":"fallback","occurred_at":input}))
            .await?;
        let after = chrono::Utc::now();
        assert_eq!(result["isError"], false);
        let reply = result["content"][0]["text"].as_str().unwrap();
        let echoed = reply
            .split("(effective ")
            .nth(1)
            .unwrap()
            .split(')')
            .next()
            .unwrap();
        let time: chrono::DateTime<chrono::Utc> = echoed.parse()?;
        assert!(before <= time && time <= after);
        let text: String = sqlx::query_scalar(
            "SELECT text FROM chunks WHERE kb_id=$1 ORDER BY created_at DESC,seq DESC LIMIT 1",
        )
        .bind(f.kb)
        .fetch_one(&f.state.pool)
        .await?;
        assert_eq!(
            text,
            format!("[{}] fallback", time.format("%Y-%m-%d %H:%M"))
        );
    }
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE kind='memory_ingest' AND payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id=$1)")
        .bind(f.kb).fetch_one(&f.state.pool).await?;
    assert_eq!(queued, 15);
    sqlx::query("DELETE FROM jobs WHERE kind='memory_ingest' AND payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id=$1)")
        .bind(f.kb).execute(&f.state.pool).await?;
    f.clean().await
}

#[tokio::test]
async fn declared_property_links_survive_authenticated_rdf_export() -> anyhow::Result<()> {
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    use utopia_core::models::RelationAxioms;
    use utopia_store::ontology::{
        create_relation_type, create_relation_with_iri, update_relation_type,
    };

    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    async fn check(f: &Fixture) -> anyhow::Result<()> {
        const IMPORTED: &str = "https://example.test/worksFor";
        let root = create_relation_with_iri(
            &f.state.pool,
            f.kb,
            "employment",
            "Employment",
            "",
            IMPORTED,
            false,
            false,
            &[],
            &[],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing imported relation"))?;
        let mut declared = Vec::new();
        let mut parent = root;
        for key in ["manages", "directs", "leads"] {
            let ax = RelationAxioms {
                sub_property_of: Some(parent),
                ..Default::default()
            };
            let id = create_relation_type(
                &f.state.pool,
                f.kb,
                key,
                key,
                "state",
                ax,
                "",
                "relation",
                &[],
                &[],
                None,
                None,
            )
            .await?;
            declared.push((id, key, parent));
            parent = id;
        }
        let inverse = create_relation_type(
            &f.state.pool,
            f.kb,
            "employs",
            "Employs",
            "state",
            RelationAxioms {
                inverse_of: Some(root),
                ..Default::default()
            },
            "",
            "relation",
            &[],
            &[],
            None,
            None,
        )
        .await?;
        // Store exactly the reciprocal declaration too; export must not manufacture it.
        update_relation_type(
            &f.state.pool,
            f.kb,
            root,
            "Employment",
            "state",
            RelationAxioms {
                inverse_of: Some(inverse),
                ..Default::default()
            },
            "",
            None,
            None,
            None,
            None,
        )
        .await?;
        let other = create_relation_type(
            &f.state.pool,
            f.other_kb,
            "employment",
            "Employment",
            "state",
            Default::default(),
            "",
            "relation",
            &[],
            &[],
            None,
            None,
        )
        .await?;
        anyhow::ensure!(
            create_relation_type(
                &f.state.pool,
                f.kb,
                "bad_cross_base",
                "Bad",
                "state",
                RelationAxioms {
                    inverse_of: Some(other),
                    ..Default::default()
                },
                "",
                "relation",
                &[],
                &[],
                None,
                None
            )
            .await
            .is_err(),
            "cross-base input must be refused by the real write path"
        );
        let auth = utopia_store::tokens::authenticate(&f.state.pool, &f.token).await?;
        let jwt = crate::auth::issue_token(&f.state, auth.user_id)?;
        let app = crate::api::router(f.state.clone(), &Default::default());
        let names = crate::rdf::Names::new(f.kb, None).map_err(anyhow::Error::msg)?;
        let relation_iri = |key: &str| format!("<urn:utopia:kb:{}:relation:{key}>", f.kb);
        let inverse_term = "<http://www.w3.org/2002/07/owl#inverseOf>".to_string();
        let sub_term = "<http://www.w3.org/2000/01/rdf-schema#subPropertyOf>".to_string();
        let expected: std::collections::HashSet<_> = [
            (
                relation_iri("employs"),
                inverse_term.clone(),
                format!("<{IMPORTED}>"),
            ),
            (
                format!("<{IMPORTED}>"),
                inverse_term.clone(),
                relation_iri("employs"),
            ),
            (
                relation_iri("manages"),
                sub_term.clone(),
                format!("<{IMPORTED}>"),
            ),
            (
                relation_iri("directs"),
                sub_term.clone(),
                relation_iri("manages"),
            ),
            (
                relation_iri("leads"),
                sub_term.clone(),
                relation_iri("directs"),
            ),
        ]
        .into_iter()
        .collect();
        for renamed in [false, true] {
            if renamed {
                update_relation_type(
                    &f.state.pool,
                    f.kb,
                    declared[0].0,
                    "New label",
                    "state",
                    RelationAxioms {
                        sub_property_of: Some(root),
                        ..Default::default()
                    },
                    "",
                    None,
                    None,
                    None,
                    None,
                )
                .await?;
            }
            let snapshot_sql = "SELECT jsonb_build_array(
                (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM relation_types t WHERE kb_id=$1),
                (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM facts t WHERE kb_id=$1),
                (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM derived_facts t WHERE kb_id=$1),
                (SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM jobs t WHERE payload->>'kb_id'=$1::text))";
            let before: Value = sqlx::query_scalar(snapshot_sql)
                .bind(f.kb)
                .fetch_one(&f.state.pool)
                .await?;
            let mut exports = Vec::new();
            for (format, parser_format) in [
                ("turtle", oxrdfio::RdfFormat::Turtle),
                (
                    "jsonld",
                    oxrdfio::RdfFormat::JsonLd {
                        profile: oxrdfio::JsonLdProfileSet::empty(),
                    },
                ),
            ] {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .uri(format!("/api/v1/kbs/{}/export?format={format}", f.kb))
                            .header("authorization", format!("Bearer {jwt}"))
                            .body(Body::empty())?,
                    )
                    .await?;
                anyhow::ensure!(response.status() == StatusCode::OK, "export rejected");
                let bytes = to_bytes(response.into_body(), 1024 * 1024).await?;
                let quads = oxrdfio::RdfParser::from_format(parser_format)
                    .for_slice(&bytes)
                    .collect::<Result<std::collections::HashSet<_>, _>>()?;
                let links: std::collections::HashSet<_> = quads
                    .iter()
                    .filter(|q| {
                        [inverse_term.as_str(), sub_term.as_str()]
                            .contains(&q.predicate.to_string().as_str())
                    })
                    .map(|q| {
                        (
                            q.subject.to_string(),
                            q.predicate.to_string(),
                            q.object.to_string(),
                        )
                    })
                    .collect();
                anyhow::ensure!(
                    links == expected,
                    "declared property links missing or invented: {links:?}"
                );
                anyhow::ensure!(
                    quads
                        .iter()
                        .any(|q| q.subject == names.fact(f.corrected).into()),
                    "lost existing facts"
                );
                exports.push(quads);
            }
            anyhow::ensure!(exports[0] == exports[1], "formats disagree");
            let after: Value = sqlx::query_scalar(snapshot_sql)
                .bind(f.kb)
                .fetch_one(&f.state.pool)
                .await?;
            anyhow::ensure!(
                before == after,
                "export changed stored declarations/facts/jobs"
            );
        }
        Ok(())
    }
    let result = check(&f).await;
    let cleanup = f.clean().await;
    result.and(cleanup)
}

#[tokio::test]
async fn failed_reads_do_not_become_successful_empty_results() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    f.state.pool.close().await;
    let ctx = ToolCtx {
        state: &f.state,
        kb_id: f.kb,
        workspace_id: f.ws,
        mounted_sources: &[],
        can_write: false,
        actor: None,
        via_token: None,
        question: None,
    };
    for (name, args, text) in [
        ("list_rules", json!({}), "Could not read the rules."),
        (
            "rule_matches",
            json!({"rule_id":Uuid::now_v7()}),
            "Could not read what that rule marks.",
        ),
        (
            "get_document",
            json!({"document_id":f.document}),
            "Could not read the document.",
        ),
        (
            "find_entities",
            json!({"name":"Alice"}),
            "Could not look up entities.",
        ),
        (
            "search_chunks",
            json!({"query":"orchard"}),
            "Could not search the documents.",
        ),
        (
            "entity_facts",
            json!({"entity_id":f.subject}),
            "Could not read the entity facts.",
        ),
        (
            "entity_facts",
            json!({"entity_id":"Alice"}),
            "Could not look up entities.",
        ),
        (
            "neighbors",
            json!({"entity":"Alice"}),
            "Could not look up entities.",
        ),
        (
            "timeline",
            json!({"entity":"Alice"}),
            "Could not look up entities.",
        ),
        (
            "neighbors",
            json!({"entity":f.subject}),
            "Could not read the entity facts.",
        ),
        (
            "timeline",
            json!({"entity":f.subject}),
            "Could not read the entity facts.",
        ),
        (
            "paths_between",
            json!({"from":"Alice","to":f.object}),
            "Could not look up entities.",
        ),
        (
            "paths_between",
            json!({"from":f.subject,"to":"Acme"}),
            "Could not look up entities.",
        ),
        // Equal UUIDs return before reading the database; these must be different.
        (
            "paths_between",
            json!({"from":f.subject,"to":f.object}),
            "Could not search paths.",
        ),
        (
            "changes",
            json!({"since":"2026"}),
            "Could not read the graph changes.",
        ),
    ] {
        let called = tools::dispatch(&ctx, &mut ToolSink::default(), name, &args).await;
        // The step on the interface also fails, rather than being a "0" (#942)
        assert_eq!(called.step["status"], "failed", "{name}: {}", called.step);
        let result = tool_result(called);
        assert_eq!(result["isError"], true, "{name}: {result}");
        assert_eq!(result["content"][0]["text"], text, "{name}: {args}");
        assert!(result.get("structuredContent").is_none());
    }
    // Reconnect only for fixture cleanup.
    let mut f = f;
    f.state.pool = sqlx::PgPool::connect(&utopia_store::test_db::url().unwrap()).await?;
    f.clean().await
}

#[tokio::test]
async fn document_reads_continue_past_the_budget_in_chat_and_mcp() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let ctx = ToolCtx {
        state: &f.state,
        kb_id: f.kb,
        workspace_id: f.ws,
        mounted_sources: &[],
        can_write: false,
        actor: None,
        via_token: None,
        question: None,
    };
    let schema = super::super::chat::tools_schema(false, &[]);
    let listed = f
        .request(f.kb, "tools/list", json!({}))
        .await
        .map_err(|e| e.0)?
        .0;
    let document_tool = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "get_document")
        .unwrap();
    assert_eq!(
        document_tool["inputSchema"]["properties"]["offset"]["type"],
        "integer"
    );
    assert_eq!(
        document_tool["inputSchema"]["properties"]["offset"]["minimum"],
        0
    );
    assert_eq!(
        document_tool["inputSchema"]["required"],
        json!(["document_id"])
    );

    // One oversized table row, then a page boundary inside the next chunk.
    for (first_body, second_body) in [
        (
            format!("| Case | {} | CHECKSUM-TAIL |", "界🦀".repeat(16_000)),
            "LAST-SECTION",
        ),
        ("界".repeat(23_999), "🦀CHECKSUM-TAIL"),
    ] {
        sqlx::query(
            "UPDATE chunks SET text=CASE WHEN seq=0 THEN $2 ELSE $3 END WHERE document_id=$1",
        )
        .bind(f.document)
        .bind(format!(" \n{first_body}\n "))
        .bind(format!(" \n{second_body}\n "))
        .execute(&f.state.pool)
        .await?;
        let first_len = first_body.chars().count();
        for over_mcp in [false, true] {
            let mut sink = ToolSink::default();
            let mut args = json!({"document_id":f.document});
            for page in 0..2 {
                let read = if over_mcp {
                    f.call("get_document", args.clone()).await?
                } else {
                    let checked =
                        super::super::chat::check_call(&schema, "get_document", &args.to_string())
                            .map_err(|(message, _)| anyhow::anyhow!(message))?;
                    tool_result(tools::dispatch(&ctx, &mut sink, "get_document", &checked).await)
                };
                assert_eq!(read["isError"], false, "{read}");
                let text = read["content"][0]["text"].as_str().unwrap();
                if page == 0 {
                    assert!(!text.contains("CHECKSUM-TAIL"), "{text}");
                    assert!(text.contains(&format!(
                        "{} chars omitted",
                        first_len + second_body.chars().count() - 24_000
                    )));
                    let next_offset: usize = text
                        .rsplit_once("offset: ")
                        .unwrap()
                        .1
                        .split_whitespace()
                        .next()
                        .unwrap()
                        .parse()?;
                    assert_eq!(next_offset, 24_000);
                    args["offset"] = json!(next_offset);
                } else {
                    assert!(text.contains("CHECKSUM-TAIL"), "{text}");
                    assert!(!text.contains("truncated"), "{text}");
                    if first_len > 24_000 {
                        let tail: String = first_body.chars().skip(24_000).collect();
                        assert!(text.contains(&format!("section 1:\n{tail}")));
                        assert!(text.contains(second_body));
                    } else {
                        assert!(!text.contains("section 1:"));
                        assert!(text.contains("section 2:\nCHECKSUM-TAIL"));
                    }
                }
            }
            if !over_mcp {
                assert_eq!(sink.sources.len(), 2);
                assert_eq!(sink.source_ids[0], f.chunk.to_string());
            }
        }
    }
    f.clean().await
}

#[tokio::test]
async fn document_offsets_preserve_defaults_and_report_invalid_or_finished_reads(
) -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let default = f
        .call("get_document", json!({"document_id":f.document}))
        .await?;
    let zero = f
        .call("get_document", json!({"document_id":f.document,"offset":0}))
        .await?;
    assert_eq!(default, zero);
    for offset in [
        json!(-1),
        json!(1.5),
        json!("24000"),
        json!(true),
        Value::Null,
        json!([]),
        json!({}),
    ] {
        let read = f
            .call(
                "get_document",
                json!({"document_id":f.document,"offset":offset}),
            )
            .await?;
        assert_eq!(read["isError"], true, "{read}");
        assert!(read["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("non-negative integer"));
    }
    let step = step_of(
        &f,
        &[],
        "get_document",
        json!({"document_id":f.document,"offset":-1}),
    )
    .await;
    assert_eq!(step["status"], "invalid");
    assert_eq!(step["param"], "offset");
    let total: i64 = sqlx::query_scalar(
        "SELECT sum(char_length(trim(text)))::bigint FROM chunks WHERE document_id=$1",
    )
    .bind(f.document)
    .fetch_one(&f.state.pool)
    .await?;
    let total = u64::try_from(total)?;
    for offset in [total, total + 1, usize::MAX as u64] {
        let read = f
            .call(
                "get_document",
                json!({"document_id":f.document,"offset":offset}),
            )
            .await?;
        assert_eq!(read["isError"], false, "{read}");
        assert!(read["content"][0]["text"]
            .as_str()
            .unwrap()
            .ends_with(&format!("(no text remaining at offset {offset})")));
    }
    let boundary = f
        .call(
            "get_document",
            json!({"document_id":f.document,"offset":959}),
        )
        .await?;
    let text = boundary["content"][0]["text"].as_str().unwrap();
    assert!(!text.contains("section 1:"));
    assert!(text.contains("section 2:\nAlice works for Acme."));
    // An empty trailing chunk must not turn an exhausted read into an empty citation.
    sqlx::query("UPDATE chunks SET text=' \n ' WHERE document_id=$1 AND seq=1")
        .bind(f.document)
        .execute(&f.state.pool)
        .await?;
    let finished = f
        .call(
            "get_document",
            json!({"document_id":f.document,"offset":959}),
        )
        .await?;
    assert!(finished["content"][0]["text"]
        .as_str()
        .unwrap()
        .ends_with("(no text remaining at offset 959)"));
    f.clean().await
}

#[tokio::test]
async fn document_reads_preserve_text_empty_and_unavailable_results() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let read = f
        .call("get_document", json!({"document_id":f.document}))
        .await?;
    assert_eq!(read["isError"], false);
    let text = read["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("orchard.md"));
    assert!(text.contains("2 section(s)"));
    assert!(text.contains("Alice works for Acme."));
    assert!(read.get("structuredContent").is_none());

    let foreign = Uuid::now_v7();
    let empty = Uuid::now_v7();
    for (id, kb) in [(foreign, f.other_kb), (empty, f.kb)] {
        sqlx::query(
            "INSERT INTO documents(id,kb_id,filename,sha256) VALUES ($1,$2,'empty.md',repeat('1',64))",
        )
        .bind(id)
        .bind(kb)
        .execute(&f.state.pool)
        .await?;
    }
    let read = f.call("get_document", json!({"document_id":empty})).await?;
    assert_eq!(read["isError"], false);
    assert!(read["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("0 section(s):\n(no text)"));

    sqlx::query("UPDATE documents SET deleted_at=now() WHERE id=$1")
        .bind(f.document)
        .execute(&f.state.pool)
        .await?;
    // Missing, foreign and deleted IDs remain indistinguishable; a read failure
    // must not change that boundary or turn a genuinely empty document into an error.
    for id in [Uuid::now_v7(), foreign, f.document] {
        for offset in [0, 24_000] {
            let result = f
                .call("get_document", json!({"document_id":id,"offset":offset}))
                .await?;
            assert_eq!(result["isError"], false);
            assert_eq!(
                result["content"][0]["text"],
                "No document with that id in this knowledge base."
            );
            assert!(result.get("structuredContent").is_none());
        }
    }
    f.clean().await
}

#[tokio::test]
async fn failed_memory_writes_are_tool_errors() -> anyhow::Result<()> {
    let Some(mut f) = Fixture::new().await? else {
        return Ok(());
    };
    let denied = f
        .request(
            f.kb,
            "tools/call",
            json!({"name":"remember","arguments":{"text":"denied"}}),
        )
        .await
        .map_err(|e| e.0)?
        .0;
    assert_eq!(denied["error"]["code"], -32601);
    let auth = utopia_store::tokens::authenticate(&f.state.pool, &f.token).await?;
    sqlx::query("UPDATE kb_members SET role='editor' WHERE kb_id=$1 AND user_id=$2")
        .bind(f.kb)
        .bind(auth.user_id)
        .execute(&f.state.pool)
        .await?;
    f.token = utopia_store::tokens::issue(
        &f.state.pool,
        auth.user_id,
        "memory error test",
        "write",
        Some(&[f.kb]),
        None,
    )
    .await?
    .1;
    let success = f.call("remember", json!({"text":"recorded"})).await?;
    assert_eq!(success["isError"], false);
    assert!(success["content"][0]["text"]
        .as_str()
        .unwrap()
        .starts_with("Recorded the sentence"));
    sqlx::query("DELETE FROM jobs WHERE kind='memory_ingest' AND payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id=$1)")
        .bind(f.kb).execute(&f.state.pool).await?;
    // As in failed_reads_do_not_become_successful_empty_results, close only this
    // fixture's pool. append_episode fails before writing or enqueueing anything.
    f.state.pool.close().await;
    let ctx = ToolCtx {
        state: &f.state,
        kb_id: f.kb,
        workspace_id: f.ws,
        mounted_sources: &[],
        can_write: true,
        actor: Some(auth.user_id),
        via_token: None,
        question: None,
    };
    let failed = tool_result(
        tools::dispatch(
            &ctx,
            &mut ToolSink::default(),
            "remember",
            &json!({"text":"not recorded"}),
        )
        .await,
    );
    f.state.pool = sqlx::PgPool::connect(&utopia_store::test_db::url().unwrap()).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM chunks WHERE kb_id=$1 AND text LIKE '%not recorded%'",
    )
    .bind(f.kb)
    .fetch_one(&f.state.pool)
    .await?;
    assert_eq!(count, 0);
    f.clean().await?;
    assert!(failed["content"][0]["text"]
        .as_str()
        .unwrap()
        .starts_with("Failed to record:"));
    assert_eq!(failed["isError"], true, "{failed}");
    Ok(())
}

#[tokio::test]
async fn memory_text_empty_after_nul_removal_is_a_tool_error() -> anyhow::Result<()> {
    let Some(mut f) = Fixture::new().await? else {
        return Ok(());
    };
    let auth = utopia_store::tokens::authenticate(&f.state.pool, &f.token).await?;
    sqlx::query("UPDATE kb_members SET role='editor' WHERE kb_id=$1 AND user_id=$2")
        .bind(f.kb)
        .bind(auth.user_id)
        .execute(&f.state.pool)
        .await?;
    f.token = utopia_store::tokens::issue(
        &f.state.pool,
        auth.user_id,
        "empty memory test",
        "write",
        Some(&[f.kb]),
        None,
    )
    .await?
    .1;
    let result = f.call("remember", json!({"text":"\u{0} \u{0}"})).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM documents WHERE kb_id=$1 AND external_key='memory:log'",
    )
    .bind(f.kb)
    .fetch_one(&f.state.pool)
    .await?;
    assert_eq!(count, 0);
    f.clean().await?;
    assert_eq!(
        result["content"][0]["text"],
        "remember requires non-empty text."
    );
    assert_eq!(result["isError"], true);
    Ok(())
}

#[tokio::test]
async fn failed_document_chunks_do_not_become_a_successful_empty_document() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let schema = format!("mcp_chunks_failure_{}", Uuid::now_v7().simple());
    // Shadow chunks only for this connection: the document lookup succeeds but
    // its subsequent chunk query fails, without altering tables used by other tests.
    sqlx::raw_sql(&format!(
        "CREATE SCHEMA {schema}; CREATE VIEW {schema}.chunks AS SELECT NULL::uuid AS id;"
    ))
    .execute(&f.state.pool)
    .await?;
    let options: sqlx::postgres::PgConnectOptions =
        utopia_store::test_db::url().unwrap().parse()?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options.options([("search_path", format!("{schema},public"))]))
        .await?;
    assert!(utopia_store::documents::find_in_kb(&pool, f.kb, f.document)
        .await?
        .is_some());
    let mut state = f.state.clone();
    state.interactive_pool = pool.clone();
    let ctx = ToolCtx {
        state: &state,
        kb_id: f.kb,
        workspace_id: f.ws,
        mounted_sources: &[],
        can_write: false,
        actor: None,
        via_token: None,
        question: None,
    };
    let mut sink = ToolSink::default();
    let result = tool_result(
        tools::dispatch(
            &ctx,
            &mut sink,
            "get_document",
            &json!({"document_id":f.document}),
        )
        .await,
    );
    pool.close().await;
    sqlx::raw_sql(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&f.state.pool)
        .await?;
    f.clean().await?;
    assert_eq!(result["isError"], true);
    assert_eq!(result["content"][0]["text"], "Could not read the document.");
    assert!(result.get("structuredContent").is_none());
    assert!(sink.sources.is_empty());
    Ok(())
}

#[test]
fn text_only_results_do_not_acquire_a_structured_payload() {
    let result = tool_result(ToolResult::new("existing text".into(), json!({})));
    assert_eq!(
        result,
        json!({"content":[{"type":"text","text":"existing text"}],"isError":false})
    );
}

#[tokio::test]
async fn computed_rule_descriptions_keep_the_expression_tree_and_identity() -> anyhow::Result<()> {
    use utopia_store::business_rules::{self, ConditionInput};
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let ty: Uuid = sqlx::query_scalar("SELECT type_id FROM entities WHERE id=$1")
        .bind(f.subject)
        .fetch_one(&f.state.pool)
        .await?;
    let (revenue, cost, margin) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    for (id, key) in [(revenue, "revenue"), (cost, "cost"), (margin, "margin")] {
        sqlx::query("INSERT INTO relation_types(id,kb_id,key,label,kind,datatype) VALUES ($1,$2,$3,$3,'attribute','number')")
            .bind(id).bind(f.kb).bind(key).execute(&f.state.pool).await?;
    }
    let conditions = [ConditionInput {
        group: 2,
        side: "x".into(),
        predicate_id: revenue,
        op: "present".into(),
        operand: None,
    }];
    let sub = json!({"op":"sub","l":{"attr":revenue},"r":{"attr":cost}});
    for (name, expr, expected) in [
        ("difference", sub.clone(), "(revenue - cost)"),
        (
            "ratio",
            json!({"op":"div","l":sub,"r":{"attr":revenue}}),
            "((revenue - cost) / revenue)",
        ),
        (
            "nested",
            json!({"op":"sub","l":{"attr":revenue},"r":{"op":"sub","l":{"attr":cost},"r":{"const":2}}}),
            "(revenue - (cost - 2))",
        ),
        (
            "zero",
            json!({"op":"add","l":{"attr":revenue},"r":{"const":0}}),
            "(revenue + 0)",
        ),
        (
            "negative",
            json!({"op":"mul","l":{"attr":revenue},"r":{"const":"-2.5"}}),
            "(revenue * -2.5)",
        ),
    ] {
        business_rules::create(
            &f.state.pool,
            f.kb,
            name,
            "",
            ty,
            "computed",
            None,
            Some(margin),
            None,
            Some(expr),
            None,
            &conditions,
        )
        .await?;
        let before = business_rules::list(&f.state.pool, f.kb).await?;
        let derived_before: Value=sqlx::query_scalar("SELECT coalesce(jsonb_agg(to_jsonb(d) ORDER BY id),'[]') FROM derived_facts d WHERE kb_id=$1")
            .bind(f.kb).fetch_one(&f.state.pool).await?;
        let jobs_before: Value=sqlx::query_scalar("SELECT coalesce(jsonb_agg(to_jsonb(j) ORDER BY id),'[]') FROM jobs j WHERE payload->>'kb_id'=$1 OR payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id=$2)")
            .bind(f.kb.to_string()).bind(f.kb).fetch_one(&f.state.pool).await?;
        let result = f.call("list_rules", json!({})).await?;
        assert_eq!(result["isError"], false);
        let text = result["content"][0]["text"].as_str().unwrap();
        let line = text
            .lines()
            .find(|l| l.starts_with(&format!("{name} [")))
            .unwrap();
        assert!(line.contains(&format!("⇒ margin = {expected} ·")), "{line}");
        assert!(text.contains("⇒ weight = {\"unit\":\"kg\",\"value\":8}"));
        assert_eq!(business_rules::list(&f.state.pool, f.kb).await?, before);
        let derived_after: Value=sqlx::query_scalar("SELECT coalesce(jsonb_agg(to_jsonb(d) ORDER BY id),'[]') FROM derived_facts d WHERE kb_id=$1")
            .bind(f.kb).fetch_one(&f.state.pool).await?;
        assert_eq!(derived_before, derived_after);
        let jobs_after: Value=sqlx::query_scalar("SELECT coalesce(jsonb_agg(to_jsonb(j) ORDER BY id),'[]') FROM jobs j WHERE payload->>'kb_id'=$1 OR payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id=$2)")
            .bind(f.kb.to_string()).bind(f.kb).fetch_one(&f.state.pool).await?;
        assert_eq!(jobs_before, jobs_after);
    }
    business_rules::create(
        &f.state.pool,
        f.kb,
        "typing control",
        "",
        ty,
        "typing",
        Some(ty),
        None,
        None,
        None,
        None,
        &conditions,
    )
    .await?;
    sqlx::query("UPDATE relation_types SET label='收入' WHERE id=ANY($1)")
        .bind(vec![revenue, cost])
        .execute(&f.state.pool)
        .await?;
    let result = f.call("list_rules", json!({})).await?;
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("(收入 [revenue] - 收入 [cost])"), "{text}");
    assert!(text
        .lines()
        .find(|l| l.starts_with("typing control ["))
        .unwrap()
        .contains("⇒ Thing ·"));
    // Corrupt/stale stored references must not expose another base's label or
    // fabricate a formula. Creation itself continues to reject such inputs.
    let foreign = Uuid::now_v7();
    sqlx::query("INSERT INTO relation_types(id,kb_id,key,label,kind,datatype) VALUES ($1,$2,'hidden','Foreign secret','attribute','number')")
        .bind(foreign).bind(f.other_kb).execute(&f.state.pool).await?;
    for expr in [
        json!({"attr":foreign}),
        json!({"op":"unknown"}),
        json!({"const":null}),
    ] {
        sqlx::query(
            "UPDATE attribute_rules SET conclude_expr=$2 WHERE kb_id=$1 AND name='difference'",
        )
        .bind(f.kb)
        .bind(expr)
        .execute(&f.state.pool)
        .await?;
        let result = f.call("list_rules", json!({})).await?;
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            text.lines()
                .find(|l| l.starts_with("difference ["))
                .unwrap()
                .contains("margin = (expression unavailable)"),
            "{text}"
        );
        assert!(!text.contains("Foreign secret"));
    }
    f.clean().await
}

#[tokio::test]
async fn rule_reads_include_active_ontology_axioms_without_compiling_them() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result: anyhow::Result<()> = async {
        let (employs, connected, mentors, foreign) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        sqlx::raw_sql(&format!(
            "INSERT INTO relation_types(id,kb_id,key,label,is_transitive,is_symmetric,sub_property_of)
             VALUES ('{employs}','{kb}','employs','employs',false,false,NULL),
                    ('{connected}','{kb}','connected_to','connected to',true,true,NULL),
                    ('{mentors}','{kb}','mentors','mentors',false,false,'{connected}'),
                    ('{foreign}','{other_kb}','foreign_axiom','Other base',true,false,NULL);
             UPDATE relation_types SET inverse_of='{employs}'
              WHERE kb_id='{kb}' AND key='works_for';",
            kb = f.kb,
            other_kb = f.other_kb,
        ))
        .execute(&f.state.pool)
        .await?;
        let expected = [
            "inverse of works_for: X works_for Y ⇒ Y employs X",
            "inverse of employs: X employs Y ⇒ Y works_for X",
            "symmetric of connected_to: X connected_to Y ⇒ Y connected_to X",
            "transitive of connected_to: X connected_to Y AND Y connected_to Z ⇒ X connected_to Z",
            "sub_property of mentors: X mentors Y ⇒ X connected_to Y",
        ];
        let listed = f.call("list_rules", json!({})).await?;
        assert_eq!(listed["isError"], false);
        let text = listed["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("Weight rule"), "{text}");
        assert!(
            text.contains("Ontology axioms (from property declarations):"),
            "{text}"
        );
        for line in expected {
            assert!(text.contains(line), "{line} missing from {text}");
        }
        assert!(!text.contains("foreign_axiom"), "{text}");
        // The fixture keeps an old symmetric rule, but its declaration has been withdrawn, so the historical rule must not be listed as a current axiom
        assert!(!text.contains("symmetric of works_for"), "{text}");
        step_has(
            &step_of(&f, &[], "list_rules", json!({})).await,
            json!({"count":6}),
        )?;
        let compiled: i64 = sqlx::query_scalar("SELECT count(*) FROM rules WHERE kb_id=$1")
            .bind(f.kb)
            .fetch_one(&f.state.pool)
            .await?;
        assert_eq!(compiled, 1, "Reading must not compile the new axioms");

        sqlx::query("DELETE FROM attribute_rules WHERE kb_id=$1")
            .bind(f.kb)
            .execute(&f.state.pool)
            .await?;
        let listed = f.call("list_rules", json!({})).await?;
        let text = listed["content"][0]["text"].as_str().unwrap();
        for line in expected {
            assert!(text.contains(line), "{line} missing from {text}");
        }
        sqlx::query(
            "UPDATE relation_types SET is_transitive=false,is_symmetric=false,
                    inverse_of=NULL,sub_property_of=NULL WHERE kb_id=$1",
        )
        .bind(f.kb)
        .execute(&f.state.pool)
        .await?;
        let empty = f.call("list_rules", json!({})).await?;
        assert_eq!(
            empty["content"][0]["text"],
            "This base has no business rules or active ontology axioms."
        );
        Ok(())
    }
    .await;
    f.clean().await?;
    result
}

#[tokio::test]
async fn rule_reads_mark_axioms_as_inactive_when_derivation_is_off() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result: anyhow::Result<()> = async {
        sqlx::query("UPDATE knowledge_bases SET materialize_inferences=false WHERE id=$1")
            .bind(f.kb)
            .execute(&f.state.pool)
            .await?;
        sqlx::query(
            "UPDATE relation_types SET is_transitive=true WHERE kb_id=$1 AND key='works_for'",
        )
        .bind(f.kb)
        .execute(&f.state.pool)
        .await?;
        let listed = f.call("list_rules", json!({})).await?;
        assert_eq!(listed["isError"], false);
        let text = listed["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains(
                "Ontology axioms (derivation is off for this base; nothing is derived from these):"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "transitive of works_for: X works_for Y AND Y works_for Z ⇒ X works_for Z"
            ),
            "{text}"
        );
        Ok(())
    }
    .await;
    f.clean().await?;
    result
}

#[tokio::test]
async fn derived_axioms_name_the_source_property_even_after_retirement() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result: anyhow::Result<()> = async {
        sqlx::query("DELETE FROM attribute_rules WHERE kb_id=$1")
            .bind(f.kb)
            .execute(&f.state.pool)
            .await?;
        let employs = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO relation_types(id,kb_id,key,label) VALUES ($1,$2,'employs','employs')",
        )
        .bind(employs)
        .bind(f.kb)
        .execute(&f.state.pool)
        .await?;
        sqlx::query("UPDATE relation_types SET inverse_of=$2 WHERE kb_id=$1 AND key='works_for'")
            .bind(f.kb)
            .bind(employs)
            .execute(&f.state.pool)
            .await?;
        utopia_store::reasoning::materialize(&f.state.pool, f.kb).await?;
        let recorded: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT clock_timestamp()")
                .fetch_one(&f.state.pool)
                .await?;
        let current = f
            .call("entity_facts", json!({"entity_id":f.object}))
            .await?;
        sqlx::query("UPDATE relation_types SET inverse_of=NULL WHERE kb_id=$1")
            .bind(f.kb)
            .execute(&f.state.pool)
            .await?;
        utopia_store::reasoning::materialize(&f.state.pool, f.kb).await?;
        let historical = f
            .call(
                "entity_facts",
                json!({"entity_id":f.object,"as_of":recorded}),
            )
            .await?;
        for response in [current, historical] {
            assert_eq!(response["isError"], false, "{response}");
            let text = response["content"][0]["text"].as_str().unwrap();
            assert!(
                text.contains("Acme · employs · Alice [rule: inverse of works_for]"),
                "{text}"
            );
            assert!(response["structuredContent"]["derived_facts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["predicate"] == "employs" && d["rule_name"] == "inverse of works_for"));
        }
        Ok(())
    }
    .await;
    f.clean().await?;
    result
}

#[tokio::test]
async fn rule_reads_preserve_matches_and_empty_results() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let rule: Uuid = sqlx::query_scalar("SELECT id FROM attribute_rules WHERE kb_id=$1")
        .bind(f.kb)
        .fetch_one(&f.state.pool)
        .await?;
    let listed = f.call("list_rules", json!({})).await?;
    assert_eq!(listed["isError"], false);
    assert!(listed["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Weight rule"));
    let matched = f.call("rule_matches", json!({"rule_id":rule})).await?;
    assert_eq!(matched["isError"], false);
    assert!(matched["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Alice"));

    let absent = f
        .call("rule_matches", json!({"rule_id":Uuid::now_v7()}))
        .await?;
    assert_eq!(absent["isError"], false);
    assert_eq!(
        absent["content"][0]["text"],
        "That rule marks nothing right now."
    );
    sqlx::query("DELETE FROM attribute_rules WHERE kb_id=$1")
        .bind(f.kb)
        .execute(&f.state.pool)
        .await?;
    let empty = f.call("list_rules", json!({})).await?;
    assert_eq!(empty["isError"], false);
    assert_eq!(
        empty["content"][0]["text"],
        "This base has no business rules or active ontology axioms."
    );
    f.clean().await
}

#[tokio::test]
async fn rule_descriptions_preserve_condition_groups() -> anyhow::Result<()> {
    use utopia_store::business_rules::{self, ConditionInput};
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (ty, attr): (Uuid, Uuid) = sqlx::query_as(
        "SELECT subject_type_id, conclude_predicate_id FROM attribute_rules WHERE kb_id=$1",
    )
    .bind(f.kb)
    .fetch_one(&f.state.pool)
    .await?;
    for (name, groups, expected) in [
        (
            "single",
            [0, 0, 0],
            "weight gt 1 AND weight lt 9 AND weight gte 7",
        ),
        (
            "mixed",
            [0, 0, 1],
            "(weight gt 1 AND weight lt 9) OR weight gte 7",
        ),
        (
            "sparse",
            [2, 2, 9],
            "(weight gt 1 AND weight lt 9) OR weight gte 7",
        ),
        (
            "singletons",
            [2, 9, 12],
            "weight gt 1 OR weight lt 9 OR weight gte 7",
        ),
    ] {
        let cs: Vec<_> = groups
            .into_iter()
            .zip([("gt", 1), ("lt", 9), ("gte", 7)])
            .map(|(group, (op, n))| ConditionInput {
                group,
                side: "x".into(),
                predicate_id: attr,
                op: op.into(),
                operand: Some(json!(n)),
            })
            .collect();
        business_rules::create(
            &f.state.pool,
            f.kb,
            name,
            "",
            ty,
            "attribute",
            None,
            Some(attr),
            Some(json!({"value":8})),
            None,
            None,
            &cs,
        )
        .await?;
        let before = business_rules::list(&f.state.pool, f.kb).await?;
        let facts_before: Value = sqlx::query_scalar(
            "SELECT coalesce(jsonb_agg(to_jsonb(d) ORDER BY id),'[]') FROM derived_facts d WHERE kb_id=$1"
        ).bind(f.kb).fetch_one(&f.state.pool).await?;
        let response = f.call("list_rules", json!({})).await?;
        assert_eq!(response["isError"], false);
        let text = response["content"][0]["text"].as_str().unwrap();
        let line = text
            .lines()
            .find(|line| line.starts_with(&format!("{name} [")))
            .unwrap();
        assert!(line.contains(&format!("where {expected} ⇒")), "{line}");
        assert_eq!(business_rules::list(&f.state.pool, f.kb).await?, before);
        let facts_after: Value = sqlx::query_scalar(
            "SELECT coalesce(jsonb_agg(to_jsonb(d) ORDER BY id),'[]') FROM derived_facts d WHERE kb_id=$1"
        ).bind(f.kb).fetch_one(&f.state.pool).await?;
        assert_eq!(facts_after, facts_before);
    }
    f.clean().await
}

#[tokio::test]
async fn rule_matches_keep_materialized_intervals_and_count_rows() -> anyhow::Result<()> {
    use utopia_store::business_rules::{self, ConditionInput};
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let ty: Uuid = sqlx::query_scalar("SELECT type_id FROM entities WHERE id=$1")
        .bind(f.subject)
        .fetch_one(&f.state.pool)
        .await?;
    let (reading, result, is_a, marked) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    for (id, key, datatype, builtin) in [
        (reading, "reading", "number", false),
        (result, "result", "number", false),
        (is_a, "is_a", "text", true),
    ] {
        sqlx::query("INSERT INTO relation_types(id,kb_id,key,label,kind,datatype,builtin) VALUES ($1,$2,$3,$3,'attribute',$4,$5)")
            .bind(id).bind(f.kb).bind(key).bind(datatype).bind(builtin).execute(&f.state.pool).await?;
    }
    sqlx::query("INSERT INTO entity_types(id,kb_id,key,label) VALUES ($1,$2,'marked','Marked')")
        .bind(marked)
        .bind(f.kb)
        .execute(&f.state.pool)
        .await?;
    let conditions = [ConditionInput {
        group: 0,
        side: "x".into(),
        predicate_id: reading,
        op: "gt".into(),
        operand: Some(json!(0)),
    }];
    let typing = business_rules::create(
        &f.state.pool,
        f.kb,
        "historical typing",
        "",
        ty,
        "typing",
        Some(marked),
        None,
        None,
        None,
        None,
        &conditions,
    )
    .await?;
    let attribute = business_rules::create(
        &f.state.pool,
        f.kb,
        "historical attribute",
        "",
        ty,
        "attribute",
        None,
        Some(result),
        Some(json!(8)),
        None,
        None,
        &conditions,
    )
    .await?;
    // Source readings use deliberately disjoint, fixed historical intervals.
    // The derived rows and their precision are produced by the real materializer.
    for (from, to, fp, tp) in [
        (
            "2020-01-01T00:00:00Z",
            "2021-03-01T00:00:00Z",
            "year",
            "month",
        ),
        (
            "2023-06-01T00:00:00Z",
            "2024-07-15T00:00:00Z",
            "month",
            "day",
        ),
    ] {
        sqlx::query("INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_value,valid_from,valid_to,valid_from_precision,valid_to_precision) VALUES ($1,$2,$3,$4,'{\"value\":10}',$5,$6,$7,$8)")
            .bind(Uuid::now_v7()).bind(f.kb).bind(f.subject).bind(reading)
            .bind(from.parse::<chrono::DateTime<chrono::Utc>>()?).bind(to.parse::<chrono::DateTime<chrono::Utc>>()?)
            .bind(fp).bind(tp).execute(&f.state.pool).await?;
    }
    utopia_store::reasoning::materialize(&f.state.pool, f.kb).await?;
    let before: Value = sqlx::query_scalar("SELECT coalesce(jsonb_agg(to_jsonb(d) ORDER BY id),'[]') FROM derived_facts d WHERE kb_id=$1")
        .bind(f.kb).fetch_one(&f.state.pool).await?;
    let rules_before = business_rules::list(&f.state.pool, f.kb).await?;
    let jobs_before: Value=sqlx::query_scalar("SELECT coalesce(jsonb_agg(to_jsonb(j) ORDER BY id),'[]') FROM jobs j WHERE payload->>'kb_id'=$1 OR payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id=$2)")
        .bind(f.kb.to_string()).bind(f.kb).fetch_one(&f.state.pool).await?;
    for (rule, conclusion) in [(typing, "Marked"), (attribute, "8")] {
        let (rows, total) = business_rules::matches(&f.state.pool, f.kb, rule, 50, 0).await?;
        assert_eq!(total, 2, "real materialization must retain both intervals");
        assert!(rows.iter().all(|r| uuid(&r["entity_id"]) == f.subject));
        let response = f.call("rule_matches", json!({"rule_id":rule})).await?;
        assert_eq!(response["isError"], false);
        let text = response["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("validity: 2020 → 2021-03"), "{text}");
        assert!(text.contains("validity: 2023-06 → 2024-07-15"), "{text}");
        assert_eq!(
            text.matches(&format!("Alice ⇒ {conclusion} (because reading = 10)"))
                .count(),
            2,
            "{text}"
        );
        let page = f
            .call("rule_matches", json!({"rule_id":rule,"limit":1}))
            .await?;
        assert!(page["content"][0]["text"]
            .as_str()
            .unwrap()
            .ends_with("(showing 1 of 2 matches)"));
        let ctx = ToolCtx {
            state: &f.state,
            kb_id: f.kb,
            workspace_id: f.ws,
            mounted_sources: &[],
            can_write: false,
            actor: None,
            via_token: None,
            question: None,
        };
        let card = tools::rule_matches(&ctx, &json!({"rule_id":rule})).await;
        assert_eq!(card.step["detail"], "2 matches");
        assert_eq!(card.step["status"], "ok");
        assert_eq!(card.step["count"], 2);
    }
    let after: Value=sqlx::query_scalar("SELECT coalesce(jsonb_agg(to_jsonb(d) ORDER BY id),'[]') FROM derived_facts d WHERE kb_id=$1")
        .bind(f.kb).fetch_one(&f.state.pool).await?;
    assert_eq!(before, after);
    assert_eq!(
        rules_before,
        business_rules::list(&f.state.pool, f.kb).await?
    );
    let jobs_after: Value=sqlx::query_scalar("SELECT coalesce(jsonb_agg(to_jsonb(j) ORDER BY id),'[]') FROM jobs j WHERE payload->>'kb_id'=$1 OR payload->>'document_id' IN (SELECT id::text FROM documents WHERE kb_id=$2)")
        .bind(f.kb.to_string()).bind(f.kb).fetch_one(&f.state.pool).await?;
    assert_eq!(jobs_before, jobs_after);
    // Legacy/anchor-derived rows may have no stated precision or boundary.
    let row = uuid(
        &business_rules::matches(&f.state.pool, f.kb, typing, 50, 0)
            .await?
            .0[0]["derived_id"],
    );
    for (from, expected) in [
        (
            Some("2020-01-01T12:34:56.123456Z"),
            "2020-01-01T12:34:56.123456Z → unknown end",
        ),
        (None, "unknown start → unknown end"),
    ] {
        let from = from
            .map(str::parse::<chrono::DateTime<chrono::Utc>>)
            .transpose()?;
        sqlx::query("UPDATE derived_facts SET valid_from=$2,valid_to=NULL,valid_from_precision=NULL,valid_to_precision=NULL WHERE id=$1")
            .bind(row).bind(from).execute(&f.state.pool).await?;
        let response = f.call("rule_matches", json!({"rule_id":typing})).await?;
        let text = response["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(expected), "{text}");
        assert!(!text.contains("→ now"));
    }
    sqlx::query("UPDATE derived_facts SET invalidated_at=now() WHERE attribute_rule_id=$1 AND valid_from IS NULL")
        .bind(typing).execute(&f.state.pool).await?;
    let response = f.call("rule_matches", json!({"rule_id":typing})).await?;
    let text = response["content"][0]["text"].as_str().unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(text.contains("2023-06 → 2024-07-15"));
    assert_eq!(
        business_rules::matches(&f.state.pool, f.other_kb, typing, 50, 0)
            .await?
            .1,
        0
    );
    f.clean().await
}

// Reuse the authenticated ledger fixture so RDF exercises the same stored records
// as structured MCP reads, including evidence and retracted history.
#[tokio::test]
async fn rdf_export_preserves_unbound_literal_objects() -> anyhow::Result<()> {
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use oxrdf::{vocab::rdf, Literal, Term};
    use tower::ServiceExt;

    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    async fn check(f: &Fixture) -> anyhow::Result<()> {
        let value = json!({"value": "待复检"});
        let (statement, _) = utopia_store::graph::insert_open_statement(
            &f.state.pool,
            f.kb,
            f.subject,
            "状态",
            utopia_store::graph::FactObject::Value(&value),
            Some("2026-01-01T00:00:00Z".parse()?),
            0.9,
        )
        .await?;
        sqlx::query("UPDATE facts SET recorded_at='2026-02-01' WHERE id=$1")
            .bind(statement)
            .execute(&f.state.pool)
            .await?;
        sqlx::query(
            "INSERT INTO fact_evidence(fact_id,chunk_id,document_id,doc_version,quote)
                     VALUES ($1,$2,$3,1,'设备 A 待复检')",
        )
        .bind(statement)
        .bind(f.chunk)
        .bind(f.document)
        .execute(&f.state.pool)
        .await?;
        let auth = utopia_store::tokens::authenticate(&f.state.pool, &f.token).await?;
        let jwt = crate::auth::issue_token(&f.state, auth.user_id)?;
        let app = crate::api::router(f.state.clone(), &Default::default());
        let names = crate::rdf::Names::new(f.kb, None).map_err(anyhow::Error::msg)?;
        let stmt = names.fact(statement);
        let mut formats = Vec::new();
        for retracted in [false, true] {
            if retracted {
                sqlx::query("UPDATE facts SET invalidated_at='2026-03-01' WHERE id=$1")
                    .bind(statement)
                    .execute(&f.state.pool)
                    .await?;
            }
            // Snapshot every KB-scoped business table, including queues and adoption
            // records. Request audit is deliberately excluded from this read-only check.
            let tables: Vec<String> = sqlx::query_scalar(
                "SELECT table_name FROM information_schema.columns
                 WHERE table_schema='public' AND column_name='kb_id'
                   AND table_name <> 'audit_events' ORDER BY table_name",
            )
            .fetch_all(&f.state.pool)
            .await?;
            let snapshot = async {
                let mut rows = Vec::new();
                for table in &tables {
                    let sql = format!("SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), '[]'::jsonb) FROM \"{}\" t WHERE kb_id=$1", table.replace('"', "\"\""));
                    rows.push(
                        sqlx::query_scalar::<_, Value>(&sql)
                            .bind(f.kb)
                            .fetch_one(&f.state.pool)
                            .await?,
                    );
                }
                Ok::<_, anyhow::Error>(rows)
            };
            let before = snapshot.await?;
            let extra_sql = "SELECT jsonb_build_array(
                (SELECT COALESCE(jsonb_agg(to_jsonb(e) ORDER BY to_jsonb(e)::text), '[]')
                 FROM fact_evidence e JOIN facts f ON f.id=e.fact_id WHERE f.kb_id=$1),
                (SELECT COALESCE(jsonb_agg(to_jsonb(j) ORDER BY j.id), '[]') FROM jobs j
                 WHERE payload->>'kb_id'=$1::text OR payload->>'document_id' IN
                     (SELECT id::text FROM documents WHERE kb_id=$1)))";
            let extra_before: Value = sqlx::query_scalar(extra_sql)
                .bind(f.kb)
                .fetch_one(&f.state.pool)
                .await?;
            for format in ["turtle", "jsonld"] {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .uri(format!("/api/v1/kbs/{}/export?format={format}", f.kb))
                            .header("authorization", format!("Bearer {jwt}"))
                            .body(Body::empty())?,
                    )
                    .await?;
                anyhow::ensure!(response.status() == StatusCode::OK, "export rejected");
                let bytes = to_bytes(response.into_body(), 1024 * 1024).await?;
                let format = if format == "turtle" {
                    oxrdfio::RdfFormat::Turtle
                } else {
                    oxrdfio::RdfFormat::JsonLd {
                        profile: oxrdfio::JsonLdProfileSet::empty(),
                    }
                };
                let quads = oxrdfio::RdfParser::from_format(format)
                    .for_slice(&bytes)
                    .collect::<Result<std::collections::HashSet<_>, _>>()?;
                anyhow::ensure!(
                    quads.iter().any(|q| q.subject == stmt.clone().into()
                        && q.predicate == rdf::OBJECT
                        && q.object == Term::Literal(Literal::new_simple_literal("待复检"))),
                    "unbound statement lost its rdf:object in authenticated export"
                );
                anyhow::ensure!(
                    !quads
                        .iter()
                        .any(|q| q.subject == stmt.clone().into() && q.predicate == rdf::PREDICATE),
                    "invented a bound predicate"
                );
                anyhow::ensure!(
                    quads.iter().any(|q| q.subject == stmt.clone().into()
                        && q.predicate.as_str() == "http://www.w3.org/ns/prov#wasDerivedFrom"
                        && q.object == names.document(f.document).into()),
                    "lost evidence source"
                );
                formats.push(quads);
            }
            anyhow::ensure!(
                formats[formats.len() - 1] == formats[formats.len() - 2],
                "formats disagree"
            );
            let extra_after: Value = sqlx::query_scalar(extra_sql)
                .bind(f.kb)
                .fetch_one(&f.state.pool)
                .await?;
            anyhow::ensure!(
                extra_before == extra_after,
                "export changed evidence or jobs"
            );
            for (table, expected) in tables.iter().zip(before) {
                let sql = format!("SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), '[]'::jsonb) FROM \"{}\" t WHERE kb_id=$1", table.replace('"', "\"\""));
                let actual: Value = sqlx::query_scalar(&sql)
                    .bind(f.kb)
                    .fetch_one(&f.state.pool)
                    .await?;
                anyhow::ensure!(actual == expected, "export changed {table}");
            }
        }
        Ok(())
    }
    let result = check(&f).await;
    let cleanup = f.clean().await;
    result.and(cleanup)
}

/// A list cut at its limit says so in the text the model reads. `changes` lists the newest
/// 40 events, `find_entities` reads the first 8 names, `paths_between` keeps 10 paths; a
/// model shown a full list takes it for all there is. `structuredContent` keeps its own
/// `limit_reached`. Each full case is paired with one that fits and must stay quiet.
#[tokio::test]
async fn a_list_cut_at_its_limit_says_so() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    async fn entity(f: &Fixture, ty: Uuid, name: &str) -> anyhow::Result<Uuid> {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO entities(id,kb_id,type_id,canonical_name) VALUES ($1,$2,$3,$4)")
            .bind(id)
            .bind(f.kb)
            .bind(ty)
            .bind(name)
            .execute(&f.state.pool)
            .await?;
        Ok(id)
    }
    async fn link(
        f: &Fixture,
        rel: Uuid,
        from: Uuid,
        to: Uuid,
        recorded: &str,
    ) -> anyhow::Result<()> {
        let recorded: chrono::DateTime<chrono::Utc> = recorded.parse()?;
        sqlx::query(
            "INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_id,recorded_at)
             VALUES ($1,$2,$3,$4,$5,$6)",
        )
        .bind(Uuid::now_v7())
        .bind(f.kb)
        .bind(from)
        .bind(rel)
        .bind(to)
        .bind(recorded)
        .execute(&f.state.pool)
        .await?;
        Ok(())
    }
    fn text(result: &Value) -> &str {
        result["content"][0]["text"].as_str().unwrap_or_default()
    }
    async fn check(f: &Fixture) -> anyhow::Result<()> {
        let (ty, rel) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query("INSERT INTO entity_types(id,kb_id,key,label) VALUES ($1,$2,'probe','Probe')")
            .bind(ty)
            .bind(f.kb)
            .execute(&f.state.pool)
            .await?;
        sqlx::query(
            "INSERT INTO relation_types(id,kb_id,key,label,kind)
             VALUES ($1,$2,'links','links','relation')",
        )
        .bind(rel)
        .bind(f.kb)
        .execute(&f.state.pool)
        .await?;

        // changes: 41 events in January, 3 in March
        let (a, b) = (
            entity(f, ty, "Ledger A").await?,
            entity(f, ty, "Ledger B").await?,
        );
        for i in 0..41 {
            link(
                f,
                rel,
                a,
                b,
                &format!("2025-01-{:02}T08:00:00Z", 1 + i % 28),
            )
            .await?;
        }
        for day in 1..=3 {
            link(f, rel, a, b, &format!("2025-03-{day:02}T08:00:00Z")).await?;
        }
        let full = f
            .call("changes", json!({"since":"2025-01","until":"2025-01"}))
            .await?;
        anyhow::ensure!(
            text(&full).contains("Only the 40 most recent changes in this window are listed"),
            "a full window must say it was cut: {full}"
        );
        anyhow::ensure!(full["structuredContent"]["limit_reached"] == true, "{full}");
        anyhow::ensure!(
            full["structuredContent"]["changes"]
                .as_array()
                .map(Vec::len)
                == Some(40),
            "{full}"
        );
        let few = f
            .call("changes", json!({"since":"2025-03","until":"2025-03"}))
            .await?;
        anyhow::ensure!(!text(&few).contains("most recent changes"), "{few}");
        anyhow::ensure!(few["structuredContent"]["limit_reached"] == false, "{few}");
        // The step on the interface also says "40+": `more`, with the two ends of the window being the two days asked about (#942)
        step_has(
            &step_of(
                f,
                &[],
                "changes",
                json!({"since":"2025-01","until":"2025-01"}),
            )
            .await,
            json!({"status":"ok","count":40,"more":true,"since":"2025-01-01","until":"2025-01-31"}),
        )?;
        step_has(
            &step_of(
                f,
                &[],
                "changes",
                json!({"since":"2025-03","until":"2025-03"}),
            )
            .await,
            json!({"status":"ok","count":3,"more":null}),
        )?;

        // find_entities: ten widgets, three gadgets
        for i in 1..=10 {
            entity(f, ty, &format!("Widget {i}")).await?;
        }
        for i in 1..=3 {
            entity(f, ty, &format!("Gadget {i}")).await?;
        }
        let widgets = f.call("find_entities", json!({"name":"Widget"})).await?;
        anyhow::ensure!(
            text(&widgets).contains(
                "10 entities have a name containing \"Widget\"; only the first 8 were read"
            ),
            "a search that read only the first names must say so: {widgets}"
        );
        let gadgets = f.call("find_entities", json!({"name":"Gadget"})).await?;
        anyhow::ensure!(!text(&gadgets).contains("were read"), "{gadgets}");
        assert_eq!(widgets["structuredContent"]["matched_entities"], 10);
        assert_eq!(widgets["structuredContent"]["truncated"], true);
        assert_eq!(gadgets["structuredContent"]["matched_entities"], 3);
        assert_eq!(gadgets["structuredContent"]["truncated"], false);
        step_has(
            &step_of(f, &[], "find_entities", json!({"name":"Widget"})).await,
            json!({"status":"ok","count":8,"total":10}),
        )?;
        step_has(
            &step_of(f, &[], "find_entities", json!({"name":"Gadget"})).await,
            json!({"status":"ok","count":3,"total":null}),
        )?;

        // paths_between: eleven two-hop paths, then two
        let (start, end) = (
            entity(f, ty, "Path Start").await?,
            entity(f, ty, "Path End").await?,
        );
        for i in 1..=11 {
            let via = entity(f, ty, &format!("Via {i}")).await?;
            link(f, rel, start, via, "2025-06-01T08:00:00Z").await?;
            link(f, rel, via, end, "2025-06-01T08:00:00Z").await?;
        }
        let (near, far) = (
            entity(f, ty, "Short Start").await?,
            entity(f, ty, "Short End").await?,
        );
        for i in 1..=2 {
            let hop = entity(f, ty, &format!("Hop {i}")).await?;
            link(f, rel, near, hop, "2025-06-01T08:00:00Z").await?;
            link(f, rel, hop, far, "2025-06-01T08:00:00Z").await?;
        }
        let many = f
            .call("paths_between", json!({"from":start,"to":end}))
            .await?;
        anyhow::ensure!(
            text(&many).contains("Only the first 10 paths, shortest first, are listed"),
            "a capped path list must say so: {many}"
        );
        let two = f
            .call("paths_between", json!({"from":near,"to":far}))
            .await?;
        anyhow::ensure!(text(&two).starts_with("2 paths between"), "{two}");
        anyhow::ensure!(!text(&two).contains("are listed"), "{two}");
        step_has(
            &step_of(f, &[], "paths_between", json!({"from":start,"to":end})).await,
            json!({"status":"ok","count":10,"more":true,"hops":2}),
        )?;
        step_has(
            &step_of(f, &[], "paths_between", json!({"from":near,"to":far})).await,
            json!({"status":"ok","count":2,"more":null,"hops":2}),
        )?;
        Ok(())
    }
    let result = check(&f).await;
    let cleanup = f.clean().await;
    result.and(cleanup)
}

/// Each step hands the UI fields, not just one English sentence (#942): the UI speaks in the reader's language,
/// and `detail` is kept for stored old messages and for readers who do not localize, and is not changed by a single character
#[tokio::test]
async fn each_step_carries_the_fields_the_interface_words() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    async fn check(f: &Fixture) -> anyhow::Result<()> {
        let search = step_of(f, &[], "search_chunks", json!({"query":"orchard"})).await;
        step_has(
            &search,
            json!({"kind":"search","label":"orchard","status":"ok"}),
        )?;
        anyhow::ensure!(
            search["detail"] == format!("{} sources", search["count"]),
            "{search}"
        );

        step_has(
            &step_of(f, &[], "get_document", json!({"document_id":f.document})).await,
            json!({"kind":"document","label":"orchard.md","detail":"2 sections",
                "status":"ok","count":2}),
        )?;
        step_has(
            &step_of(f, &[], "get_document", json!({"document_id":"orchard.md"})).await,
            json!({"detail":"invalid id","status":"invalid","param":"document_id",
                "missing":null}),
        )?;
        step_has(
            &step_of(
                f,
                &[],
                "get_document",
                json!({"document_id":Uuid::now_v7()}),
            )
            .await,
            json!({"detail":"not found","status":"not_found"}),
        )?;

        let docs = step_of(f, &[], "search_docs", json!({"query":"entity"})).await;
        step_has(&docs, json!({"kind":"docs","status":"ok"}))?;
        anyhow::ensure!(
            docs["detail"] == format!("{} sections", docs["count"]),
            "{docs}"
        );

        step_has(
            &step_of(f, &[], "find_entities", json!({"name":"Alice"})).await,
            json!({"kind":"entity","label":"Alice","detail":"1 matches","status":"ok",
                "count":1,"total":null}),
        )?;

        // One for world time, one for recorded time: if only before is given, write only before, which is the moment the person asked
        let facts = step_of(
            f,
            &[],
            "entity_facts",
            json!({"entity_id":f.subject,"at":"2026-02-15","before":CORRECTION}),
        )
        .await;
        step_has(
            &facts,
            json!({"kind":"facts","label":"Alice","status":"ok",
                "valid_at":"2026-02-15T00:00:00Z","before":CORRECTION,"as_of":null,
                "at":null}),
        )?;
        anyhow::ensure!(
            facts["detail"]
                .as_str()
                .is_some_and(|d| d.starts_with(&format!("{} facts at ", facts["count"]))),
            "{facts}"
        );
        step_has(
            &step_of(
                f,
                &[],
                "entity_facts",
                json!({"entity_id":f.subject,"as_of":CORRECTION}),
            )
            .await,
            json!({"status":"ok","as_of":CORRECTION,"before":null,"valid_at":null}),
        )?;
        step_has(
            &step_of(f, &[], "entity_facts", json!({"entity_id":"Nobody"})).await,
            json!({"kind":"facts","status":"not_found"}),
        )?;

        for kind in ["neighbors", "timeline"] {
            let step = step_of(f, &[], kind, json!({"entity":f.subject})).await;
            step_has(&step, json!({"kind":kind,"label":"Alice","status":"ok"}))?;
            let word = if kind == "neighbors" {
                "linked"
            } else {
                "dated"
            };
            anyhow::ensure!(
                step["detail"] == format!("{} of {} {word}", step["count"], step["total"]),
                "{step}"
            );
            step_has(
                &step_of(f, &[], kind, json!({"entity":"Nobody"})).await,
                json!({"kind":kind,"status":"not_found"}),
            )?;
        }

        // Each direction counts as one (see opposite_directions_reach_authenticated_path_output):
        // the count is not hard-coded, and matches the English sentence that was stored
        let path = step_of(
            f,
            &[],
            "paths_between",
            json!({"from":f.subject,"to":f.object}),
        )
        .await;
        step_has(
            &path,
            json!({"kind":"path","status":"ok","hops":1,"more":null}),
        )?;
        anyhow::ensure!(
            path["detail"]
                .as_str()
                .is_some_and(|d| d.starts_with(&format!("{} path", path["count"]))),
            "{path}"
        );
        step_has(
            &step_of(
                f,
                &[],
                "paths_between",
                json!({"from":f.subject,"to":Uuid::now_v7()}),
            )
            .await,
            json!({"kind":"path","status":"not_found"}),
        )?;

        // The two ends of the window are the two days asked about; without until it is not written: the "now" in the label is English
        let window = step_of(
            f,
            &[],
            "changes",
            json!({"since":"2026-03-01","until":"2026-03-31"}),
        )
        .await;
        step_has(
            &window,
            json!({"kind":"changes","label":"2026-03-01 → 2026-03-31","status":"ok",
                "since":"2026-03-01","until":"2026-03-31","more":null}),
        )?;
        anyhow::ensure!(
            window["detail"] == format!("{} changes", window["count"]),
            "{window}"
        );
        step_has(
            &step_of(f, &[], "changes", json!({"since":"2026-03"})).await,
            json!({"label":"2026-03-01 → now","since":"2026-03-01","until":null}),
        )?;
        step_has(
            &step_of(f, &[], "changes", json!({"since":"sometime"})).await,
            json!({"status":"invalid","param":"since"}),
        )?;

        let rules = step_of(f, &[], "list_rules", json!({})).await;
        step_has(
            &rules,
            json!({"kind":"tool","label":"list_rules","status":"ok"}),
        )?;
        anyhow::ensure!(rules["count"].is_u64(), "{rules}");
        step_has(
            &step_of(f, &[], "rule_matches", json!({"rule_id":"weight"})).await,
            json!({"label":"rule_matches","status":"invalid","param":"rule_id"}),
        )?;
        step_has(
            &step_of(f, &[], "rule_matches", json!({"rule_id":Uuid::now_v7()})).await,
            json!({"label":"rule_matches","status":"ok","count":0}),
        )?;
        step_has(
            &step_of(f, &[], "no_such_tool", json!({})).await,
            json!({"kind":"tool","label":"no_such_tool","status":"not_found"}),
        )?;

        // A sentence that is only NUL: nothing is written, and this step says the missing piece is text
        let writer = ToolCtx {
            state: &f.state,
            kb_id: f.kb,
            workspace_id: f.ws,
            mounted_sources: &[],
            can_write: true,
            actor: None,
            via_token: None,
            question: None,
        };
        let empty = tools::dispatch(
            &writer,
            &mut ToolSink::default(),
            "remember",
            &json!({"text":"\u{0}"}),
        )
        .await;
        step_has(
            &empty.step,
            json!({"label":"remember","status":"invalid","param":"text","missing":true}),
        )
    }
    let result = check(&f).await;
    let cleanup = f.clean().await;
    result.and(cleanup)
}

/// The data-question step carries the SQL it ran, the rows it read, and whether it succeeded (#936): the UI can expand that SQL,
/// and a failed query is a failed step, no longer looking like "rows found"
#[tokio::test]
async fn a_query_step_carries_its_sql_rows_and_failure() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    // Data source points at the test database itself: run a SELECT in a read-only session, and change nothing
    let user: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE org_id=$1")
        .bind(f.org)
        .fetch_one(&f.state.pool)
        .await?;
    let name = format!("steps-{}", Uuid::now_v7().simple());
    let id = utopia_store::datasources::create(
        &f.state.pool,
        &name,
        "postgres",
        &utopia_store::test_db::url().unwrap(),
        user,
    )
    .await?;
    let sources = [utopia_core::models::DataSourceView {
        id,
        name: name.clone(),
        engine: "postgres".into(),
        summary: String::new(),
        created_at: chrono::Utc::now(),
        last_test_at: None,
        last_test_ok: None,
    }];
    let check = async {
        step_has(
            &step_of(
                &f,
                &sources,
                "query_data",
                json!({"data_source":name,"sql":"SELECT 1 AS x","purpose":"a probe"}),
            )
            .await,
            json!({"kind":"query","label":name,"detail":"a probe","status":"ok",
                "count":1,"more":null,"sql":"SELECT 1 AS x"}),
        )?;
        step_has(
            &step_of(
                &f,
                &sources,
                "query_data",
                json!({"data_source":name,"sql":"SELECT x FROM no_such_table_for_steps"}),
            )
            .await,
            json!({"status":"failed","count":null,
                "sql":"SELECT x FROM no_such_table_for_steps"}),
        )?;
        step_has(
            &step_of(
                &f,
                &sources,
                "query_data",
                json!({"data_source":"elsewhere","sql":"SELECT 1"}),
            )
            .await,
            json!({"label":"elsewhere","status":"not_found","sql":"SELECT 1"}),
        )
    };
    let result = check.await;
    let removed = utopia_store::datasources::delete(&f.state.pool, id).await;
    let cleanup = f.clean().await;
    result.and(removed.map_err(Into::into)).and(cleanup)
}
