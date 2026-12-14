//! Workspace targets, environment, software inspection/installations, and 6-target installer downloads.

use crate::activity_bus::LogInput;
use crate::app::{respond, AppState};
use crate::auth::Owner;
use crate::error::{ServerError, ServerResult};
use crate::machine_assets::{machine_installer_sh, windows_machine_installer_ps1};
use crate::sessions::{available_machine_methods, inspect_target_software};
use crate::signed::now_iso;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::{delete, get};
use axum::{Json, Router};
use outpost_protocol::logs::{LogDetailValue, LogKind};
use outpost_protocol::target::{Environment, InstallationInput, Target, TargetInput, TargetUpdate};
use serde_json::{json, Value};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

pub(super) fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/health", get(|| async { Json(json!({ "status": "ok" })) }))
        .route("/api/install/machine.sh", get(get_machine_sh))
        .route("/api/install/machine.ps1", get(get_machine_ps1))
        .route("/api/install/{platform}/binary", get(get_platform_binary))
        .route("/api/install/{platform}/sha256", get(get_platform_sha256))
}

pub(super) fn routes() -> super::Routes {
    vec![
        ("/api/account/ssh-key", get(get_ssh_key)),
        ("/api/environment", get(get_environment)),
        ("/api/targets", get(list_targets).post(add_target)),
        ("/api/targets/{target_id}", axum::routing::patch(edit_target).delete(delete_target)),
        ("/api/targets/{target_id}/software", get(get_software)),
        (
            "/api/targets/{target_id}/installations",
            get(list_installations)
                .post(start_installation)
                .delete(dismiss_failed_installations),
        ),
        (
            "/api/targets/{target_id}/installations/{installation_id}",
            delete(dismiss_one_installation),
        ),
        (
            "/api/targets/{target_id}/installations/{installation_id}/events",
            get(stream_installation_events),
        ),
    ]
}

async fn get_machine_sh() -> Response {
    let mut resp = Response::new(Body::from(machine_installer_sh()));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/x-shellscript; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"machine.sh\""),
    );
    resp
}

async fn get_machine_ps1() -> Response {
    let mut resp = Response::new(Body::from(windows_machine_installer_ps1()));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"machine.ps1\""),
    );
    resp
}

async fn get_platform_binary(
    State(state): State<AppState>,
    Path(platform): Path<String>,
) -> Response {
    let res: ServerResult<Response> = async {
        let asset = state.assets.service(&platform).await?;
        let file = tokio::fs::File::open(&asset.path).await?;
        let body = Body::from_stream(ReaderStream::with_capacity(file, 64 * 1024));
        let mut resp = Response::new(body);
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        Ok(resp)
    }
    .await;
    respond(&state, res)
}

async fn get_platform_sha256(
    State(state): State<AppState>,
    Path(platform): Path<String>,
) -> Response {
    let res: ServerResult<Response> = async {
        let asset = state.assets.service(&platform).await?;
        let mut resp = Response::new(Body::from(format!("{}\n", asset.sha256)));
        resp.headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        Ok(resp)
    }
    .await;
    respond(&state, res)
}

async fn get_environment(State(state): State<AppState>, owner: Owner) -> Response {
    let res: ServerResult<Json<Environment>> = async {
        let existing = state.deployment.db.list_targets(owner.user_id).await?;
        let methods = available_machine_methods(state.deployment.local_targets(), &existing).await;
        Ok(Json(Environment { mode: state.deployment.mode(), methods }))
    }
    .await;
    respond(&state, res)
}

async fn get_ssh_key(State(state): State<AppState>, owner: Owner) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let hosted =
            state.deployment.hosted().ok_or_else(|| ServerError::not_found("Not found"))?;
        let key = hosted.ssh_keys.public_key(&owner.user_id).await?;
        Ok(Json(serde_json::to_value(key)?))
    }
    .await;
    respond(&state, res)
}

async fn list_targets(State(state): State<AppState>, owner: Owner) -> Response {
    respond(
        &state,
        state
            .deployment
            .db
            .list_targets(owner.user_id)
            .await
            .map(|targets| (axum::Extension(super::ResultCount(targets.len())), Json(targets))),
    )
}

async fn add_target(
    State(state): State<AppState>,
    owner: Owner,
    Json(input): Json<TargetInput>,
) -> Response {
    let res: ServerResult<(StatusCode, Json<Target>)> = async {
        input.validate()?;
        let id = Uuid::new_v4().to_string();
        let created_at = now_iso();
        let target = match input {
            TargetInput::Ssh { name, host, user, port, jump, identity_file } => Target::Ssh {
                id,
                name: name.trim().to_owned(),
                created_at,
                environment: None,
                host,
                user,
                port,
                jump,
                identity_file,
            },
            TargetInput::Local { name } => Target::Local {
                id,
                name: name.trim().to_owned(),
                created_at,
                environment: None,
            },
            TargetInput::Wsl { name, distro, user } => Target::Wsl {
                id,
                name: name.trim().to_owned(),
                created_at,
                environment: None,
                distro,
                user,
            },
            TargetInput::Outbound { name } => Target::Outbound {
                id,
                name: name.trim().to_owned(),
                created_at,
                environment: None,
            },
        };
        state.deployment.check_target_policy(&target)?;
        let added = state
            .deployment
            .db
            .add_target(owner.user_id.clone(), target)
            .await?;

        let address = match &added {
            Target::Ssh { user, host, .. } => format!("{user}@{host}"),
            Target::Wsl { distro, user: Some(u), .. } => format!("{u} in WSL ({distro})"),
            Target::Wsl { distro, user: None, .. } => format!("WSL · {distro}"),
            Target::Local { .. } => "This computer".into(),
            Target::Outbound { .. } => "Run setup on the machine".into(),
        };
        state.activity.record(
            &owner,
            LogInput::info(LogKind::Machine, "added", format!("{} was added", added.name()))
                .machine(added.id(), added.name())
                .detail("address", LogDetailValue::String(address)),
        );
        if !matches!(added, Target::Outbound { .. }) {
            let ctx = state.resolve(&owner, added.id()).await?;
            let _ = state.installations.start(ctx, None).await?;
        }
        Ok((StatusCode::CREATED, Json(added)))
    }
    .await;
    respond(&state, res)
}

