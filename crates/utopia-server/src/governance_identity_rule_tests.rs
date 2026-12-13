//! RC-066: the governor keeps a pair with an identity side apart without asking the model, and still
//! asks about a pair of two prose names. Skipped without `UTOPIA_DATABASE_URL`.
use super::*;
use std::sync::Arc;
use wiremock::{matchers::method, matchers::path, Mock, MockServer, ResponseTemplate};

const PROSE_PAIR: (&str, &str) = ("billing/export parses a range", "parses a range");

/// What governing one waiting pair left behind.
#[derive(Debug, PartialEq)]
struct Outcome {
    review: (String, String),
    decision: (String, String, i32),
    model_calls: usize,
}

/// One pair waiting for a person, its left side named by a source that does or does not declare its
/// names identities, governed once against a model that would say `different`.
async fn govern_one_pair(
    (left_name, right_name): (&str, &str),
    identity: bool,
    reason: &str,
    people_ruled_both_ways: bool,
) -> anyhow::Result<Option<Outcome>> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(None);
    };
    let pool = sqlx::PgPool::connect(&url).await?;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices":[{"message":{"role":"assistant","content":json!({"verdicts":[{
                "i":0,"verdict":"different","confidence":0.99,"why":"source checked"
            }]}).to_string()},"finish_reason":"stop"}]
        })))
        .mount(&server)
        .await;

    let [org, ws, kb, source, doc, chunk, left, right]: [Uuid; 8] =
        std::array::from_fn(|_| Uuid::now_v7());
    let result = async {
        let config = if identity {
            json!({"names":"identity"})
        } else {
            json!({})
        };
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES ('{org}','identity-rule');
             INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','identity-rule');
             INSERT INTO knowledge_bases(id,workspace_id,name,governance)
                 VALUES ('{kb}','{ws}','identity-rule',true);
             INSERT INTO sources(id,kb_id,kind,name,config)
                 VALUES ('{source}','{kb}','statements','pushed',$${config}$$::jsonb);
             INSERT INTO documents(id,kb_id,filename,sha256,source_id)
                 VALUES ('{doc}','{kb}','records.json','{doc}','{source}');
             INSERT INTO chunks(id,kb_id,document_id,seq,text)
                 VALUES ('{chunk}','{kb}','{doc}',0,$${left_name}$$);
             INSERT INTO entities(id,kb_id,canonical_name) VALUES
                 ('{left}','{kb}',$${left_name}$$),('{right}','{kb}',$${right_name}$$);"
        ))
        .execute(&pool)
        .await?;
        utopia_store::names::record(
            &pool,
            kb,
            left,
            left_name,
            Some(utopia_store::names::NameSource {
                chunk_id: chunk,
                quote: left_name,
            }),
            None,
        )
        .await?;
        utopia_store::resolution::create_review(
            &pool,
            kb,
            left,
            right,
            0.4,
            reason,
            utopia_store::resolution::ReviewStage::Human,
        )
        .await?;
        utopia_store::settings::upsert(
            &pool,
            ws,
            Some(&server.uri()),
            None,
            Some("identity-rule"),
            None,
            None,
            None,
            None,
        )
        .await?;
        if people_ruled_both_ways {
            let person = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO users(id,org_id,email,password_hash,display_name) VALUES($1,$2,$3,'x','Editor')",
            )
            .bind(person)
            .bind(org)
            .bind(format!("{person}@example.test"))
            .execute(&pool)
            .await?;
            for action in ["review.merge", "review.keep"] {
                utopia_store::audit::record_opt(
                    &pool,
                    Some(kb),
                    Some(person),
                    action,
                    "review",
                    None,
                    json!({"left": left_name, "right": right_name}),
                )
                .await?;
            }
        }
        let dir = tempfile::tempdir()?;
        let cfg = utopia_core::config::AppConfig {
            data_dir: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };
        let search = Arc::new(utopia_search::SearchIndex::open(
            &dir.path().join("search"),
        )?);
        let state = AppState::new(pool.clone(), &cfg, search, "test-only".into());

        govern(&state, kb).await?;

        let review: (String, String) =
            sqlx::query_as("SELECT status, reason FROM resolution_reviews WHERE kb_id=$1")
                .bind(kb)
                .fetch_one(&pool)
                .await?;
        let decision: (String, String, i32) =
            sqlx::query_as("SELECT action, status, calls FROM agent_decisions WHERE kb_id=$1")
                .bind(kb)
                .fetch_one(&pool)
                .await?;
        Ok::<_, anyhow::Error>(Outcome {
            review,
            decision,
            model_calls: server.received_requests().await.unwrap().len(),
        })
    }
    .await;
    sqlx::query("DELETE FROM jobs WHERE payload->>'kb_id'=$1")
        .bind(kb.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id=$1")
        .bind(org)
        .execute(&pool)
        .await?;
    pool.close().await;
    result.map(Some)
}

