//! A re-push does only the work its new version changed (RC-047): the statements and names it carries over are moved in bulk, so the
//! statements and names handled one at a time are the new ones only, and `resolve_time` is not queued when no time word changed.
//! Walks the real flow: push, process, extract, re-push, process, extract.
use super::statements_tests::Fixture;
use crate::extraction_open::OpenWork;
use axum::http::StatusCode;
use serde_json::{json, Value};
use utopia_core::models::Proposer;
use utopia_store::documents;
use uuid::Uuid;

const ID: &str = "memory.test.ts";

/// A coverage item: the test covers files `0..files`; `when` gives the first statement a date
fn coverage(files: usize, when: Option<&str>) -> Value {
    coverage_of(&(0..files).collect::<Vec<_>>(), when)
}

/// A coverage item covering the files numbered `files`
fn coverage_of(files: &[usize], when: Option<&str>) -> Value {
    let mut e = vec![json!([ID, "test", true])];
    let mut s = Vec::new();
    for &i in files {
        let file = format!("src/file-{i}.ts");
        e.push(json!([file, "file", true]));
        let when = if i == 0 { when } else { None };
        s.push(json!([null, ID, "covers", file, null, {}, when, null]));
    }
    json!({ "external_id": ID, "doc_time": "2026-12-01T10:00:00Z", "e": e, "s": s, "n": [] })
}

async fn push_and_extract(
    f: &Fixture,
    body: &Value,
    action: &str,
) -> anyhow::Result<(Uuid, OpenWork)> {
    let doc = push_and_process(f, body, action).await?;
    let work = crate::extraction::extract_document_work(&f.state, doc, Proposer::default()).await?;
    Ok((doc, work))
}

/// The push and its processing, up to the extraction
async fn push_and_process(f: &Fixture, body: &Value, action: &str) -> anyhow::Result<Uuid> {
    let (status, reply) = f.push(f.source, &f.token, body).await?;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["action"], action);
    let doc = documents::find_by_external_key(&f.pool, f.source, &format!("statements:{ID}"))
        .await?
        .expect("the push made a document under its identity");
    sqlx::query("DELETE FROM jobs WHERE kind = 'resolve_time' AND payload->>'document_id' = $1")
        .bind(doc.id.to_string())
        .execute(&f.pool)
        .await?;
    crate::pipeline::process_document(&f.state, doc.id).await?;
    Ok(doc.id)
}

async fn resolve_time_queued(f: &Fixture, doc: Uuid) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM jobs WHERE kind = 'resolve_time' AND status = 'queued'
                          AND payload->>'document_id' = $1)",
    )
    .bind(doc.to_string())
    .fetch_one(&f.pool)
    .await?)
}

/// `(statement rows, name rows, entity memo rows)` on the live chunk of `doc`, and the evidence rows on its superseded chunks
async fn on_live_chunk(f: &Fixture, doc: Uuid) -> anyhow::Result<(i64, i64, i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT (SELECT count(*) FROM fact_evidence fe JOIN facts x ON x.id = fe.fact_id
                  WHERE fe.chunk_id = c.id AND x.layer = 'open'),
                (SELECT count(*) FROM fact_evidence fe JOIN facts x ON x.id = fe.fact_id
                  WHERE fe.chunk_id = c.id AND x.layer = 'typed'),
                (SELECT count(*) FROM pushed_entity_handles h WHERE h.chunk_id = c.id),
                (SELECT count(*) FROM fact_evidence fe JOIN chunks o ON o.id = fe.chunk_id
                  WHERE o.document_id = $1 AND o.superseded_at IS NOT NULL)
           FROM chunks c WHERE c.document_id = $1 AND c.superseded_at IS NULL",
    )
    .bind(doc)
    .fetch_one(&f.pool)
    .await?)
}

