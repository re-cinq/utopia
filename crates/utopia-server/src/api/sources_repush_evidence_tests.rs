//! A re-push moves the evidence of what it did not change (RC-046): the statements and names its new version still states keep their one
//! evidence row, which moves onto the new version's chunk, so no new evidence row is written and no reattest is queued for them. A statement
//! the new version adds gets its evidence as before, and one it drops is closed as before (RC-006).
//! Walks the real flow: push, process, extract, resolve time, re-push, process, extract, resolve time.
use super::statements_tests::Fixture;
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use utopia_core::models::Proposer;
use utopia_store::documents;
use uuid::Uuid;

const KEPT: [&str; 2] = ["is based in", "visited"];
const DROPPED: &str = "grew up in";
const ADDED: &str = "works in";

fn statement(phrase: &str, object: &str) -> Value {
    // The first kept statement carries a role word, so the move of its role word is seen too
    let qualifiers = if phrase == KEPT[0] {
        json!({ "since": "spring" })
    } else {
        json!({})
    };
    json!([null, "Ada", phrase, object, null, qualifiers, null, null])
}

/// One version of the item: the two kept statements, then `third`
fn version(third: (&str, &str)) -> Value {
    json!({
        "external_id": "coverage-1",
        "doc_time": "2026-12-01T10:00:00Z",
        "e": [["Ada", "person", true], ["Port Ellen", "town", true], ["Oslo", "town", true]],
        "s": [
            statement(KEPT[0], "Port Ellen"),
            statement(KEPT[1], "Oslo"),
            statement(third.0, third.1),
        ],
        "n": []
    })
}

async fn push_and_extract(f: &Fixture, body: &Value, action: &str) -> anyhow::Result<Uuid> {
    let (status, reply) = f.push(f.source, &f.token, body).await?;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["action"], action);
    let doc = documents::find_by_external_key(&f.pool, f.source, "statements:coverage-1")
        .await?
        .expect("the push made a document under its identity");
    crate::pipeline::process_document(&f.state, doc.id).await?;
    crate::extraction::extract_document(&f.state, doc.id, Proposer::default()).await?;
    crate::time_resolution::resolve_document(&f.state, doc.id).await?;
    Ok(doc.id)
}

/// The live open statement `Ada <phrase>`
async fn statement_fact(f: &Fixture, phrase: &str) -> anyhow::Result<Uuid> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM facts WHERE kb_id = $1 AND layer = 'open' AND phrase = $2
            AND invalidated_at IS NULL AND valid_to IS NULL",
    )
    .bind(f.kb)
    .bind(phrase)
    .fetch_one(&f.pool)
    .await?)
}

/// The name facts of the item's three things
async fn name_facts(f: &Fixture) -> anyhow::Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT f.id FROM facts f JOIN relation_types r ON r.id = f.predicate_id
          WHERE f.kb_id = $1 AND r.builtin AND r.key = 'known_as' AND f.invalidated_at IS NULL
          ORDER BY f.id",
    )
    .bind(f.kb)
    .fetch_all(&f.pool)
    .await?)
}

/// `(rows in all, rows on a live chunk)` of the facts' evidence
async fn evidence_rows(f: &Fixture, facts: &[Uuid]) -> anyhow::Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE c.superseded_at IS NULL)
           FROM fact_evidence fe JOIN chunks c ON c.id = fe.chunk_id
          WHERE fe.fact_id = ANY($1)",
    )
    .bind(facts)
    .fetch_one(&f.pool)
    .await?)
}

/// What a statement says about its standing: `(live, valid_to, attested_from, attested_by)`
type Standing = (
    bool,
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
    Option<String>,
);

async fn standing(f: &Fixture, facts: &[Uuid]) -> anyhow::Result<Vec<Standing>> {
    Ok(sqlx::query_as(
        "SELECT invalidated_at IS NULL, valid_to, attested_from, attested_by
           FROM facts WHERE id = ANY($1) ORDER BY id",
    )
    .bind(facts)
    .fetch_all(&f.pool)
    .await?)
}

/// The `reattest_facts` tasks of the base that name any of the facts
async fn reattests_naming(f: &Fixture, facts: &[Uuid]) -> anyhow::Result<i64> {
    let ids: Vec<String> = facts.iter().map(Uuid::to_string).collect();
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM jobs
          WHERE kind = 'reattest_facts' AND payload->>'kb_id' = $1
            AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(payload->'fact_ids') AS named(fact)
                         WHERE named.fact = ANY($2))",
    )
    .bind(f.kb.to_string())
    .bind(&ids)
    .fetch_one(&f.pool)
    .await?)
}

/// The facts the second version keeps: its two unchanged statements and the names of its three things
struct Kept {
    doc: Uuid,
    statements: Vec<Uuid>,
    names: Vec<Uuid>,
    /// Evidence rows on the document after the first version
    first_rows: i64,
    /// The standing of the kept statements after the first version
    first_standing: Vec<Standing>,
}

