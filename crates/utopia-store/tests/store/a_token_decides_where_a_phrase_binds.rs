//! A phrase decision that arrives through a personal token (RC-072): its audit row commits with it, and the read
//! that finds a binding by its phrase folds the phrase the way a stored one was folded. Each test builds and removes
//! its own base, and is skipped without `UTOPIA_DATABASE_URL`.

use serde_json::json;
use sqlx::PgPool;
use utopia_store::phrase_bindings::{self, Decision, PhraseSignature, TokenAudit};
use uuid::Uuid;

struct Base {
    pool: PgPool,
    org: Uuid,
    kb: Uuid,
    other_kb: Uuid,
    user: Uuid,
    property: Uuid,
    sig: PhraseSignature,
}

/// A base with one open statement of `phrase` and a property `based_in`; a second, empty base beside it.
async fn base(phrase: &str) -> anyhow::Result<Option<Base>> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(None);
    };
    let pool = PgPool::connect(&url).await?;
    let [org, ws, kb, other_kb, user, subject, object, property] = [(); 8].map(|_| Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES ('{org}','token-phrase-test');
         INSERT INTO workspaces(id,org_id,name) VALUES ('{ws}','{org}','token-phrase-test');
         INSERT INTO users(id,org_id,email,display_name,password_hash) VALUES
             ('{user}','{org}','{user}@token-phrase.test','Editor','unused');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES ('{kb}','{ws}','a'), ('{other_kb}','{ws}','b');
         INSERT INTO entities(id,kb_id,canonical_name) VALUES ('{subject}','{kb}','Acme'), ('{object}','{kb}','London');
         INSERT INTO relation_types(id,kb_id,key,label,temporal) VALUES
             ('{property}','{kb}','based_in','based in','eternal');"
    ))
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO facts(id,kb_id,subject_id,object_id,layer,phrase) VALUES ($1,$2,$3,$4,'open',$5)",
    )
    .bind(Uuid::now_v7())
    .bind(kb)
    .bind(subject)
    .bind(object)
    .bind(phrase)
    .execute(&pool)
    .await?;
    let sig = phrase_bindings::signatures(&pool, kb).await?.remove(0);
    Ok(Some(Base {
        pool,
        org,
        kb,
        other_kb,
        user,
        property,
        sig,
    }))
}

