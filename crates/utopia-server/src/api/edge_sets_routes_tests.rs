//! RC-055 from the HTTP side: the key, the door, the answers of a write and a delete, and the read by
//! name. The rules themselves are tested in the store (`a_source_writes_its_edge_sets`). The
//! database-backed part is skipped without `UTOPIA_DATABASE_URL`.

use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

/// The door reads no database, so it runs in every environment
#[test]
fn the_door_refuses_a_body_over_the_bound_and_a_shape_it_has_no_slot_for() {
    let code = |raw: &[u8]| match super::parse_body(raw) {
        Err(utopia_core::AppError::Invalid { code, .. }) => code,
        Ok(_) => panic!("must be refused"),
        Err(other) => panic!("expected a coded refusal, got {other:?}"),
    };
    let edge = json!({
        "subject": {"name": "o/r:a.test.ts", "kind": "SourceFile"},
        "predicate": "covers",
        "object": {"name": "o/r:add.ts", "kind": "SourceFile"},
        "object_lines": [12, 40]
    });
    let body = json!({"set": "test:a>add", "revision": "9f2c", "edges": [edge]});
    let parsed = super::parse_body(body.to_string().as_bytes()).expect("a well-formed set passes");
    assert_eq!(parsed.edges[0].object_lines, Some([12, 40]));
    assert_eq!(parsed.edges[0].subject_lines, None);

    // 256 KiB, refused whole
    let mut fat = body.clone();
    fat["revision"] = json!("x".repeat(super::MAX_BYTES));
    assert_eq!(code(fat.to_string().as_bytes()), "payload_too_large");
    // 2,000 edges. A short edge: at 2,000 edges the byte bound allows about 130 bytes each
    let short = json!({
        "subject": {"name": "a", "kind": "F"}, "predicate": "covers", "object": {"name": "b", "kind": "F"}
    });
    let mut many = body.clone();
    many["edges"] = json!(vec![short.clone(); 2_001]);
    assert_eq!(code(many.to_string().as_bytes()), "too_many_edges");
    many["edges"] = json!(vec![short; 2_000]);
    assert!(super::parse_body(many.to_string().as_bytes()).is_ok());
    // no parts, no staging: a key the contract has no slot for is refused, not ignored
    let mut part = body.clone();
    part["part"] = json!({"index": 1, "total": 3});
    assert_eq!(code(part.to_string().as_bytes()), "bad_payload");
    let mut stray = body.clone();
    stray["edges"][0]["confidence"] = json!(0.5);
    assert_eq!(code(stray.to_string().as_bytes()), "bad_payload");
    let mut range = body.clone();
    range["edges"][0]["object_lines"] = json!([40, 12]);
    assert_eq!(code(range.to_string().as_bytes()), "bad_lines");
    let mut open = body.clone();
    open["edges"][0]["object_lines"] = json!([12]);
    assert_eq!(code(open.to_string().as_bytes()), "bad_payload");
    assert_eq!(code(b"not json"), "bad_payload");
}