#[tokio::test]
async fn a_pair_with_an_identity_side_is_kept_without_asking_the_model() -> anyhow::Result<()> {
    let Some(outcome) = govern_one_pair(PROSE_PAIR, true, "contains|parses a range", false).await?
    else {
        return Ok(());
    };

    assert_eq!(
        outcome,
        Outcome {
            review: ("kept".into(), "identity_name".into()),
            decision: ("keep".into(), "applied".into(), 0),
            model_calls: 0,
        }
    );
    Ok(())
}

#[tokio::test]
async fn a_pair_of_two_prose_names_is_still_put_to_the_model() -> anyhow::Result<()> {
    let Some(outcome) =
        govern_one_pair(PROSE_PAIR, false, "contains|parses a range", false).await?
    else {
        return Ok(());
    };

    assert_eq!(
        (outcome.review.0.as_str(), outcome.model_calls),
        ("kept", 1)
    );
    Ok(())
}

#[tokio::test]
async fn a_pair_held_for_a_person_or_queued_for_type_drift_is_not_kept_by_the_rule(
) -> anyhow::Result<()> {
    for reason in ["escalate_identity", "type_drift|project vs organization"] {
        let Some(outcome) = govern_one_pair(PROSE_PAIR, true, reason, false).await? else {
            return Ok(());
        };

        assert_eq!(outcome.model_calls, 1, "{reason}");
        assert_ne!(outcome.review.1, "identity_name", "{reason}");
    }
    Ok(())
}

#[tokio::test]
async fn a_pair_people_ruled_on_both_ways_is_not_kept_by_the_rule() -> anyhow::Result<()> {
    let Some(outcome) = govern_one_pair(PROSE_PAIR, true, "contains|parses a range", true).await?
    else {
        return Ok(());
    };

    assert_eq!(
        (outcome.review.0.as_str(), outcome.decision.1.as_str()),
        ("pending", "proposed")
    );
    Ok(())
}

#[tokio::test]
async fn a_pair_whose_identity_name_ends_with_the_other_name_is_put_to_the_model(
) -> anyhow::Result<()> {
    let names = ("re-cinq/otto:specs/x/spec.md#s:fr-105", "FR-105");
    let Some(outcome) = govern_one_pair(names, true, "contains|FR-105", false).await? else {
        return Ok(());
    };

    assert_eq!(outcome.model_calls, 1);
    assert_ne!(outcome.review.1, "identity_name");
    Ok(())
}

#[tokio::test]
async fn a_waiting_name_vector_pair_under_0_80_is_kept_without_asking_the_model(
) -> anyhow::Result<()> {
    let names = ("Google's snapshots", "MongoDB snapshots");
    let Some(outcome) = govern_one_pair(names, false, "name_vector|0.70", false).await? else {
        return Ok(());
    };

    assert_eq!(
        outcome,
        Outcome {
            review: ("kept".into(), "vector_floor".into()),
            decision: ("keep".into(), "applied".into(), 0),
            model_calls: 0,
        }
    );
    Ok(())
}