#[tokio::test]
async fn a_repush_of_113_statements_with_3_new_handles_only_the_3() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (_, first) = push_and_extract(&f, &coverage(110, None), "created").await?;

    let (_, second) = push_and_extract(&f, &coverage(113, None), "updated").await?;

    assert_eq!(
        (first.statements_written, first.names_recorded),
        (110, 111),
        "the first version writes everything"
    );
    assert_eq!(
        second,
        OpenWork {
            statements_written: 3,
            names_recorded: 3,
            time_to_resolve: false,
            resolve_time_queued: false,
            close_ran: false,
        }
    );
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_moved_in_bulk_leaves_every_row_on_the_new_chunk() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    push_and_extract(&f, &coverage(110, None), "created").await?;
    let (doc, _) = push_and_extract(&f, &coverage(113, None), "updated").await?;
    // A third version carries over from the second, which only works if the second remembered all it carried
    push_and_extract(&f, &coverage(114, None), "updated").await?;

    let rows = on_live_chunk(&f, doc).await?;

    assert_eq!(
        rows,
        (114, 115, 115, 0),
        "a statement and a name row per thing, every thing remembered, nothing left behind"
    );
    f.cleanup().await
}

#[tokio::test]
async fn a_first_push_queues_resolve_time() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (doc, work) = push_and_extract(&f, &coverage(3, None), "created").await?;

    assert_eq!(
        (
            work.resolve_time_queued,
            resolve_time_queued(&f, doc).await?
        ),
        (true, true)
    );
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_whose_time_words_did_not_change_queues_no_resolve_time() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (doc, _) = push_and_extract(&f, &coverage(3, Some("2019-05-01")), "created").await?;
    crate::time_resolution::resolve_document(&f.state, doc).await?;

    push_and_extract(&f, &coverage(4, Some("2019-05-01")), "updated").await?;

    let (valid_from, read_on_live_chunk): (Option<chrono::DateTime<chrono::Utc>>, i64) =
        sqlx::query_as(
            "SELECT f.valid_from,
                    (SELECT count(*) FROM time_mentions m JOIN chunks c ON c.id = m.chunk_id
                      WHERE m.fact_id = f.id AND c.superseded_at IS NULL AND m.grade = 'A')
               FROM facts f WHERE f.kb_id = $1 AND f.layer = 'open' AND f.phrase = 'covers'
                AND f.invalidated_at IS NULL AND f.valid_from IS NOT NULL",
        )
        .bind(f.kb)
        .fetch_one(&f.pool)
        .await?;
    assert_eq!(
        (
            resolve_time_queued(&f, doc).await?,
            valid_from.map(|at| at.date_naive().to_string()),
            read_on_live_chunk
        ),
        (false, Some("2019-05-01".to_string()), 1),
        "the dated statement keeps its date, and its mention moved with its reading"
    );
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_with_a_new_time_word_queues_resolve_time() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (doc, _) = push_and_extract(&f, &coverage(3, None), "created").await?;
    crate::time_resolution::resolve_document(&f.state, doc).await?;

    let (_, work) = push_and_extract(&f, &coverage(3, Some("2019-05-01")), "updated").await?;

    assert_eq!(
        (work.time_to_resolve, resolve_time_queued(&f, doc).await?),
        (true, true)
    );
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_whose_carried_time_word_was_not_resolved_queues_resolve_time(
) -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    // The first version's time word is never read: its mention has no reading to carry over
    let (doc, _) = push_and_extract(&f, &coverage(3, Some("2019-05-01")), "created").await?;

    let (_, work) = push_and_extract(&f, &coverage(4, Some("2019-05-01")), "updated").await?;

    assert_eq!(
        (work.time_to_resolve, resolve_time_queued(&f, doc).await?),
        (true, true)
    );
    f.cleanup().await
}

/// The live `covers` statements of the base that have no end
async fn stated_without_an_end(f: &Fixture) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM facts
          WHERE kb_id = $1 AND layer = 'open' AND phrase = 'covers'
            AND invalidated_at IS NULL AND valid_to IS NULL",
    )
    .bind(f.kb)
    .fetch_one(&f.pool)
    .await?)
}

