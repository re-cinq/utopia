//! The glossary of a base: what speech-to-text mishears, listed, saved and removed over HTTP (RC-069).

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use utopia_core::models::Role;
use utopia_extract::GlossaryEntry;
use utopia_store::glossary::GlossaryTerm;
use uuid::Uuid;

use super::graph_routes::require_kb;
use crate::auth::AuthUser;
use crate::error::ApiResult;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct GlossaryBody {
    term: String,
    note: String,
    heard_as: Vec<String>,
}

#[derive(Serialize)]
pub struct GlossaryItem {
    id: Uuid,
    term: String,
    note: String,
    heard_as: Vec<String>,
}

impl From<GlossaryTerm> for GlossaryItem {
    fn from(GlossaryTerm { id, entry }: GlossaryTerm) -> Self {
        Self {
            id,
            term: entry.term,
            note: entry.note,
            heard_as: entry.heard_as,
        }
    }
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(kb_id): Path<Uuid>,
) -> ApiResult<Json<Vec<GlossaryItem>>> {
    require_kb(&state, &user, kb_id, Role::Viewer).await?;
    let terms = utopia_store::glossary::list_terms(&state.pool, kb_id).await?;
    Ok(Json(terms.into_iter().map(GlossaryItem::from).collect()))
}

pub async fn save(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(kb_id): Path<Uuid>,
    Json(body): Json<GlossaryBody>,
) -> ApiResult<Json<GlossaryItem>> {
    require_kb(&state, &user, kb_id, Role::Editor).await?;
    let entry = GlossaryEntry {
        term: body.term,
        note: body.note,
        heard_as: body.heard_as,
    };
    let id = utopia_store::glossary::save(&state.pool, kb_id, &entry).await?;
    Ok(Json(GlossaryTerm { id, entry }.into()))
}

pub async fn remove(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path((kb_id, term_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    require_kb(&state, &user, kb_id, Role::Editor).await?;
    utopia_store::glossary::delete(&state.pool, kb_id, term_id).await?;
    Ok(StatusCode::NO_CONTENT)
}
