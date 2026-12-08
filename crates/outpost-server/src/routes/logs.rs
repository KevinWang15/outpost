//! Native Activity Log REST + SSE routes (`/api/logs/*`) and Webhooks CRUD (`/api/webhooks*`).

use crate::activity_bus::{kind_str, parse_kind, parse_level, ActivityFilter, LogInput};
use crate::app::{respond, AppState};
use crate::error::{ServerError, ServerResult};
use crate::signed::now_iso;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::stream::Stream;
use outpost_protocol::logs::{LogDetailValue, LogEvent, LogKind, LogLevel, WebhookInput};
use outpost_protocol::validate::is_uuid_lower;
use serde_json::json;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/logs/events", get(query_log_events))
        .route("/api/logs/stream", get(stream_log_events))
        .route("/api/logs/kinds", get(list_log_kinds))
        .route("/api/webhooks", get(list_webhooks).post(create_webhook))
        .route(
            "/api/webhooks/{webhook_id}",
            put(update_webhook).delete(delete_webhook),
        )
        .route("/api/webhooks/{webhook_id}/test", post(test_webhook))
}

fn parse_filter(raw_query: Option<&str>) -> ActivityFilter {
    let mut filter = ActivityFilter { limit: 100, ..Default::default() };
    let Some(raw) = raw_query else {
        return filter;
    };
    for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
        let key = k.as_ref();
        let val = v.as_ref();
        match key {
            "q" | "text" => {
                if !val.trim().is_empty() {
                    filter.q = Some(val.trim().to_owned());
                }
            }
            "level" => {
                if let Some(l) = parse_level(val)
                    && !filter.levels.contains(&l)
                {
                    filter.levels.push(l);
                }
            }
            "kind" => {
                if let Some(k) = parse_kind(val)
                    && !filter.kinds.contains(&k)
                {
                    filter.kinds.push(k);
                }
            }
            "machineId" | "machine_id" => {
                if !val.is_empty() {
                    filter.machine_id = Some(val.to_owned());
                }
            }
            "sessionId" | "session_id" => {
                if !val.is_empty() {
                    filter.session_id = Some(val.to_owned());
                }
            }
            "beforeSeq" | "before_seq" => {
                if let Ok(n) = val.parse::<i64>() {
                    filter.before_seq = Some(n);
                }
            }
            "afterSeq" | "after_seq" => {
                if let Ok(n) = val.parse::<i64>() {
                    filter.after_seq = Some(n);
                }
            }
            "limit" => {
                if let Ok(n) = val.parse::<u32>() {
                    filter.limit = n.clamp(1, 500);
                }
            }
            other if other.starts_with("field.") && other.len() > 6 => {
                filter
                    .fields
                    .push((other[6..].to_owned(), val.to_owned()));
            }
            _ => {}
        }
    }
    filter
}

async fn query_log_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = state.deployment.owner_from_headers(&headers).await?;
        let filter = parse_filter(raw_query.as_deref());
        let page = state.activity.query(&owner.user_id, filter).await?;
        Ok(Json(page).into_response())
    }
    .await;
    respond(&state, res)
}

async fn stream_log_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let owner = match state.deployment.owner_from_headers(&headers).await {
        Ok(o) => o,
        Err(e) => return e.into_response_for_mode(state.deployment.mode()),
    };
    let filter = parse_filter(raw_query.as_deref());
    let mut rx = state.activity.subscribe(&owner.user_id);
    let shutdown = state.shutdown.clone();
    let (tx, out_rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(64);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                item = rx.recv() => match item {
                    Ok(ev) if filter.matches_event(&ev) => {
                        let id = ev
                            .seq
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| ev.id.clone());
                        let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_owned());
                        if tx
                            .send(Ok(Event::default().id(id).event("log").data(data)))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });

    let stream = ReceiverStream::new(out_rx);
    let boxed: std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>> =
        Box::pin(stream);
    Sse::new(boxed)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping"))
        .into_response()
}

async fn list_log_kinds(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let res: ServerResult<Response> = async {
        let _owner = state.deployment.owner_from_headers(&headers).await?;
        let kinds: Vec<_> = LogKind::ALL
            .iter()
            .map(|&k| json!({ "id": kind_str(k), "label": k.label() }))
            .collect();
        Ok(Json(kinds).into_response())
    }
    .await;
    respond(&state, res)
}

fn require_webhook_id(id: &str) -> ServerResult<&str> {
    if !is_uuid_lower(id) {
        return Err(ServerError::bad_request("Invalid webhook ID."));
    }
    Ok(id)
}

async fn list_webhooks(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let res: ServerResult<Response> = async {
        let owner = state.deployment.owner_from_headers(&headers).await?;
        let list = state.webhooks.list(&owner).await?;
        Ok(Json(list).into_response())
    }
    .await;
    respond(&state, res)
}

async fn create_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<WebhookInput>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = state.deployment.owner_from_headers(&headers).await?;
        let webhook = state.webhooks.create(&owner, input).await?;
        state.activity.record(
            &owner,
            LogInput::info(
                LogKind::Webhook,
                "created",
                format!("Webhook {} was created", webhook.name),
            )
            .detail("webhook", LogDetailValue::String(webhook.name.clone())),
        );
        Ok((StatusCode::CREATED, Json(webhook)).into_response())
    }
    .await;
    respond(&state, res)
}

async fn update_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(webhook_id): Path<String>,
    Json(input): Json<WebhookInput>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = state.deployment.owner_from_headers(&headers).await?;
        require_webhook_id(&webhook_id)?;
        let webhook = state.webhooks.update(&owner, &webhook_id, input).await?;
        let verb = if webhook.enabled {
            "edited"
        } else {
            "edited and is paused"
        };
        state.activity.record(
            &owner,
            LogInput::info(
                LogKind::Webhook,
                "edited",
                format!("Webhook {} was {verb}", webhook.name),
            )
            .detail("webhook", LogDetailValue::String(webhook.name.clone())),
        );
        Ok(Json(webhook).into_response())
    }
    .await;
    respond(&state, res)
}

async fn delete_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(webhook_id): Path<String>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = state.deployment.owner_from_headers(&headers).await?;
        require_webhook_id(&webhook_id)?;
        state.webhooks.remove(&owner, &webhook_id).await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    respond(&state, res)
}

async fn test_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(webhook_id): Path<String>,
) -> Response {
    let res: ServerResult<Response> = async {
        let owner = state.deployment.owner_from_headers(&headers).await?;
        require_webhook_id(&webhook_id)?;
        let event = LogEvent {
            seq: None,
            id: Uuid::new_v4().to_string(),
            time: now_iso(),
            level: LogLevel::Info,
            kind: LogKind::Webhook,
            event_type: "test".into(),
            message: "A test event from Outpost".into(),
            machine: None,
            session: None,
            details: BTreeMap::new(),
        };
        let delivery = state.webhooks.test(&owner, &webhook_id, event).await?;
        Ok(Json(delivery).into_response())
    }
    .await;
    respond(&state, res)
}
