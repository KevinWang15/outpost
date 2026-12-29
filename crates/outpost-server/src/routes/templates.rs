//! Account-scoped reusable session template CRUD (`/api/templates`).

use crate::app::{respond, AppState};
use crate::auth::Owner;
use crate::error::{ServerError, ServerResult};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use axum::Json;
use outpost_protocol::template::{SessionTemplate, SessionTemplateInput};
use outpost_protocol::validate::is_uuid_lower;

pub(super) fn routes() -> super::Routes {
    vec![
        ("/api/templates", get(list_templates).post(create_template)),
        (
            "/api/templates/{template_id}",
            get(get_template)
                .patch(update_template)
                .put(update_template)
                .delete(delete_template),
        ),
    ]
}

async fn list_templates(State(state): State<AppState>, owner: Owner) -> Response {
    let res: ServerResult<Json<Vec<SessionTemplate>>> = async {
        let items = state.deployment.db.list_session_templates(owner.user_id).await?;
        Ok(Json(items))
    }
    .await;
    respond(&state, res)
}

async fn get_template(
    State(state): State<AppState>,
    owner: Owner,
    Path(template_id): Path<String>,
) -> Response {
    let res: ServerResult<Json<SessionTemplate>> = async {
        if !is_uuid_lower(&template_id) {
            return Err(ServerError::not_found("Template not found."));
        }
        let item = state
            .deployment
            .db
            .get_session_template(owner.user_id, template_id)
            .await?
            .ok_or_else(|| ServerError::not_found("Template not found."))?;
        Ok(Json(item))
    }
    .await;
    respond(&state, res)
}

async fn create_template(
    State(state): State<AppState>,
    owner: Owner,
    Json(input): Json<SessionTemplateInput>,
) -> Response {
    let res: ServerResult<(StatusCode, Json<SessionTemplate>)> = async {
        let saved = state
            .deployment
            .db
            .create_session_template(owner.user_id, input)
            .await?;
        Ok((StatusCode::CREATED, Json(saved)))
    }
    .await;
    respond(&state, res)
}

async fn update_template(
    State(state): State<AppState>,
    owner: Owner,
    Path(template_id): Path<String>,
    Json(input): Json<SessionTemplateInput>,
) -> Response {
    let res: ServerResult<Json<SessionTemplate>> = async {
        if !is_uuid_lower(&template_id) {
            return Err(ServerError::not_found("Template not found."));
        }
        let saved = state
            .deployment
            .db
            .update_session_template(owner.user_id, template_id, input)
            .await?;
        Ok(Json(saved))
    }
    .await;
    respond(&state, res)
}

async fn delete_template(
    State(state): State<AppState>,
    owner: Owner,
    Path(template_id): Path<String>,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        if !is_uuid_lower(&template_id) {
            return Err(ServerError::not_found("Template not found."));
        }
        state
            .deployment
            .db
            .delete_session_template(owner.user_id, template_id)
            .await?;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, res)
}