/// RC-055 amendment: each end may carry the caller's own reference, which Utopia keeps and does not read
#[test]
fn the_door_takes_a_reference_on_each_end_and_refuses_one_over_the_bound() {
    let code = |raw: &[u8]| match super::parse_body(raw) {
        Err(utopia_core::AppError::Invalid { code, .. }) => code,
        Ok(_) => panic!("must be refused"),
        Err(other) => panic!("expected a coded refusal, got {other:?}"),
    };
    let edge = json!({
        "subject": {"name": "o/r:specs/a.md", "kind": "Spec"},
        "predicate": "validated_by",
        "object": {"name": "o/r:a.test.ts", "kind": "SourceFile"},
        "subject_lines": [4, 4],
        "subject_ref": "o/r:specs/a.md#s:fr2",
        "object_ref": "9f2c41ab"
    });
    let body = json!({"set": "doc:specs/a.md", "revision": "r1", "edges": [edge]});
    let parsed = super::parse_body(body.to_string().as_bytes()).expect("references pass the door");
    assert_eq!(
        (
            parsed.edges[0].subject_ref.as_deref(),
            parsed.edges[0].object_ref.as_deref()
        ),
        (Some("o/r:specs/a.md#s:fr2"), Some("9f2c41ab"))
    );

    let mut long = body.clone();
    long["edges"][0]["object_ref"] = json!("x".repeat(super::MAX_REF_BYTES + 1));
    assert_eq!(code(long.to_string().as_bytes()), "field_too_long");
    let mut empty = body.clone();
    empty["edges"][0]["subject_ref"] = json!("  ");
    assert_eq!(code(empty.to_string().as_bytes()), "missing_field");
    let mut nul = body;
    nul["edges"][0]["subject_ref"] = json!("a\u{0}b");
    assert_eq!(code(nul.to_string().as_bytes()), "bad_field");
}

struct Fixture {
    pool: sqlx::PgPool,
    app: axum::Router,
    org: Uuid,
    kb: Uuid,
    source: Uuid,
    plain_source: Uuid,
    token: String,
    session: String,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> anyhow::Result<Option<Self>> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let pool = sqlx::PgPool::connect(&url).await?;
        utopia_store::db::migrate(&pool).await?;
        let ids: [Uuid; 10] = std::array::from_fn(|_| Uuid::now_v7());
        let [org, ws, kb, user, source, plain_source, class, covers, binding, short] = ids;
        // Only locally generated UUIDs are interpolated into fixture SQL.
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','edge-sets-route');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','edge-sets-route');
             INSERT INTO users(id,org_id,email,display_name,password_hash)
                 VALUES ('{user}','{org}','{user}@edges.test','edges-test','unused');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','code');
             INSERT INTO kb_members(kb_id,user_id,role) VALUES ('{kb}','{user}','editor');
             INSERT INTO entity_types(id,kb_id,key,label) VALUES ('{class}','{kb}','source_file','SourceFile');
             INSERT INTO type_bindings(id,kb_id,kind_word,type_id,status)
                 VALUES ('{binding}','{kb}','sourcefile','{class}','bound'), ('{short}','{kb}','f','{class}','bound');
             INSERT INTO relation_types(id,kb_id,key,label,temporal)
                 VALUES ('{covers}','{kb}','covers','covers','eternal');
             INSERT INTO sources(id,kb_id,kind,name,config) VALUES
                 ('{source}','{kb}','statements','coverage','{{\"names\":\"identity\"}}'),
                 ('{plain_source}','{kb}','statements','prose','{{}}');"
        ))
        .execute(&pool)
        .await?;
        let token = super::super::sources_routes::new_ingest_token();
        utopia_store::sources::set_ingest_token(&pool, source, &token).await?;
        utopia_store::sources::set_ingest_token(&pool, plain_source, &token).await?;
        let dir = tempfile::tempdir()?;
        let cfg = utopia_core::config::AppConfig {
            data_dir: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };
        let search = Arc::new(utopia_search::SearchIndex::open(
            &dir.path().join("search"),
        )?);
        let state = crate::state::AppState::new(pool.clone(), &cfg, search, "test-only".into());
        let session = crate::auth::issue_token(&state, user)?;
        let app = super::super::router(state, &cfg);
        Ok(Some(Self {
            pool,
            app,
            org,
            kb,
            source,
            plain_source,
            token,
            session,
            _dir: dir,
        }))
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<&Value>,
    ) -> anyhow::Result<(StatusCode, Value)> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1{path}"))
            .header("Content-Type", "application/json");
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let response = self.app.clone().oneshot(request.body(body)?).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 4 << 20).await?;
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }

    async fn put(&self, body: &Value) -> anyhow::Result<(StatusCode, Value)> {
        let path = format!("/sources/{}/edge-sets", self.source);
        self.send(Method::PUT, &path, Some(&self.token), Some(body))
            .await
    }

    async fn read(&self, name: &str) -> anyhow::Result<(StatusCode, Value)> {
        let name = percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC);
        let path = format!("/kbs/{}/sources/{}/edges?name={name}", self.kb, self.source);
        self.send(Method::GET, &path, Some(&self.session), None)
            .await
    }

    async fn cleanup(self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM organizations WHERE id = $1")
            .bind(self.org)
            .execute(&self.pool)
            .await?;
        self.pool.close().await;
        Ok(())
    }
}

