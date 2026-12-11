//! The neighbours read (RC-043) answers what the entity detail lists for one predicate and one direction.
//! Skipped when `UTOPIA_DATABASE_URL` is not set.
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;

const INTERACTIVE_CONNECTIONS: u32 = 4;

/// A source file with the facts a mirrored repository gives it, and the facts the detail hides or names differently.
struct Fixture {
    pool: sqlx::PgPool,
    interactive: sqlx::PgPool,
    app: axum::Router,
    org: Uuid,
    viewer: Uuid,
    kb: Uuid,
    /// A viewer's session
    session: String,
    file: Uuid,
    /// Defined by one live fact, and covered by two tests
    live: Uuid,
    /// Defined by two live facts, and covered by one test
    twice: Uuid,
    /// Defined by an invalidated fact only
    gone: Uuid,
    /// Defined by a fact whose validity ended in 2020
    ended: Uuid,
    /// Defined by a fact without a predicate, whose evidence words it `defines`
    said: Uuid,
    /// Its `defines` statement is represented by a typed `imports` row
    bound: Uuid,
    /// The object of a built-in name fact that kept its object entity
    named: Uuid,
    tests: [Uuid; 2],
    /// An entity without facts
    alone: Uuid,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> anyhow::Result<Option<Self>> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let pool = sqlx::PgPool::connect(&url).await?;
        utopia_store::db::migrate(&pool).await?;
        let [org, ws, viewer, kb, source, doc, chunk] = std::array::from_fn(|_| Uuid::now_v7());
        let [defines, covers, imports, known_as] = std::array::from_fn(|_| Uuid::now_v7());
        let [file, live, twice, gone, ended, said, bound, named, t1, t2, alone] =
            std::array::from_fn(|_| Uuid::now_v7());
        let [statement_said, statement_bound, typed_bound] =
            std::array::from_fn(|_| Uuid::now_v7());
        // Only locally generated UUIDs are interpolated into fixture SQL.
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','neighbours');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','neighbours');
             INSERT INTO users(id,org_id,email,display_name,password_hash)
                  VALUES ('{viewer}','{org}','{viewer}@neighbours.test','Viewer','unused');
             INSERT INTO memberships(user_id,workspace_id,role) VALUES ('{viewer}','{ws}','viewer');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','mirror');
             INSERT INTO kb_members(kb_id,user_id,role) VALUES ('{kb}','{viewer}','viewer');
             INSERT INTO relation_types(id,kb_id,key,label,builtin) VALUES
                 ('{defines}','{kb}','defines','Defines',false),
                 ('{covers}','{kb}','covers','Covers',false),
                 ('{imports}','{kb}','imports','Imports',false),
                 ('{known_as}','{kb}','known_as','Known as',true);
             INSERT INTO entities(id,kb_id,canonical_name) VALUES
                 ('{file}','{kb}','src/cart.ts'), ('{live}','{kb}','addItem'), ('{twice}','{kb}','total'),
                 ('{gone}','{kb}','removed'), ('{ended}','{kb}','legacyTotal'), ('{said}','{kb}','helper'),
                 ('{bound}','{kb}','lodash'), ('{named}','{kb}','cart'), ('{t1}','{kb}','adds an item'),
                 ('{t2}','{kb}','adds two items'), ('{alone}','{kb}','README.md');
             INSERT INTO sources(id,kb_id,name) VALUES ('{source}','{kb}','repo');
             INSERT INTO documents(id,kb_id,source_id,filename,sha256,status)
                  VALUES ('{doc}','{kb}','{source}','cart.json','neighbours','ready');
             INSERT INTO chunks(id,kb_id,document_id,seq,text) VALUES ('{chunk}','{kb}','{doc}',0,'cart');
             INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_id) VALUES
                 (gen_random_uuid(),'{kb}','{file}','{defines}','{live}'),
                 (gen_random_uuid(),'{kb}','{file}','{defines}','{twice}'),
                 (gen_random_uuid(),'{kb}','{file}','{defines}','{twice}'),
                 (gen_random_uuid(),'{kb}','{file}','{defines}','{file}'),
                 (gen_random_uuid(),'{kb}','{file}','{imports}','{live}'),
                 ('{typed_bound}','{kb}','{file}','{imports}','{bound}'),
                 (gen_random_uuid(),'{kb}','{t1}','{covers}','{live}'),
                 (gen_random_uuid(),'{kb}','{t2}','{covers}','{live}'),
                 (gen_random_uuid(),'{kb}','{t1}','{covers}','{twice}');
             INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_id,invalidated_at)
                  VALUES (gen_random_uuid(),'{kb}','{file}','{defines}','{gone}',now());
             INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_id,valid_to,valid_to_precision)
                  VALUES (gen_random_uuid(),'{kb}','{file}','{defines}','{ended}','2020-01-01','day');
             INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_value) VALUES
                 (gen_random_uuid(),'{kb}','{file}','{defines}','{{\"value\":\"12 lines\"}}'),
                 (gen_random_uuid(),'{kb}','{file}','{known_as}','{{\"value\":\"cart\"}}');
             INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_id,object_value) VALUES
                 (gen_random_uuid(),'{kb}','{file}','{known_as}','{named}','{{\"value\":\"the cart\"}}');
             INSERT INTO facts(id,kb_id,subject_id,layer,phrase,object_id) VALUES
                 ('{statement_said}','{kb}','{file}','open','defines','{said}'),
                 ('{statement_bound}','{kb}','{file}','open','defines','{bound}');
             INSERT INTO fact_evidence(fact_id,chunk_id,document_id,proposed_predicate) VALUES
                 ('{statement_said}','{chunk}','{doc}','defines'),
                 ('{statement_bound}','{chunk}','{doc}','defines');
             INSERT INTO typed_fact_sources(fact_id,statement_id) VALUES ('{typed_bound}','{statement_bound}');"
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
        let interactive = PgPoolOptions::new()
            .max_connections(INTERACTIVE_CONNECTIONS)
            .acquire_timeout(Duration::from_millis(400))
            .connect(&url)
            .await?;
        let state = crate::state::AppState::new(pool.clone(), &cfg, search, "test-only".into())
            .with_interactive_pool(interactive.clone());
        let session = crate::auth::issue_token(&state, viewer)?;
        let app = crate::api::router(state, &cfg);
        Ok(Some(Self {
            pool,
            interactive,
            app,
            org,
            viewer,
            kb,
            session,
            file,
            live,
            twice,
            gone,
            ended,
            said,
            bound,
            named,
            tests: [t1, t2],
            alone,
            _dir: dir,
        }))
    }

    async fn request(&self, request: Request<Body>) -> anyhow::Result<(StatusCode, Value)> {
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }

    async fn ask(&self, kb: Uuid, token: &str, body: Value) -> anyhow::Result<(StatusCode, Value)> {
        let request = Request::post(format!("/api/v1/kbs/{kb}/entities/neighbours"))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::from(body.to_string()))?;
        self.request(request).await
    }

    /// The answered `(other id, other name)` of each asked entity, or the refusal
    async fn neighbours(
        &self,
        entity_ids: &[Uuid],
        predicate: &str,
        direction: &str,
    ) -> anyhow::Result<Vec<(Uuid, BTreeSet<(String, String)>)>> {
        let body =
            json!({ "entity_ids": entity_ids, "predicate": predicate, "direction": direction });
        let (status, body) = self.ask(self.kb, &self.session, body).await?;
        anyhow::ensure!(status == StatusCode::OK, "{status}: {body}");
        let rows = body["neighbours"].as_array().cloned().unwrap_or_default();
        let listed = |asked: &Uuid| {
            rows.iter()
                .filter(|row| row["entity_id"] == json!(asked))
                .map(|row| (text(&row["id"]), text(&row["name"])))
                .collect::<Vec<_>>()
        };
        let distinct: BTreeSet<&Uuid> = entity_ids.iter().collect();
        let total: usize = distinct.into_iter().map(|id| listed(id).len()).sum();
        anyhow::ensure!(total == rows.len(), "a row for an entity not asked: {body}");
        entity_ids
            .iter()
            .map(|asked| {
                let pairs = listed(asked);
                let distinct: BTreeSet<_> = pairs.iter().cloned().collect();
                anyhow::ensure!(distinct.len() == pairs.len(), "a pair twice: {body}");
                Ok((*asked, distinct))
            })
            .collect()
    }

    /// What the entity detail lists for this predicate and direction: the other entity of each such fact
    async fn detail_lists(
        &self,
        entity: Uuid,
        predicate: &str,
        direction: &str,
    ) -> anyhow::Result<BTreeSet<(String, String)>> {
        let request = Request::get(format!("/api/v1/kbs/{}/entities/{entity}", self.kb))
            .header("Authorization", format!("Bearer {}", self.session))
            .body(Body::empty())?;
        let (status, body) = self.request(request).await?;
        anyhow::ensure!(status == StatusCode::OK, "detail {status}: {body}");
        Ok(body["facts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|fact| fact["predicate_key"] == predicate && fact["direction"] == direction)
            .filter(|fact| !fact["other_id"].is_null())
            .map(|fact| (text(&fact["other_id"]), text(&fact["other_name"])))
            .collect())
    }

    async fn cleanup(self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM organizations WHERE id = $1")
            .bind(self.org)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn pairs(listed: &[(Uuid, &str)]) -> BTreeSet<(String, String)> {
    listed
        .iter()
        .map(|(id, name)| (id.to_string(), name.to_string()))
        .collect()
}

/// For every asked entity, predicate and direction the batch answers the pairs the detail lists, each once. That leaves out an
/// invalidated fact, a value, a name fact (also one with an object entity) and a statement a typed row stands for; it
/// keeps an ended fact and a fact named by its evidence's wording, and counts a fact from an entity to itself as `out` only.
#[tokio::test]
async fn neighbours_are_the_other_entities_the_detail_lists() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let asked = [
            f.file,
            f.live,
            f.twice,
            f.gone,
            f.said,
            f.bound,
            f.named,
            f.tests[0],
            f.alone,
        ];
        for predicate in ["defines", "covers", "imports", "known_as"] {
            for direction in ["out", "in"] {
                for (entity, answered) in f.neighbours(&asked, predicate, direction).await? {
                    let listed = f.detail_lists(entity, predicate, direction).await?;
                    anyhow::ensure!(
                        answered == listed,
                        "{predicate} {direction} of {entity}: {answered:?}, the detail lists {listed:?}"
                    );
                }
            }
        }

        let defined = f.neighbours(&[f.file], "defines", "out").await?;
        let expected = pairs(&[
            (f.live, "addItem"),
            (f.twice, "total"),
            (f.ended, "legacyTotal"),
            (f.said, "helper"),
            (f.file, "src/cart.ts"),
        ]);
        anyhow::ensure!(defined == [(f.file, expected)], "{defined:?}");
        let covering = f.neighbours(&[f.live, f.twice], "covers", "in").await?;
        let expected = [
            (
                f.live,
                pairs(&[(f.tests[0], "adds an item"), (f.tests[1], "adds two items")]),
            ),
            (f.twice, pairs(&[(f.tests[0], "adds an item")])),
        ];
        anyhow::ensure!(covering == expected, "{covering:?}");
        // A name fact that kept an object entity is hidden by the detail in both directions, and so here
        for (entity, direction) in [(f.file, "out"), (f.named, "in")] {
            let answered = f.neighbours(&[entity], "known_as", direction).await?;
            let listed = f.detail_lists(entity, "known_as", direction).await?;
            anyhow::ensure!(
                answered == [(entity, BTreeSet::new())] && listed.is_empty(),
                "known_as {direction}: {answered:?}, the detail lists {listed:?}"
            );
        }
        let defining = f.neighbours(&[f.file, f.gone], "defines", "in").await?;
        anyhow::ensure!(
            defining.iter().all(|(_, listed)| listed.is_empty()),
            "{defining:?}"
        );
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

/// An id the base does not hold has no rows and is no 404, an id asked twice is answered once, and an empty list
/// answers an empty list
#[tokio::test]
async fn an_unknown_id_has_no_rows_and_a_repeated_id_is_answered_once() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let unknown = Uuid::now_v7();
        let answered = f
            .neighbours(&[unknown, f.twice, f.twice], "covers", "in")
            .await?;
        let covering = pairs(&[(f.tests[0], "adds an item")]);
        let expected = [
            (unknown, BTreeSet::new()),
            (f.twice, covering.clone()),
            (f.twice, covering),
        ];
        anyhow::ensure!(answered == expected, "{answered:?}");
        let body =
            json!({ "entity_ids": [f.twice, f.twice], "predicate": "covers", "direction": "in" });
        let (status, raw) = f.ask(f.kb, &f.session, body).await?;
        let expected_raw = json!({ "neighbours": [{
            "entity_id": f.twice,
            "id": f.tests[0],
            "name": "adds an item",
        }] });
        anyhow::ensure!(
            (status, &raw) == (StatusCode::OK, &expected_raw),
            "the repeated id is answered once in the body: {status} {raw}"
        );
        let body = json!({ "entity_ids": [], "predicate": "covers", "direction": "in" });
        let answered = f.ask(f.kb, &f.session, body).await?;
        anyhow::ensure!(
            answered == (StatusCode::OK, json!({ "neighbours": [] })),
            "{answered:?}"
        );
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

/// 200 ids are read; 201 are refused with 400 and `too_many_entity_ids`
#[tokio::test]
async fn more_than_200_entity_ids_are_refused_with_400() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let mut ids: Vec<Uuid> = (0..199).map(|_| Uuid::now_v7()).collect();
        ids.push(f.live);
        let body =
            |ids: &[Uuid]| json!({ "entity_ids": ids, "predicate": "covers", "direction": "in" });
        let (status, answer) = f.ask(f.kb, &f.session, body(&ids)).await?;
        anyhow::ensure!(status == StatusCode::OK, "{status}: {answer}");
        anyhow::ensure!(
            answer["neighbours"].as_array().map(Vec::len) == Some(2),
            "{answer}"
        );
        ids.push(Uuid::now_v7());
        let (status, answer) = f.ask(f.kb, &f.session, body(&ids)).await?;
        anyhow::ensure!(status == StatusCode::BAD_REQUEST, "{status}: {answer}");
        anyhow::ensure!(answer["code"] == "too_many_entity_ids", "{answer}");
        anyhow::ensure!(
            answer["error"].as_str().unwrap_or_default().contains("200"),
            "the refusal names the limit: {answer}"
        );
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

/// An id asked twice counts twice towards the 200: 100 ids each asked twice are read, 101 each asked twice are refused
#[tokio::test]
async fn an_id_asked_twice_counts_twice_towards_the_limit() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let twice = |distinct: usize| {
            let mut ids: Vec<Uuid> = (1..distinct).map(|_| Uuid::now_v7()).collect();
            ids.push(f.live);
            let ids = [ids.clone(), ids].concat();
            json!({ "entity_ids": ids, "predicate": "covers", "direction": "in" })
        };
        let (status, answer) = f.ask(f.kb, &f.session, twice(100)).await?;
        anyhow::ensure!(status == StatusCode::OK, "{status}: {answer}");
        anyhow::ensure!(
            answer["neighbours"].as_array().map(Vec::len) == Some(2),
            "{answer}"
        );
        let (status, answer) = f.ask(f.kb, &f.session, twice(101)).await?;
        anyhow::ensure!(status == StatusCode::BAD_REQUEST, "{status}: {answer}");
        anyhow::ensure!(answer["code"] == "too_many_entity_ids", "{answer}");
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

/// No predicate holds a NUL character, so one that does answers no rows, not an error
#[tokio::test]
async fn a_predicate_with_a_nul_character_answers_no_rows() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let body = json!({ "entity_ids": [f.live], "predicate": "cov\0ers", "direction": "in" });
        let answered = f.ask(f.kb, &f.session, body).await?;
        anyhow::ensure!(
            answered == (StatusCode::OK, json!({ "neighbours": [] })),
            "{answered:?}"
        );
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

/// A direction other than `in` or `out` is refused before anything is read
#[tokio::test]
async fn a_direction_other_than_in_or_out_is_refused_with_422() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let body =
            json!({ "entity_ids": [f.live], "predicate": "covers", "direction": "sideways" });
        let (status, _) = f.ask(f.kb, &f.session, body).await?;
        anyhow::ensure!(status == StatusCode::UNPROCESSABLE_ENTITY, "{status}");
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

/// A read token for this base reads it; a token for another base gets 404 and no rows, as on the detail; without a
/// credential it is 401
#[tokio::test]
async fn neighbours_are_refused_to_a_reader_without_access() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let body = json!({ "entity_ids": [f.live], "predicate": "covers", "direction": "in" });
        let token = |kb: Uuid| {
            let (pool, viewer) = (f.pool.clone(), f.viewer);
            async move {
                utopia_store::tokens::issue(&pool, viewer, "ci", "read", Some(&[kb]), None).await
            }
        };
        let (_, here) = token(f.kb).await?;
        let (status, answer) = f.ask(f.kb, &here, body.clone()).await?;
        anyhow::ensure!(status == StatusCode::OK, "{status}: {answer}");
        anyhow::ensure!(
            answer["neighbours"].as_array().map(Vec::len) == Some(2),
            "{answer}"
        );
        let (_, elsewhere) = token(Uuid::now_v7()).await?;
        let (status, answer) = f.ask(f.kb, &elsewhere, body.clone()).await?;
        anyhow::ensure!(status == StatusCode::NOT_FOUND, "{status}: {answer}");
        anyhow::ensure!(answer.get("neighbours").is_none(), "{answer}");
        let (status, _) = f.ask(f.kb, "utp_not-a-token", body).await?;
        anyhow::ensure!(status == StatusCode::UNAUTHORIZED, "{status}");
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

/// The read queries through the interactive pool: with every interactive connection held it answers 504 `timed_out`
#[tokio::test]
async fn neighbours_answer_504_timed_out_when_every_interactive_connection_is_held(
) -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let mut held = Vec::new();
        for _ in 0..INTERACTIVE_CONNECTIONS {
            held.push(f.interactive.acquire().await?);
        }
        let body = json!({ "entity_ids": [f.live], "predicate": "covers", "direction": "in" });
        let (status, answer) = f.ask(f.kb, &f.session, body).await?;
        drop(held);
        anyhow::ensure!(
            status == StatusCode::GATEWAY_TIMEOUT && answer["code"] == "timed_out",
            "{status}: {answer}"
        );
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}