impl Kept {
    fn all(&self) -> Vec<Uuid> {
        self.statements.iter().chain(&self.names).copied().collect()
    }
}

/// Pushes the first version (kept + dropped), then the second (kept + added)
async fn push_two_versions(f: &Fixture) -> anyhow::Result<Kept> {
    let doc = push_and_extract(f, &version((DROPPED, "Oslo")), "created").await?;
    let mut statements = Vec::new();
    for phrase in KEPT {
        statements.push(statement_fact(f, phrase).await?);
    }
    statements.sort();
    let names = name_facts(f).await?;
    let first_rows = document_evidence_rows(f, doc).await?;
    let first_standing = standing(f, &statements).await?;
    push_and_extract(f, &version((ADDED, "Port Ellen")), "updated").await?;
    Ok(Kept {
        doc,
        statements,
        names,
        first_rows,
        first_standing,
    })
}

async fn document_evidence_rows(f: &Fixture, doc: Uuid) -> anyhow::Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM fact_evidence WHERE document_id = $1")
            .bind(doc)
            .fetch_one(&f.pool)
            .await?,
    )
}

#[tokio::test]
async fn a_repush_writes_evidence_only_for_the_statement_it_added() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let kept = push_two_versions(&f).await?;

    let second_rows = document_evidence_rows(&f, kept.doc).await?;

    assert_eq!(
        (kept.first_rows, second_rows),
        (6, 8),
        "three statements and three names; then one row for the added statement, and the copy the dropped one's closed row takes (RC-006)"
    );
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_moves_the_evidence_of_what_it_kept_onto_its_new_chunk() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let kept = push_two_versions(&f).await?;

    let statements = evidence_rows(&f, &kept.statements).await?;
    let names = evidence_rows(&f, &kept.names).await?;

    assert_eq!(
        (statements, names),
        ((2, 2), (3, 3)),
        "one row per kept fact, on the live chunk"
    );
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_moves_the_role_word_of_a_statement_it_kept() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let kept = push_two_versions(&f).await?;
    let based_in = statement_fact(&f, KEPT[0]).await?;

    let role_words: (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE c.superseded_at IS NULL)
           FROM statement_qualifiers q JOIN chunks c ON c.id = q.chunk_id
          WHERE q.fact_id = $1 AND c.document_id = $2",
    )
    .bind(based_in)
    .bind(kept.doc)
    .fetch_one(&f.pool)
    .await?;

    assert_eq!(role_words, (1, 1));
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_queues_no_reattest_for_what_it_kept() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let kept = push_two_versions(&f).await?;

    let queued = reattests_naming(&f, &kept.all()).await?;

    assert_eq!(queued, 0);
    f.cleanup().await
}

#[tokio::test]
async fn what_a_repush_kept_stays_live_and_attested_as_before() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let kept = push_two_versions(&f).await?;

    let second_standing = standing(&f, &kept.statements).await?;

    assert!(
        kept.first_standing
            .iter()
            .all(|(live, to, from, _)| *live && to.is_none() && from.is_some()),
        "{:?}",
        kept.first_standing
    );
    assert_eq!(second_standing, kept.first_standing);
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_gives_its_new_statement_evidence_on_the_live_chunk() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    push_two_versions(&f).await?;
    let added = statement_fact(&f, ADDED).await?;

    let rows = evidence_rows(&f, &[added]).await?;

    assert_eq!(rows, (1, 1));
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_closes_the_statement_it_dropped_on_its_old_evidence() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let kept = push_two_versions(&f).await?;
    let first_ended: DateTime<Utc> = sqlx::query_scalar(
        "SELECT date_trunc('second', max(superseded_at), 'UTC') FROM chunks WHERE document_id = $1",
    )
    .bind(kept.doc)
    .fetch_one(&f.pool)
    .await?;

    let dropped: Vec<(Option<DateTime<Utc>>, i64, i64)> = sqlx::query_as(
        "SELECT f.valid_to,
                (SELECT count(*) FROM fact_evidence fe WHERE fe.fact_id = f.id),
                (SELECT count(*) FROM fact_evidence fe JOIN chunks c ON c.id = fe.chunk_id
                  WHERE fe.fact_id = f.id AND c.superseded_at IS NULL)
           FROM facts f WHERE f.kb_id = $1 AND f.layer = 'open' AND f.phrase = $2
            AND f.invalidated_at IS NULL",
    )
    .bind(f.kb)
    .bind(DROPPED)
    .fetch_all(&f.pool)
    .await?;

    assert_eq!(
        dropped,
        vec![(Some(first_ended), 1, 0)],
        "ended when its version was replaced, its one row left on the old chunk"
    );
    f.cleanup().await
}
