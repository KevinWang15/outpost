//! A browser can reconnect to the same machine upload for a short time.
//! Only the workspace server holds the stream and its offset. The Gateway
//! authenticates and journals each ordinary HTTP request independently.
use crate::{
    app::{AppState, respond},
    auth::Owner,
    error::{ServerError, ServerResult},
    rate_limit::{TransferLimiter, TransferPermit},
    sessions::FileUpload,
};
use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::{post, put},
};
use futures_util::StreamExt;
use outpost_protocol::{
    files::{MAX_UPLOAD_BYTES, is_valid_session_file_name},
    machine::TerminalUpload,
    validate::{is_absolute_machine_path, is_uuid_lower},
};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{sync::Mutex as AsyncMutex, time::Instant};
use uuid::Uuid;

const IDLE: Duration = Duration::from_secs(120);

pub(super) fn routes() -> super::Routes {
    vec![
        ("/api/targets/{target_id}/sessions/{session_id}/uploads", post(start)),
        ("/api/targets/{target_id}/sessions/{session_id}/uploads/{id}", put(write).delete(cancel)),
    ]
}

type Key = (Owner, String, String, String);

pub(crate) struct Uploads {
    slots: Mutex<HashMap<Key, Arc<AsyncMutex<Upload>>>>,
    limit: TransferLimiter,
}

impl Uploads {
    pub fn new() -> Arc<Self> {
        let store = Arc::new(Self {
            slots: Mutex::default(),
            limit: TransferLimiter::new(4, 64, "Too many uploads in progress."),
        });
        let weak = Arc::downgrade(&store);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                let Some(store) = weak.upgrade() else { return };
                store.slots.lock().retain(|_, slot| match slot.try_lock() {
                    Ok(upload) => upload.last.elapsed() < IDLE,
                    Err(_) => true,
                });
            }
        });
        store
    }
}

struct Upload {
    size: u64,
    last: Instant,
    state: Progress,
}

enum Progress {
    Receiving { sink: FileUpload, _permit: TransferPermit },
    // Keep the receipt briefly in case the final HTTP response was lost.
    Finished(ServerResult<TerminalUpload>),
}

#[derive(Deserialize)]
struct Start {
    name: String,
    size: u64,
}

async fn start(
    State(state): State<AppState>,
    owner: Owner,
    Path((target, session)): Path<(String, String)>,
    Json(Start { name, size }): Json<Start>,
) -> Response {
    let res: ServerResult<_> = async {
        if !is_uuid_lower(&session) || !is_valid_session_file_name(&name) {
            return Err(ServerError::bad_request("Invalid session or filename."));
        }
        if size > MAX_UPLOAD_BYTES {
            return Err(ServerError::payload_too_large("Uploads must be at most 512 MiB."));
        }
        let permit = state.uploads.limit.acquire(&owner.user_id)?;
        let ctx = state.resolve(&owner, &target).await?;
        let Some(sink) = FileUpload::open_terminal(&ctx, &session, name, size).await? else {
            return Ok((StatusCode::OK, Json(json!({ "transport": "terminal" }))));
        };
        let upload = Upload {
            size,
            last: Instant::now(),
            state: Progress::Receiving { sink, _permit: permit },
        };
        let id = Uuid::new_v4().to_string();
        let key = (owner, target, session, id.clone());
        state.uploads.slots.lock().insert(key, Arc::new(AsyncMutex::new(upload)));
        Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
    }
    .await;
    respond(&state, res)
}

#[derive(Deserialize)]
struct Position {
    offset: u64,
}

async fn write(
    State(state): State<AppState>,
    owner: Owner,
    Path((target, session, id)): Path<(String, String, String)>,
    Query(Position { offset }): Query<Position>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let res: ServerResult<_> =
        async {
            let key = (owner, target, session, id);
            let slot =
                state.uploads.slots.lock().get(&key).cloned().ok_or_else(|| {
                    ServerError::gone("This upload expired. Drop the file again.")
                })?;
            let length = headers
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
                .ok_or_else(|| ServerError::bad_request("Content-Length is required."))?;
            let mut upload = slot.lock().await;
            let result = upload.append(offset, length, body).await;
            upload.last = Instant::now();
            result.map(Json)
        }
        .await;
    respond(&state, res)
}

impl Upload {
    async fn append(&mut self, mut offset: u64, length: u64, body: Body) -> ServerResult<Value> {
        if offset > self.size || length > self.size - offset {
            return Err(ServerError::conflict("Unexpected upload length."));
        }
        if let Progress::Receiving { sink, .. } = &self.state
            && offset > sink.sent
        {
            return Err(ServerError::conflict("Unexpected upload offset."));
        }
        let end = offset + length;
        // Drain even a duplicate PUT. An early response could reset a request
        // still being forwarded by the Gateway.
        let mut data = body.into_data_stream();
        while let Some(bytes) = tokio::time::timeout(IDLE, data.next())
            .await
            .map_err(|_| ServerError::gone("Upload timed out."))?
        {
            let bytes = bytes.map_err(|_| ServerError::bad_request("Upload interrupted."))?;
            if bytes.len() as u64 > end - offset {
                return Err(ServerError::bad_request("Unexpected upload length."));
            }
            if let Progress::Receiving { sink, .. } = &mut self.state {
                // A partial PUT can cause the same bytes to arrive again.
                let skip = (sink.sent - offset).min(bytes.len() as u64) as usize;
                sink.write(&bytes[skip..]).await?;
            }
            offset += bytes.len() as u64;
            self.last = Instant::now();
        }
        if offset != end {
            return Err(ServerError::bad_request("Incomplete upload."));
        }
        let result = match &mut self.state {
            Progress::Finished(result) => result.clone(),
            Progress::Receiving { sink, .. } if end != self.size => {
                return Ok(json!({ "offset": sink.sent }));
            }
            Progress::Receiving { sink, .. } => {
                let result = sink.commit::<TerminalUpload>().await.and_then(|stored| {
                    if !is_absolute_machine_path(&stored.path)
                        || stored.file.size != self.size
                        || stored.file.validate().is_err()
                    {
                        return Err(ServerError::bad_gateway("Invalid uploaded file."));
                    }
                    Ok(stored)
                });
                self.state = Progress::Finished(result.clone());
                result
            }
        }?;
        Ok(json!({ "offset": self.size, "stored": result }))
    }
}

async fn cancel(
    State(state): State<AppState>,
    owner: Owner,
    Path((target, session, id)): Path<(String, String, String)>,
) -> Response {
    let key = (owner, target, session, id);
    let slot = state.uploads.slots.lock().remove(&key);
    let result: ServerResult<_> = async {
        if let Some(slot) = slot {
            // Serialize with the last PUT, including a lost commit response.
            let progress = std::mem::replace(
                &mut slot.lock().await.state,
                Progress::Finished(Err(ServerError::gone("Upload cancelled."))),
            );
            let stored = match progress {
                Progress::Receiving { sink, .. } => sink.cancel().await,
                Progress::Finished(result) => result.ok(),
            };
            if let Some(stored) = stored {
                let (owner, target, session, _) = key;
                let ctx = state.resolve(&owner, &target).await?;
                state.files.remove(&ctx, &session, &stored.file.id).await?;
            }
        }
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, result)
}