impl Base {
    fn bound<'a>(&self, votes: &'a serde_json::Value) -> Decision<'a> {
        Decision {
            relation_type_id: Some(self.property),
            direction: Some("forward"),
            status: "bound",
            votes,
            decided_by: "person",
            basis: None,
            marks: None,
            marks_asked: false,
        }
    }

    fn audit(&self) -> TokenAudit {
        TokenAudit {
            actor_id: self.user,
            token_id: Uuid::now_v7(),
            binding_id: Uuid::now_v7(),
            detail: json!({ "phrase": self.sig.phrase }),
        }
    }

    /// (bindings, jobs, audit rows) of the base
    async fn written(&self) -> anyhow::Result<(i64, i64, i64)> {
        Ok(sqlx::query_as(
            "SELECT (SELECT count(*) FROM phrase_bindings WHERE kb_id = $1),
                    (SELECT count(*) FROM jobs WHERE payload->>'kb_id' = $1::text),
                    (SELECT count(*) FROM audit_events WHERE kb_id = $1)",
        )
        .bind(self.kb)
        .fetch_one(&self.pool)
        .await?)
    }

    async fn remove(self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM jobs WHERE payload->>'kb_id' = $1::text")
            .bind(self.kb)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM organizations WHERE id = $1")
            .bind(self.org)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[tokio::test]
async fn a_token_decision_whose_audit_row_cannot_be_written_is_not_made() -> anyhow::Result<()> {
    let Some(b) = base("based in").await? else {
        return Ok(());
    };
    // The audit insert fails for this base only: the row's kb_id decides, other tests' rows pass
    let name = format!("refuse_{}", b.kb.simple());
    let run = async {
        sqlx::raw_sql(&format!(
            "CREATE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql AS
               $$ BEGIN RAISE EXCEPTION 'no audit row for this base'; END $$;
             CREATE TRIGGER {name} BEFORE INSERT ON audit_events
               FOR EACH ROW WHEN (NEW.kb_id = '{}') EXECUTE FUNCTION {name}();",
            b.kb
        ))
        .execute(&b.pool)
        .await?;
        let votes = json!({});
        let refused = phrase_bindings::decide_with_delivery_for_token(
            &b.pool,
            b.kb,
            &b.sig,
            b.bound(&votes),
            b.audit(),
        )
        .await;
        anyhow::ensure!(
            refused.is_err(),
            "decided without its audit row: {refused:?}"
        );
        anyhow::ensure!(b.written().await? == (0, 0, 0), "{:?}", b.written().await?);

        sqlx::raw_sql(&format!("DROP TRIGGER {name} ON audit_events"))
            .execute(&b.pool)
            .await?;
        let job = phrase_bindings::decide_with_delivery_for_token(
            &b.pool,
            b.kb,
            &b.sig,
            b.bound(&votes),
            b.audit(),
        )
        .await?
        .expect("written");
        anyhow::ensure!(b.written().await? == (1, 1, 1), "{:?}", b.written().await?);
        let (action, detail): (String, serde_json::Value) =
            sqlx::query_as("SELECT action, detail FROM audit_events WHERE kb_id = $1")
                .bind(b.kb)
                .fetch_one(&b.pool)
                .await?;
        anyhow::ensure!(
            action == "alignment.phrase_decided"
                && detail["job_id"] == json!(job)
                && detail["token_id"].is_string()
                && detail["phrase"] == "based in",
            "{detail}"
        );
        anyhow::Ok(())
    }
    .await;
    let _ = sqlx::raw_sql(&format!(
        "DROP TRIGGER IF EXISTS {name} ON audit_events; DROP FUNCTION IF EXISTS {name}();"
    ))
    .execute(&b.pool)
    .await;
    b.remove().await?;
    run
}

/// `İ` is lowered to `i̇` by Rust and, under a libc locale, to `i` or not at all by Postgres. A stored phrase went
/// through Postgres first, so the read has to as well
#[tokio::test]
async fn a_binding_is_found_by_its_phrase_as_the_statement_spelled_it() -> anyhow::Result<()> {
    let spelled = "İLGİLİ  Olan";
    let Some(b) = base(spelled).await? else {
        return Ok(());
    };
    let run = async {
        let votes = json!({});
        phrase_bindings::decide(&b.pool, b.kb, &b.sig, b.bound(&votes)).await?;
        for asked in [spelled, " İLGİLİ Olan "] {
            let (found, total) =
                phrase_bindings::find(&b.pool, b.kb, Some(asked), None, 10, 0).await?;
            anyhow::ensure!(
                total == 1 && found.len() == 1 && found[0].property.as_deref() == Some("based_in"),
                "{asked:?}: {total} {found:?}"
            );
        }
        anyhow::Ok(())
    }
    .await;
    b.remove().await?;
    run
}

#[tokio::test]
async fn a_property_is_found_by_its_key_in_its_own_base_only() -> anyhow::Result<()> {
    let Some(b) = base("based in").await? else {
        return Ok(());
    };
    let run = async {
        let found = utopia_store::ontology::relation_type_by_key(&b.pool, b.kb, "based_in").await?;
        anyhow::ensure!(found == Some((b.property, "eternal".into())), "{found:?}");
        for (kb, key) in [
            (b.kb, "Based_In"),
            (b.kb, "no_such"),
            (b.other_kb, "based_in"),
        ] {
            let found = utopia_store::ontology::relation_type_by_key(&b.pool, kb, key).await?;
            anyhow::ensure!(found.is_none(), "{key}: {found:?}");
        }
        anyhow::Ok(())
    }
    .await;
    b.remove().await?;
    run
}