fn edge(subject: &str, object: &str, object_lines: Value) -> Value {
    let mut edge = json!({
        "subject": {"name": subject, "kind": "SourceFile"},
        "predicate": "covers",
        "object": {"name": object, "kind": "SourceFile"},
    });
    if !object_lines.is_null() {
        edge["object_lines"] = object_lines;
    }
    edge
}

#[tokio::test]
async fn a_set_is_written_read_by_name_and_deleted_under_the_push_key() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };
    let set = "test:src/a.test.ts>src/add.ts";
    let body = json!({
        "set": set,
        "revision": "r1",
        "edges": [
            edge("o/r:src/a.test.ts", "o/r:src/add.ts", json!([12, 40])),
            edge("o/r:src/a.test.ts", "o/r:src/add.ts", json!([44, 44])),
        ]
    });
    let (status, answer) = fx.put(&body).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer,
        json!({"result": "created", "edges": 2, "names_created": 2, "facts_created": 1, "facts_retracted": 0})
    );
    let (_, answer) = fx.put(&body).await?;
    assert_eq!(answer["result"], "unchanged");
    let mut next = body.clone();
    next["revision"] = json!("r2");
    next["edges"] = json!([edge("o/r:src/a.test.ts", "o/r:src/add.ts", json!([12, 41]))]);
    let (_, answer) = fx.put(&next).await?;
    assert_eq!(
        (&answer["result"], &answer["edges"]),
        (&json!("updated"), &json!(1))
    );

    // The read is a reader's, by the entity's name, at either end
    for name in ["o/r:src/add.ts", "o/r:src/a.test.ts"] {
        let (status, page) = fx.read(name).await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let edges = page["edges"].as_array().unwrap();
        assert_eq!(edges.len(), 1, "{page}");
        assert_eq!(edges[0]["set"], set);
        assert_eq!(edges[0]["subject"]["name"], "o/r:src/a.test.ts");
        assert_eq!(edges[0]["predicate"], "covers");
        assert_eq!(edges[0]["object"]["name"], "o/r:src/add.ts");
        assert_eq!(edges[0]["object"]["kind"], "source_file");
        assert_eq!(edges[0]["object_lines"], json!([12, 41]));
        assert_eq!(edges[0]["subject_lines"], Value::Null);
        assert!(page.get("next").is_none());
    }
    // The push key is no reader's credential, and a reader needs one
    let path = format!("/kbs/{}/sources/{}/edges?name=x", fx.kb, fx.source);
    for token in [Some(fx.token.as_str()), None] {
        let (status, _) = fx.send(Method::GET, &path, token, None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, answer) = fx
        .send(
            Method::GET,
            &format!("{path}&after=abc"),
            Some(&fx.session),
            None,
        )
        .await?;
    assert_eq!(
        (status, &answer["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("bad_cursor"))
    );

    // A write records no run and queues no job
    let runs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM source_sync_runs WHERE source_id = $1")
            .bind(fx.source)
            .fetch_one(&fx.pool)
            .await?;
    let jobs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs WHERE payload->>'kb_id' = $1::text")
            .bind(fx.kb)
            .fetch_one(&fx.pool)
            .await?;
    assert_eq!((runs, jobs), (0, 0));

    // The set key holds `/` and `>`, so the delete takes it as a query parameter
    let key = percent_encoding::utf8_percent_encode(set, percent_encoding::NON_ALPHANUMERIC);
    let path = format!("/sources/{}/edge-sets?set={key}", fx.source);
    let (status, answer) = fx
        .send(Method::DELETE, &path, Some(&fx.token), None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        (&answer["result"], &answer["facts_retracted"]),
        (&json!("deleted"), &json!(1))
    );
    let (_, answer) = fx
        .send(Method::DELETE, &path, Some(&fx.token), None)
        .await?;
    assert_eq!(answer["result"], "unchanged");
    let (_, page) = fx.read("o/r:src/add.ts").await?;
    assert_eq!(page["edges"], json!([]));
    fx.cleanup().await
}

#[tokio::test]
async fn the_key_the_source_and_the_bounds_are_checked_at_the_door() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        return Ok(());
    };
    let body =
        json!({"set": "s", "revision": "r", "edges": [edge("o/r:a.ts", "o/r:b.ts", Value::Null)]});
    let path = format!("/sources/{}/edge-sets", fx.source);
    // no key, a wrong key
    for token in [None, Some("utp_wrong")] {
        let (status, _) = fx.send(Method::PUT, &path, token, Some(&body)).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = fx
            .send(Method::DELETE, &format!("{path}?set=s"), token, None)
            .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    // a statements source whose names are not identities, and a source that does not exist
    for source in [fx.plain_source, Uuid::now_v7()] {
        let path = format!("/sources/{source}/edge-sets");
        let (status, _) = fx
            .send(Method::PUT, &path, Some(&fx.token), Some(&body))
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    // the bounds and the rules are 422 with a code that names what failed
    let refused = |answer: (StatusCode, Value)| {
        assert_eq!(answer.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", answer.1);
        answer.1["code"].as_str().unwrap().to_string()
    };
    let short = |n: i32| {
        json!({
            "subject": {"name": "a", "kind": "F"}, "predicate": "covers",
            "object": {"name": n.to_string(), "kind": "F"}, "object_lines": [n + 1, n + 2]
        })
    };
    let mut many = body.clone();
    many["edges"] = json!((0..2_001).map(short).collect::<Vec<_>>());
    assert_eq!(refused(fx.put(&many).await?), "too_many_edges");
    let mut fat = body.clone();
    fat["edges"] = json!((0..1_500)
        .map(|n| edge(
            "o/r:a.ts",
            &format!("o/r:{n}-{}.ts", "x".repeat(200)),
            Value::Null
        ))
        .collect::<Vec<_>>());
    assert_eq!(refused(fx.put(&fat).await?), "payload_too_large");
    let mut unknown = body.clone();
    unknown["edges"][0]["predicate"] = json!("mentions");
    let answer = fx.put(&unknown).await?;
    assert!(
        answer.1["error"].as_str().unwrap().contains("\"mentions\""),
        "the refusal names the predicate"
    );
    assert_eq!(refused(answer), "unknown_predicate");
    let mut kind = body.clone();
    kind["edges"][0]["object"]["kind"] = json!("Definition");
    assert_eq!(refused(fx.put(&kind).await?), "unknown_kind");
    let entities: i64 = sqlx::query_scalar("SELECT count(*) FROM entities WHERE kb_id = $1")
        .bind(fx.kb)
        .fetch_one(&fx.pool)
        .await?;
    assert_eq!(entities, 0, "a refused set leaves nothing behind");
    // a set of exactly 2,000 edges is taken
    let mut full = body.clone();
    full["edges"] = json!((0..2_000).map(short).collect::<Vec<_>>());
    assert!(full.to_string().len() < super::MAX_BYTES);
    let (status, answer) = fx.put(&full).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        (&answer["edges"], &answer["facts_created"]),
        (&json!(2_000), &json!(2_000))
    );
    fx.cleanup().await
}
