//! A source writes machine-made edges as typed facts, one whole set per request (RC-055).
//!
//! `PUT /sources/{source_id}/edge-sets` and `DELETE /sources/{source_id}/edge-sets?set=` run under the
//! source's own push key, as the statements push does; `GET /kbs/{kb}/sources/{source_id}/edges?name=` is a
//! reader's read. The rules live in `utopia_store::edge_sets`; here are the door, the key and the shapes.
//!
//! A write records no sync run and queues no job. A full import is one request per set (for coverage:
//! one per pair of test file and covered file), and a run row plus a source-row update per request would
//! put the source row back under the load RC-013 took off it.

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;
use utopia_core::models::Source;
use utopia_core::AppError;
#[cfg(test)]
use utopia_store::edge_sets::MAX_REF_BYTES;
use utopia_store::edge_sets::{self, Edge, EdgePage, Written, MAX_BYTES};
use uuid::Uuid;

use super::documents_routes::require_reader_kb;
use crate::auth::SessionOrToken;
use crate::error::ApiResult;
use crate::state::AppState;

/// The body of a write: one whole set.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EdgeSetBody {
    set: String,
    revision: String,
    edges: Vec<Edge>,
}

/// The source behind the key. Only a `statements` source whose names are identities takes edge sets; any
/// other is `404`, as a source that does not exist is. The key is checked after that, so a wrong key on a
/// real source is `401`, the same answers the statements push gives.
async fn source_by_push_key(
    state: &AppState,
    source_id: Uuid,
    headers: &HeaderMap,
) -> ApiResult<Source> {
    let source = utopia_store::sources::get(&state.pool, source_id).await?;
    if !source.names_are_identities() {
        return Err(AppError::NotFound.into());
    }
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(AppError::Unauthorized)?;
    if !super::sources_routes::push_key_matches(source.ingest_token.as_deref(), token) {
        return Err(AppError::Unauthorized.into());
    }
    Ok(source)
}

/// The door of a write, before the database: the byte bound and the shape. A body over the bound is
/// refused whole (`422 payload_too_large`), never cut.
fn parse_body(raw: &[u8]) -> Result<EdgeSetBody, AppError> {
    if raw.len() > MAX_BYTES {
        return Err(AppError::invalid(
            "payload_too_large",
            format!(
                "The body is {} bytes; the limit is {MAX_BYTES}. Split the data into more set keys",
                raw.len()
            ),
        ));
    }
    let body: EdgeSetBody = serde_json::from_slice(raw)
        .map_err(|e| AppError::invalid_detail("bad_payload", "Invalid edge set", e.to_string()))?;
    edge_sets::validate(&body.set, &body.revision, &body.edges)?;
    Ok(body)
}

/// Replace one whole set of the source (RC-055). Answers `created`, `updated`, `unchanged`, or `deleted`
/// for a set written with no edges.
pub async fn put(
    State(state): State<AppState>,
    Path(source_id): Path<Uuid>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> ApiResult<Json<Written>> {
    let source = source_by_push_key(&state, source_id, &headers).await?;
    let body = parse_body(&bytes)?;
    let written =
        edge_sets::write(&state.pool, &source, &body.set, &body.revision, &body.edges).await?;
    Ok(Json(written))
}

#[derive(Deserialize)]
pub struct SetQuery {
    set: String,
}

/// Delete one set of the source: the same as writing it with no edges. The set key holds `/`, so it is a
/// query parameter, as the read by external id takes its id.
pub async fn delete(
    State(state): State<AppState>,
    Path(source_id): Path<Uuid>,
    headers: HeaderMap,
    Query(query): Query<SetQuery>,
) -> ApiResult<Json<Written>> {
    let source = source_by_push_key(&state, source_id, &headers).await?;
    if query.set.trim().is_empty() {
        return Err(AppError::invalid("missing_field", "set is required").into());
    }
    Ok(Json(
        edge_sets::delete(&state.pool, source.id, &query.set).await?,
    ))
}

#[derive(Deserialize)]
pub struct EdgesQuery {
    name: String,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

/// Every live edge of the source that touches the entity of this name at either end (RC-055), with both
/// ranges and the set key. The reader rule of the neighbours read (RC-043), on the interactive pool.
pub async fn by_name(
    State(state): State<AppState>,
    reader: SessionOrToken,
    Path((kb_id, source_id)): Path<(Uuid, Uuid)>,
    Query(query): Query<EdgesQuery>,
) -> ApiResult<Json<EdgePage>> {
    let state = state.for_interactive_reads();
    require_reader_kb(&state, &reader, kb_id).await?;
    let source = super::sources_routes::source_in_kb(&state, kb_id, source_id).await?;
    let after = match query.after.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(cursor) => Some(cursor.parse::<i64>().map_err(|_| {
            AppError::invalid("bad_cursor", "after is the next value of the page before")
        })?),
    };
    let page = edge_sets::read_by_name(
        &state.pool,
        kb_id,
        source.id,
        &query.name,
        after,
        query.limit.unwrap_or(edge_sets::READ_PAGE),
    )
    .await?;
    Ok(Json(page))
}

#[cfg(test)]
#[path = "edge_sets_routes_tests.rs"]
mod tests;