#[tokio::test]
async fn a_repush_that_only_adds_statements_runs_no_close() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (_, first) = push_and_extract(&f, &coverage(3, None), "created").await?;

    let (_, second) = push_and_extract(&f, &coverage(4, None), "updated").await?;

    assert_eq!(
        (
            first.close_ran,
            second.close_ran,
            stated_without_an_end(&f).await?
        ),
        (true, false, 4),
        "a first push closes as before; a version that drops nothing has nothing to close"
    );
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_that_drops_a_statement_closes_it() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    push_and_extract(&f, &coverage(3, None), "created").await?;

    let (_, second) = push_and_extract(&f, &coverage(2, None), "updated").await?;

    assert_eq!(
        (second.close_ran, stated_without_an_end(&f).await?),
        (true, 2),
        "the statement the new version no longer states is closed"
    );
    f.cleanup().await
}

/// The live `covers` statement of `file`
async fn covers(f: &Fixture, file: &str) -> anyhow::Result<Uuid> {
    Ok(sqlx::query_scalar(
        "SELECT f.id FROM facts f JOIN entities o ON o.id = f.object_id
          WHERE f.kb_id = $1 AND f.layer = 'open' AND f.phrase = 'covers'
            AND f.invalidated_at IS NULL AND o.canonical_name = $2",
    )
    .bind(f.kb)
    .bind(file)
    .fetch_one(&f.pool)
    .await?)
}

#[tokio::test]
async fn a_repush_after_a_version_whose_close_failed_closes_what_that_version_dropped(
) -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    push_and_extract(&f, &coverage(3, None), "created").await?;
    let dropped = covers(&f, "src/file-2.ts").await?;
    // The second version drops it, but its close fails after the version was written: another transaction holds the statement,
    // and the close's connection is cut while it waits
    let doc = push_and_process(&f, &coverage(2, None), "updated").await?;
    let mut holder = f.pool.begin().await?;
    sqlx::query("SELECT 1 FROM facts WHERE id = $1 FOR UPDATE")
        .bind(dropped)
        .execute(&mut *holder)
        .await?;
    let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await?;
    let state = f.state.clone();
    let second = tokio::spawn(async move {
        crate::extraction::extract_document_work(&state, doc, Proposer::default()).await
    });
    let mut waiting = None;
    for _ in 0..200 {
        waiting = sqlx::query_scalar::<_, i32>(
            "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) LIMIT 1",
        )
        .bind(holder_pid)
        .fetch_optional(&f.pool)
        .await?;
        if waiting.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let waiting = waiting.expect("the close waits for the statement");
    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(waiting)
        .execute(&f.pool)
        .await?;
    assert!(second.await?.is_err(), "the second version's close failed");
    holder.rollback().await?;
    assert_eq!(
        stated_without_an_end(&f).await?,
        3,
        "the dropped statement is still open"
    );

    // The third version keeps what the second stated and adds a file: it drops nothing of its previous version
    let (_, third) = push_and_extract(&f, &coverage_of(&[0, 1, 3], None), "updated").await?;

    assert_eq!(
        (third.close_ran, stated_without_an_end(&f).await?),
        (true, 3),
        "the third version closes what the second dropped"
    );
    f.cleanup().await
}

#[tokio::test]
async fn a_repush_whose_carried_statement_was_voided_still_closes() -> anyhow::Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    push_and_extract(&f, &coverage(3, None), "created").await?;
    let rejected = covers(&f, "src/file-0.ts").await?;
    utopia_store::graph::reject_fact(&f.pool, f.kb, rejected).await?;

    let (_, second) = push_and_extract(&f, &coverage(4, None), "updated").await?;

    assert!(
        second.close_ran,
        "a remembered statement that is no longer live is not carried, so the close looks"
    );
    f.cleanup().await
}
