//! History indexing and model setup.

use crate::app::{AppState, respond};
use crate::auth::Owner;
use crate::error::{ServerError, ServerResult};
use crate::history::{EmbeddingConfigInput, HistoryStatus};
use axum::Json;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::response::Response;
use axum::routing::{post, put};
use outpost_protocol::history::{HistoryContextPage, HistoryMessagePage, HistorySearchPage};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

#[derive(Debug, Deserialize)]
struct ModelFileQuery {
    file: String,
}

pub(super) fn routes() -> super::Routes {
    vec![
        ("/api/history/status", axum::routing::get(get_history_status)),
        (
            "/api/history/search",
            history_read::<HistorySearchPage>("search_history", |p| p.results.len()),
        ),
        (
            "/api/history/context",
            history_read::<HistoryContextPage>("read_context", |p| p.messages.len()),
        ),
        ("/api/history/message", history_read::<HistoryMessagePage>("read_message", |_| 1)),
        ("/api/history/refresh", post(refresh_history)),
        ("/api/history/retry", post(retry_history_embeddings)),
        ("/api/history/config", put(update_history_config)),
        (
            "/api/history/model-file",
            put(upload_history_model_file).layer(DefaultBodyLimit::disable()),
        ),
    ]
}

async fn refresh_history(State(state): State<AppState>, owner: Owner) -> Response {
    let res: ServerResult<Json<HistoryStatus>> = async {
        let status = state.history.refresh_status(&owner).await?;
        Ok(Json(status))
    }
    .await;
    respond(&state, res)
}

async fn retry_history_embeddings(State(state): State<AppState>, owner: Owner) -> Response {
    let res: ServerResult<Json<HistoryStatus>> = async {
        let status = state.history.retry_embeddings(&owner).await?;
        Ok(Json(status))
    }
    .await;
    respond(&state, res)
}

async fn update_history_config(
    State(state): State<AppState>,
    owner: Owner,
    Json(input): Json<EmbeddingConfigInput>,
) -> Response {
    let res: ServerResult<Json<HistoryStatus>> = async {
        let status = state.history.update_embedding_config(&owner, input).await?;
        Ok(Json(status))
    }
    .await;
    respond(&state, res)
}

async fn upload_history_model_file(
    State(state): State<AppState>,
    owner: Owner,
    Query(query): Query<ModelFileQuery>,
    body: Body,
) -> Response {
    let res: ServerResult<Json<HistoryStatus>> = async {
        let file = query.file.trim().to_owned();
        if file.is_empty() {
            return Err(ServerError::bad_request("Model filename is required."));
        }
        let status = state.history.install_model_file(&owner, file, body).await?;
        Ok(Json(status))
    }
    .await;
    respond(&state, res)
}

async fn get_history_status(State(state): State<AppState>, owner: Owner) -> Response {
    respond(&state, state.history.status(&owner).await.map(Json))
}

// The web page schema is the boundary for history. Search queries, cursors
// and transcripts are never needed to journal the number of returned items.
fn history_read<Page: DeserializeOwned + Serialize + 'static>(
    tool: &'static str,
    count: fn(&Page) -> usize,
) -> axum::routing::MethodRouter<AppState> {
    post(move |State(state): State<AppState>, owner: Owner, Json(args): Json<Value>| async move {
        let result = state.history.call(&owner, tool, args).await;
        let page = result.and_then(|value| {
            let page = serde_json::from_value::<Page>(value)
                .map_err(|_| ServerError::internal("Unexpected history page format."))?;
            Ok((axum::Extension(super::ResultCount(count(&page))), Json(page)))
        });
        respond(&state, page)
    })
    .layer(DefaultBodyLimit::max(32 * 1024))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn history_pages_exclude_unknown_metadata_and_preserve_transcript_text() {
        let text = r#"构建完成 {"host":"verbatim","warnings":["keep"]}"#;
        let hit = json!({
            "machine":{"id":"machine","name":"Build","host":"private","future":"private"},
            "tool":"codex","title":"Build","cwd":"/work","sessionId":"session",
            "nativeSessionId":"native","outpostSessionId":"outpost","matchingMessages":2,
            "matchType":"both","similarity":0.9,"snippetOffset":2,
            "cursor":"position","role":"tool","timestamp":null,"text":text,"sourceTruncated":true,
            "occurrences":[{"machine":{"host":"private"}}],"alsoIn":[{"future":"private"}],
            "turnId":"private","future":{"secret":"private"}
        });
        let page = json!({
            "results":[hit], "nextOffset":10,"semanticStatus":"used","partial":true,
            "future":"private","warnings":["private"],"embeddingError":"private"
        });
        let result = json!(serde_json::from_value::<HistorySearchPage>(page.clone()).unwrap());
        assert!(!result.to_string().contains("private"));
        assert_eq!(result["nextOffset"], 10);
        assert_eq!(result["results"][0]["cursor"], "position");
        assert_eq!(result["results"][0]["text"], text);
        assert_eq!(result["results"][0]["similarity"], 0.9);
        assert_eq!(result["results"][0]["outpostSessionId"], "outpost");
        let mut malformed = page;
        malformed["results"][0]["title"] = json!({"nested":"private"});
        assert!(serde_json::from_value::<HistorySearchPage>(malformed).is_err());

        let message = json!({
            "cursor":"position","role":"tool","timestamp":null,"text":text,"sourceTruncated":true,
            "totalChars":8000,"truncated":true,"nextOffset":250,
            "branches":[{"future":"private"}],"machine":{"host":"private"},"future":"private"
        });
        let context = json!({
            "messages":[message],"beforeCursor":"prev","afterCursor":"next","forkedFrom":"private"
        });
        let result = json!(serde_json::from_value::<HistoryContextPage>(context).unwrap());
        assert!(!result.to_string().contains("private"));
        assert_eq!(result["afterCursor"], "next");
        assert_eq!(result["messages"][0]["text"], text);
        let part = json!(serde_json::from_value::<HistoryMessagePage>(message).unwrap());
        assert_eq!(part, json!({"text":text,"totalChars":8000,"nextOffset":250}));
    }
}
