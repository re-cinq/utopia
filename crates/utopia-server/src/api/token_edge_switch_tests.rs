//! What a service needs to move a relation from statements to edge sets, with only a personal token (RC-072): find
//! the judgments on a phrase, decide where the phrase binds, read what the base still has queued, and count a
//! relation's facts by what wrote them. A token only narrows: the owner's role is the ceiling, scope and `kb_ids`
//! press lower still, and a token of another workspace reaches nothing.
use crate::state::AppState;
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;
use utopia_store::phrase_bindings;
use uuid::Uuid;

struct Fixture {
    pool: sqlx::PgPool,
    app: axum::Router,
    state: AppState,
    orgs: [Uuid; 2],
    /// The base under test: `based in` is bound to `based_in` by the ontology
    kb: Uuid,
    /// A second base of the same workspace; the editor is an editor there too
    other_kb: Uuid,
    editor: Uuid,
    viewer: Uuid,
    /// Admin of another organization's workspace, member of neither base
    outsider: Uuid,
    /// `covers` in `kb`: one fact a statement made, one an edge set holds, one neither
    covers: Uuid,
    binding: Uuid,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> anyhow::Result<Option<Self>> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let pool = sqlx::PgPool::connect(&url).await?;
        utopia_store::db::migrate(&pool).await?;
        let [org, ws, kb, other_kb, editor, viewer] = [(); 6].map(|_| Uuid::now_v7());
        let [far_org, far_ws, outsider] = [(); 3].map(|_| Uuid::now_v7());
        let [acme, london, paris, rome, based_in, covers] = [(); 6].map(|_| Uuid::now_v7());
        let [statement, from_statement, from_edge, from_neither, source] =
            [(); 5].map(|_| Uuid::now_v7());
        // Only locally generated UUIDs are interpolated into fixture SQL.
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES
                 ('{org}','token-edge-switch-test'), ('{far_org}','token-edge-switch-far');
             INSERT INTO workspaces(id,org_id,name) VALUES
                 ('{ws}','{org}','token-edge-switch-test'), ('{far_ws}','{far_org}','far');
             INSERT INTO users(id,org_id,email,display_name,password_hash) VALUES
                 ('{editor}','{org}','{editor}@edge-switch.test','Editor','unused'),
                 ('{viewer}','{org}','{viewer}@edge-switch.test','Viewer','unused'),
                 ('{outsider}','{far_org}','{outsider}@edge-switch.test','Outsider','unused');
             INSERT INTO memberships(user_id,workspace_id,role) VALUES
                 ('{editor}','{ws}','editor'), ('{viewer}','{ws}','viewer'),
                 ('{outsider}','{far_ws}','admin');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES
                 ('{kb}','{ws}','switch'), ('{other_kb}','{ws}','other');
             INSERT INTO kb_members(kb_id,user_id,role) VALUES
                 ('{kb}','{editor}','editor'), ('{kb}','{viewer}','viewer'),
                 ('{other_kb}','{editor}','editor');
             INSERT INTO entities(id,kb_id,canonical_name) VALUES
                 ('{acme}','{kb}','Acme'), ('{london}','{kb}','London'),
                 ('{paris}','{kb}','Paris'), ('{rome}','{kb}','Rome');
             INSERT INTO relation_types(id,kb_id,key,label,temporal) VALUES
                 ('{based_in}','{kb}','based_in','based in','eternal'),
                 ('{covers}','{kb}','covers','covers','eternal');
             INSERT INTO facts(id,kb_id,subject_id,object_id,layer,phrase) VALUES
                 ('{statement}','{kb}','{acme}','{london}','open','based in');
             INSERT INTO facts(id,kb_id,subject_id,predicate_id,object_id,layer) VALUES
                 ('{from_statement}','{kb}','{acme}','{covers}','{london}','typed'),
                 ('{from_edge}','{kb}','{acme}','{covers}','{paris}','typed'),
                 ('{from_neither}','{kb}','{acme}','{covers}','{rome}','typed');
             INSERT INTO typed_fact_sources(fact_id,statement_id) VALUES ('{from_statement}','{statement}');
             INSERT INTO sources(id,kb_id,kind,name) VALUES ('{source}','{kb}','statements','ci');
             INSERT INTO edge_sets(source_id,set_key,revision,edge_count) VALUES ('{source}','s','r',1);
             INSERT INTO edge_set_members(source_id,set_key,fact_id) VALUES ('{source}','s','{from_edge}');"
        ))
        .execute(&pool)
        .await?;
        let sig = phrase_bindings::signatures(&pool, kb).await?.remove(0);
        phrase_bindings::decide(
            &pool,
            kb,
            &sig,
            phrase_bindings::Decision {
                relation_type_id: Some(based_in),
                direction: Some("forward"),
                status: "bound",
                votes: &json!({ "reason": "declared_relation" }),
                decided_by: "ontology",
                basis: None,
                marks: None,
                marks_asked: false,
            },
        )
        .await?;
        let binding: Uuid = sqlx::query_scalar("SELECT id FROM phrase_bindings WHERE kb_id=$1")
            .bind(kb)
            .fetch_one(&pool)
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
        let app = super::router(state.clone(), &cfg);
        Ok(Some(Self {
            pool,
            app,
            state,
            orgs: [org, far_org],
            kb,
            other_kb,
            editor,
            viewer,
            outsider,
            covers,
            binding,
            _dir: dir,
        }))
    }

    async fn token(&self, user: Uuid, scope: &str, kb_ids: Option<&[Uuid]>) -> String {
        utopia_store::tokens::issue(&self.pool, user, "ci", scope, kb_ids, None)
            .await
            .expect("issuing a token")
            .1
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> anyhow::Result<(StatusCode, Value)> {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1{path}"))
            .header("authorization", format!("Bearer {token}"));
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))?,
            None => request.body(Body::empty())?,
        };
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await?;
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }

    async fn get(&self, path: &str, token: &str) -> anyhow::Result<(StatusCode, Value)> {
        self.send("GET", path, token, None).await
    }

    /// Unbind the fixture's phrase through `kb`
    async fn unbind(&self, token: &str) -> anyhow::Result<(StatusCode, Value)> {
        self.decide(self.kb, token, json!({})).await
    }

    async fn decide(
        &self,
        kb: Uuid,
        token: &str,
        body: Value,
    ) -> anyhow::Result<(StatusCode, Value)> {
        let path = format!("/kbs/{kb}/review/alignment/phrases/{}", self.binding);
        self.send("POST", &path, token, Some(body)).await
    }

    /// (status, decided_by) of the fixture's binding
    async fn standing(&self) -> anyhow::Result<(String, String)> {
        let b = phrase_bindings::bindings(&self.pool, self.kb)
            .await?
            .remove(0);
        Ok((b.status, b.decided_by))
    }

    /// The three reads of `kb` this change gives a token
    async fn reads(&self, token: &str) -> anyhow::Result<[(&'static str, (StatusCode, Value)); 3]> {
        let kb = self.kb;
        let phrases = format!("/kbs/{kb}/review/alignment/phrases?phrase=based%20in");
        let facts = format!(
            "/kbs/{kb}/ontology/relation-types/{}/facts?origin=statement",
            self.covers
        );
        Ok([
            ("phrases", self.get(&phrases, token).await?),
            (
                "queue",
                self.get(&format!("/kbs/{kb}/jobs/queue"), token).await?,
            ),
            ("facts by origin", self.get(&facts, token).await?),
        ])
    }

    async fn cleanup(self) -> anyhow::Result<()> {
        // A job hangs on its base by the kb_id in its payload, with no foreign key
        sqlx::query("DELETE FROM jobs WHERE payload->>'kb_id' = ANY($1)")
            .bind([self.kb.to_string(), self.other_kb.to_string()])
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM organizations WHERE id = ANY($1)")
            .bind(self.orgs)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[tokio::test]
async fn a_write_token_of_an_editor_finds_a_bound_phrase_unbinds_it_and_binds_it_again(
) -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let token = f.token(f.editor, "write", Some(&[f.kb])).await;
        let kb = f.kb;

        // The signature stands bound by the ontology, so the alignment queue does not list it; the property finds it
        let by_property = format!("/kbs/{kb}/review/alignment/phrases?property=based_in");
        let (status, found) = f.get(&by_property, &token).await?;
        anyhow::ensure!(status == StatusCode::OK, "{status} {found}");
        anyhow::ensure!(found["total"] == 1, "{found}");
        let b = &found["bindings"][0];
        anyhow::ensure!(
            b["id"] == json!(f.binding)
                && b["phrase"] == "based in"
                && b["status"] == "bound"
                && b["property"] == "based_in"
                && b["direction"] == "forward"
                && b["decided_by"] == "ontology"
                && b["reason"] == "declared_relation",
            "{b}"
        );

        let (status, body) = f.unbind(&token).await?;
        anyhow::ensure!(status == StatusCode::ACCEPTED, "unbind: {status} {body}");
        let job_id = body["job_id"].as_i64().expect("a job id");
        let kind: String = sqlx::query_scalar("SELECT kind FROM jobs WHERE id = $1")
            .bind(job_id)
            .fetch_one(&f.pool)
            .await?;
        anyhow::ensure!(kind == phrase_bindings::MATERIALIZE_KIND, "{kind}");
        // A person's judgment: no agent and no ontology import overwrites it
        anyhow::ensure!(
            f.standing().await? == ("none".into(), "person".into()),
            "{:?}",
            f.standing().await?
        );
        // The audit row is the owner's and names the token
        let (actor, detail): (Uuid, Value) = sqlx::query_as(
            "SELECT actor_id, detail FROM audit_events
              WHERE kb_id = $1 AND action = 'alignment.phrase_decided'",
        )
        .bind(kb)
        .fetch_one(&f.pool)
        .await?;
        anyhow::ensure!(
            actor == f.editor && detail["token_id"].is_string(),
            "{detail}"
        );

        // Unbound, it is no longer among the property's signatures; its phrase finds it, in any case and spacing
        let (_, found) = f.get(&by_property, &token).await?;
        anyhow::ensure!(found["total"] == 0, "{found}");
        let by_phrase = format!("/kbs/{kb}/review/alignment/phrases?phrase=Based%20%20IN");
        let (status, found) = f.get(&by_phrase, &token).await?;
        anyhow::ensure!(status == StatusCode::OK, "{status} {found}");
        let b = &found["bindings"][0];
        anyhow::ensure!(
            found["total"] == 1
                && b["id"] == json!(f.binding)
                && b["status"] == "none"
                && b["property"].is_null()
                && b["decided_by"] == "person",
            "{found}"
        );

        let bind = json!({ "property": "based_in", "direction": "forward" });
        let (status, body) = f.decide(kb, &token, bind).await?;
        anyhow::ensure!(status == StatusCode::ACCEPTED, "bind: {status} {body}");
        anyhow::ensure!(
            f.standing().await? == ("bound".into(), "person".into()),
            "{:?}",
            f.standing().await?
        );
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

#[tokio::test]
async fn a_token_without_the_scope_the_role_or_the_base_decides_no_phrase() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let read_only = f.token(f.editor, "read", None).await;
        let (status, body) = f.unbind(&read_only).await?;
        anyhow::ensure!(
            status == StatusCode::FORBIDDEN && body["code"] == "token_read_only",
            "read scope: {status} {body}"
        );

        // The owner's role is the ceiling: a viewer's token with write ticked decides nothing
        let viewers = f.token(f.viewer, "write", None).await;
        let (status, body) = f.unbind(&viewers).await?;
        anyhow::ensure!(
            status == StatusCode::FORBIDDEN && body["code"] != "token_read_only",
            "viewer: {status} {body}"
        );

        // An editor's token that lists only another base
        let elsewhere = f.token(f.editor, "write", Some(&[f.other_kb])).await;
        let (status, body) = f.unbind(&elsewhere).await?;
        anyhow::ensure!(
            status == StatusCode::FORBIDDEN && body["code"] == "token_kb_out_of_scope",
            "other base listed: {status} {body}"
        );

        // A token of another workspace: the base does not exist for its owner
        let outsiders = f.token(f.outsider, "write", None).await;
        let (status, body) = f.unbind(&outsiders).await?;
        anyhow::ensure!(
            status == StatusCode::NOT_FOUND,
            "another workspace: {status} {body}"
        );

        // The binding of one base is not reached through another base the token's owner edits
        let editors = f.token(f.editor, "write", None).await;
        let (status, body) = f.decide(f.other_kb, &editors, json!({})).await?;
        anyhow::ensure!(
            status == StatusCode::NOT_FOUND,
            "through another base: {status} {body}"
        );

        // A revoked token is nobody
        let (view, revoked) =
            utopia_store::tokens::issue(&f.pool, f.editor, "gone", "write", None, None).await?;
        utopia_store::tokens::revoke(&f.pool, f.editor, view.id).await?;
        let (status, body) = f.unbind(&revoked).await?;
        anyhow::ensure!(
            status == StatusCode::UNAUTHORIZED,
            "revoked: {status} {body}"
        );

        anyhow::ensure!(
            f.standing().await? == ("bound".into(), "ontology".into()),
            "a refused call changed the binding: {:?}",
            f.standing().await?
        );
        let jobs: i64 =
            sqlx::query_scalar("SELECT count(*) FROM jobs WHERE payload->>'kb_id' = $1")
                .bind(f.kb.to_string())
                .fetch_one(&f.pool)
                .await?;
        anyhow::ensure!(jobs == 0, "a refused call queued {jobs} job(s)");
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

/// `covers` is held by an edge set of the base (the fixture's set `s`). RC-063 keeps the ontology and the aligner from
/// binding a phrase to it; a token is held to the same rule, a person at a screen is not
#[tokio::test]
async fn a_token_binds_no_phrase_to_a_relation_an_edge_set_holds_and_a_session_may(
) -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let token = f.token(f.editor, "write", None).await;
        let to_covers = json!({ "property": "covers", "direction": "forward" });

        let (status, body) = f.decide(f.kb, &token, to_covers.clone()).await?;
        anyhow::ensure!(
            status == StatusCode::UNPROCESSABLE_ENTITY
                && body["code"] == "relation_written_as_edges",
            "token: {status} {body}"
        );
        // Refused whole: the binding stands as it stood, no job, no audit row
        anyhow::ensure!(
            f.standing().await? == ("bound".into(), "ontology".into()),
            "{:?}",
            f.standing().await?
        );
        let (jobs, audited): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM jobs WHERE payload->>'kb_id' = $1::text),
                    (SELECT count(*) FROM audit_events
                      WHERE kb_id = $1 AND action = 'alignment.phrase_decided')",
        )
        .bind(f.kb)
        .fetch_one(&f.pool)
        .await?;
        anyhow::ensure!((jobs, audited) == (0, 0), "jobs {jobs}, audit rows {audited}");

        // A person at a screen binds it on purpose, as before
        let session = crate::auth::issue_token(&f.state, f.editor)?;
        let (status, body) = f.decide(f.kb, &session, to_covers.clone()).await?;
        anyhow::ensure!(status == StatusCode::ACCEPTED, "session: {status} {body}");
        let bound_to: Option<Uuid> =
            sqlx::query_scalar("SELECT relation_type_id FROM phrase_bindings WHERE id = $1")
                .bind(f.binding)
                .fetch_one(&f.pool)
                .await?;
        anyhow::ensure!(bound_to == Some(f.covers), "{bound_to:?}");

        // The token still unbinds it, whatever it is bound to
        let (status, body) = f.unbind(&token).await?;
        anyhow::ensure!(status == StatusCode::ACCEPTED, "unbind: {status} {body}");
        anyhow::ensure!(
            f.standing().await? == ("none".into(), "person".into()),
            "{:?}",
            f.standing().await?
        );

        // Once no set holds the relation, the token binds it: deleting the set takes its member rows along
        sqlx::query("DELETE FROM edge_sets WHERE set_key = 's' AND source_id IN (SELECT id FROM sources WHERE kb_id = $1)")
            .bind(f.kb)
            .execute(&f.pool)
            .await?;
        let (status, body) = f.decide(f.kb, &token, to_covers).await?;
        anyhow::ensure!(status == StatusCode::ACCEPTED, "after the set is gone: {status} {body}");
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