async fn edit_target(
    State(state): State<AppState>,
    owner: Owner,
    Path(target_id): Path<String>,
    Json(body): Json<TargetUpdate>,
) -> Response {
    let res: ServerResult<Json<Target>> = async {
        body.validate()?;
        let ctx = state.resolve(&owner, &target_id).await?;
        let edited = state
            .deployment
            .db
            .rename_target(
                ctx.owner.user_id.clone(),
                ctx.target.id().to_owned(),
                body.name.trim().to_owned(),
            )
            .await?;
        state.activity.record(
            &ctx.owner,
            LogInput::info(LogKind::Machine, "edited", format!("{} was edited", edited.name()))
                .machine(edited.id(), edited.name()),
        );
        Ok(Json(edited))
    }
    .await;
    respond(&state, res)
}

async fn delete_target(
    State(state): State<AppState>,
    owner: Owner,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        let db = state.deployment.db.clone();
        let uid = ctx.owner.user_id.clone();
        let tid = ctx.target.id().to_owned();
        state
            .installations
            .remove_target(&ctx.owner, &tid, || async { db.remove_target(uid, tid.clone()).await })
            .await?;
        if matches!(ctx.target, Target::Outbound { .. }) {
            crate::routes::enrollment::forget_enrollment(&state, ctx.target.id()).await?;
        }
        state.broker.close_target(&ctx.owner, ctx.target.id(), None);
        state.machines.forget(&ctx.owner, ctx.target.id());
        state
            .current_hooks()
            .on_target_removed(ctx.owner.clone(), ctx.target.id().to_owned())
            .await;
        state.activity.record(
            &ctx.owner,
            LogInput::info(
                LogKind::Machine,
                "removed",
                format!("{} was removed", ctx.target.name()),
            )
            .machine(ctx.target.id(), ctx.target.name()),
        );
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, res)
}

async fn get_software(
    State(state): State<AppState>,
    owner: Owner,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        let report = inspect_target_software(
            &state.software,
            |o| state.is_owner_active(o),
            &ctx,
            None,
        )
        .await?;
        Ok(Json(serde_json::to_value(report)?))
    }
    .await;
    respond(&state, res)
}

async fn start_installation(
    State(state): State<AppState>,
    owner: Owner,
    Path(target_id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let res: ServerResult<(StatusCode, Json<Value>)> = async {
        let requested = if body.is_empty() {
            None
        } else {
            let input: InstallationInput = serde_json::from_slice(&body)
                .map_err(|_| ServerError::bad_request("Invalid software installation request."))?;
            input.validate()?;
            input.software
        };
        let ctx = state.resolve(&owner, &target_id).await?;
        let inst = state.installations.start(ctx, requested).await?;
        Ok((StatusCode::ACCEPTED, Json(serde_json::to_value(inst)?)))
    }
    .await;
    respond(&state, res)
}

async fn list_installations(
    State(state): State<AppState>,
    owner: Owner,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        Ok(Json(json!({
            "installation": state.installations.latest(&ctx.owner, ctx.target.id()),
            "installations": state.installations.list(&ctx.owner, ctx.target.id()),
        })))
    }
    .await;
    respond(&state, res)
}

async fn dismiss_failed_installations(
    State(state): State<AppState>,
    owner: Owner,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        state.installations.dismiss(&ctx.owner, ctx.target.id(), None).await?;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, res)
}

async fn dismiss_one_installation(
    State(state): State<AppState>,
    owner: Owner,
    Path((target_id, installation_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        state
            .installations
            .dismiss(&ctx.owner, ctx.target.id(), Some(&installation_id))
            .await?;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, res)
}

async fn stream_installation_events(
    State(state): State<AppState>,
    owner: Owner,
    Path((target_id, installation_id)): Path<(String, String)>,
) -> Response {
    let res: ServerResult<Response> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        let stream = state
            .installations
            .events(&ctx.owner, ctx.target.id(), &installation_id)?;
        let mut resp = Response::new(Body::from_stream(stream));
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
        );
        resp.headers_mut()
            .insert("x-accel-buffering", HeaderValue::from_static("no"));
        Ok(resp)
    }
    .await;
    respond(&state, res)
}