#[tokio::test]
async fn a_read_token_of_a_viewer_reads_the_phrases_the_queue_and_the_facts_by_origin(
) -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let token = f.token(f.viewer, "read", Some(&[f.kb])).await;
        for (read, (status, body)) in f.reads(&token).await? {
            anyhow::ensure!(status == StatusCode::OK, "{read}: {status} {body}");
        }
        // A session reads them as before
        let session = crate::auth::issue_token(&f.state, f.viewer)?;
        for (read, (status, body)) in f.reads(&session).await? {
            anyhow::ensure!(
                status == StatusCode::OK,
                "{read} by session: {status} {body}"
            );
        }
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

#[tokio::test]
async fn a_token_of_another_base_or_another_workspace_gets_404_on_the_three_reads(
) -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        // The owner sees the base, the token lists another one: 404, as for the ontology (0014 decision 7)
        let elsewhere = f.token(f.editor, "write", Some(&[f.other_kb])).await;
        // The owner is an admin of another organization's workspace
        let outsiders = f.token(f.outsider, "write", None).await;
        for (whose, token) in [("other base listed", elsewhere), ("outsider", outsiders)] {
            for (read, (status, body)) in f.reads(&token).await? {
                anyhow::ensure!(
                    status == StatusCode::NOT_FOUND,
                    "{whose}, {read}: {status} {body}"
                );
            }
        }
        // No credential at all
        for (read, (status, body)) in f.reads("utp_pat_unknown").await? {
            anyhow::ensure!(
                status == StatusCode::UNAUTHORIZED,
                "unknown token, {read}: {status} {body}"
            );
        }
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

#[tokio::test]
async fn the_phrase_read_needs_a_phrase_or_a_property_it_knows() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let token = f.token(f.viewer, "read", None).await;
        let kb = f.kb;
        for (query, code) in [
            ("", "filter_required"),
            ("?phrase=%20", "filter_required"),
            ("?property=no_such_key", "unknown_property"),
        ] {
            let path = format!("/kbs/{kb}/review/alignment/phrases{query}");
            let (status, body) = f.get(&path, &token).await?;
            anyhow::ensure!(
                status == StatusCode::UNPROCESSABLE_ENTITY && body["code"] == code,
                "{query}: {status} {body}"
            );
        }
        // Both filters: the phrase among the property's signatures; a phrase nobody judged is an empty answer
        let both =
            format!("/kbs/{kb}/review/alignment/phrases?phrase=based%20in&property=based_in");
        let (_, found) = f.get(&both, &token).await?;
        anyhow::ensure!(found["total"] == 1, "{found}");
        let wrong = format!("/kbs/{kb}/review/alignment/phrases?phrase=located%20in");
        let (status, found) = f.get(&wrong, &token).await?;
        anyhow::ensure!(
            status == StatusCode::OK && found["total"] == 0 && found["bindings"] == json!([]),
            "{status} {found}"
        );
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

#[tokio::test]
async fn the_queue_read_counts_the_base_own_jobs_per_kind() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let token = f.token(f.viewer, "read", None).await;
        let path = format!("/kbs/{}/jobs/queue", f.kb);
        let (status, empty) = f.get(&path, &token).await?;
        anyhow::ensure!(
            status == StatusCode::OK
                && empty == json!({ "queued": 0, "scheduled": 0, "running": 0, "kinds": [] }),
            "{status} {empty}"
        );

        // Kinds no worker knows, and nothing queued that is due: a worker of another test claims nothing here
        // Each time names UTC: a bare date would be midnight in the session's time zone
        let (recompute, reattest) = (format!("a-{}", f.kb), format!("b-{}", f.kb));
        for (kind, status, kb, run_at) in [
            (&recompute, "running", f.kb, "2020-01-01T00:00:00Z"),
            (&recompute, "queued", f.kb, "2999-01-01T00:00:00Z"),
            (&reattest, "queued", f.kb, "2999-01-02T00:00:00Z"),
            (&reattest, "queued", f.kb, "2999-01-03T00:00:00Z"),
            (&reattest, "done", f.kb, "2020-01-01T00:00:00Z"),
            (&reattest, "failed", f.kb, "2020-01-01T00:00:00Z"),
            (&reattest, "running", f.other_kb, "2020-01-01T00:00:00Z"),
        ] {
            sqlx::query(
                "INSERT INTO jobs (kind, payload, status, run_at)
                 VALUES ($1, jsonb_build_object('kb_id', $2::text), $3, $4::timestamptz)",
            )
            .bind(kind)
            .bind(kb.to_string())
            .bind(status)
            .bind(run_at)
            .execute(&f.pool)
            .await?;
        }
        let (status, queue) = f.get(&path, &token).await?;
        anyhow::ensure!(status == StatusCode::OK, "{status} {queue}");
        anyhow::ensure!(
            queue
                == json!({
                    "queued": 0, "scheduled": 3, "running": 1,
                    "kinds": [
                        { "kind": recompute, "queued": 0, "scheduled": 1, "running": 1,
                          "oldest": "2020-01-01T00:00:00Z" },
                        { "kind": reattest, "queued": 0, "scheduled": 2, "running": 0,
                          "oldest": "2999-01-02T00:00:00Z" },
                    ],
                }),
            "{queue}"
        );
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

#[tokio::test]
async fn a_relation_facts_are_counted_and_listed_by_what_wrote_them() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let result = async {
        let token = f.token(f.viewer, "read", None).await;
        let path = format!("/kbs/{}/ontology/relation-types/{}/facts", f.kb, f.covers);
        for (query, total, objects) in [
            // Without the parameter: every fact of the relation, as before
            ("", 3, vec!["London", "Paris", "Rome"]),
            ("?per=1&page=0", 3, vec!["London"]),
            ("?origin=statement", 1, vec!["London"]),
            ("?origin=edge_set", 1, vec!["Paris"]),
            ("?origin=edge_set&per=1&page=1", 1, vec![]),
        ] {
            let (status, body) = f.get(&format!("{path}{query}"), &token).await?;
            anyhow::ensure!(status == StatusCode::OK, "{query}: {status} {body}");
            let mut listed: Vec<&str> = body["facts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|fact| fact["other_name"].as_str())
                .collect();
            listed.sort_unstable();
            anyhow::ensure!(
                body["total"] == total && (query == "?per=1&page=0" || listed == objects),
                "{query}: {body}"
            );
        }
        // An origin that names no writer is refused, an empty one too: it is not read as "every fact"
        for query in [
            "?origin=document",
            "?origin=",
            "?origin=%20",
            "?per=1&origin=",
        ] {
            let (status, body) = f.get(&format!("{path}{query}"), &token).await?;
            anyhow::ensure!(
                status == StatusCode::UNPROCESSABLE_ENTITY && body["code"] == "unknown_origin",
                "{query}: {status} {body}"
            );
        }
        anyhow::Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}
