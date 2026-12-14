//! Workspace reads shared by direct web access and a paired server.
//! Only this router can be mounted on a tunnel. A binding is supplied by
//! the pairing code, never by a request header or a browser cookie.
use crate::{
    app::AppState,
    auth::Owner,
    error::{ServerError, ServerResult},
    history::{HistoryMachineStatus, HistoryStatus},
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, FromRequestParts, Path, State, rejection::JsonRejection},
    http::{Method, request::Parts},
    response::{IntoResponse, Response},
    routing::{MethodRouter, get, post},
};
use outpost_protocol::{
    activity::SessionActivity,
    history::{HistoryContextPage, HistoryMessagePage, HistorySearchPage},
    session::{Session, SessionConfig},
    target::{DeploymentMode, Target},
    validate::is_uuid_lower,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

pub(crate) const TARGETS: &str = "/api/targets";
pub(crate) const SESSIONS: &str = "/api/targets/{target_id}/sessions";

// Declare each remotely readable operation once. The JSON pointer counts
// returned items for the audit journal without identifying individual results.
#[derive(Debug)]
pub(crate) struct Route {
    pub path: &'static str,
    pub method: Method,
    pub items: Option<&'static str>,
    handler: fn() -> MethodRouter<AppState>,
}

const fn read(
    method: Method,
    path: &'static str,
    items: Option<&'static str>,
    handler: fn() -> MethodRouter<AppState>,
) -> Route {
    Route { path, method, items, handler }
}

pub(crate) static ROUTES: &[Route] = &[
    read(Method::GET, TARGETS, Some(""), || get(list_targets)),
    read(Method::GET, SESSIONS, Some("/sessions"), || get(list_sessions)),
    read(Method::GET, "/api/history/status", None, || get(get_history_status)),
    read(Method::POST, "/api/history/search", Some("/results"), || {
        history_read::<HistorySearchPage>("search_history")
    }),
    read(Method::POST, "/api/history/context", Some("/messages"), || {
        history_read::<HistoryContextPage>("read_context")
    }),
    read(Method::POST, "/api/history/message", None, || {
        history_read::<HistoryMessagePage>("read_message")
    }),
];

pub(crate) fn lookup(path: &str) -> Option<&'static Route> {
    // Match the raw URI on both sides. No encoded segments, query strings
    // or literal placeholders can become a resource identifier.
    ROUTES.iter().find(|route| match route.path.split_once("{target_id}") {
        Some((prefix, suffix)) => path
            .strip_prefix(prefix)
            .and_then(|id| id.strip_suffix(suffix))
            .is_some_and(is_uuid_lower),
        None => path == route.path,
    })
}

pub(crate) fn router() -> Router<AppState> {
    ROUTES.iter().fold(Router::new(), |router, r| router.route(r.path, (r.handler)()))
}

#[derive(Clone)]
struct PairedOwner(Owner);

pub(crate) fn paired(state: &AppState, owner: Owner) -> Router {
    router().with_state(state.clone()).layer(Extension(PairedOwner(owner)))
}

struct Reader {
    owner: Owner,
    paired: bool,
}

impl FromRequestParts<AppState> for Reader {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        if let Some(PairedOwner(owner)) = parts.extensions.get() {
            return Ok(Self { owner: owner.clone(), paired: true });
        }
        let owner = state
            .deployment
            .owner_from_headers(&parts.headers)
            .await
            .map_err(|e| e.into_response_for_mode(state.deployment.mode()))?;
        Ok(Self { owner, paired: false })
    }
}

impl Reader {
    fn respond<T: IntoResponse>(&self, state: &AppState, result: ServerResult<T>) -> Response {
        if !self.paired {
            return state.web.respond(result);
        }
        match result {
            Ok(value) => value.into_response(),
            Err(err) => err.into_response_for_mode(DeploymentMode::Hosted),
        }
    }
}

async fn list_targets(State(state): State<AppState>, reader: Reader) -> Response {
    let result =
        state.deployment.db.list_targets(reader.owner.user_id.clone()).await.map(|mut targets| {
            if reader.paired {
                targets = targets.into_iter().map(target_summary).collect();
            }
            Json(targets)
        });
    reader.respond(&state, result)
}

async fn list_sessions(
    State(state): State<AppState>,
    reader: Reader,
    Path(target_id): Path<String>,
) -> Response {
    let result = async {
        let ctx = state.resolve(&reader.owner, &target_id).await?;
        let (mut sessions, counts) = tokio::try_join!(
            state.sessions.list(&ctx, None),
            state.deployment.db.pending_prompt_counts(
                ctx.owner.user_id.clone(),
                Some(ctx.target.id().to_owned()),
            ),
        )?;
        for session in &mut sessions {
            if let Some(&count) = counts.get(&(ctx.target.id().to_owned(), session.id.clone())) {
                session.pending_prompts = count;
            }
        }
        if reader.paired {
            sessions = sessions.into_iter().map(session_summary).collect();
        }
        Ok(Json(json!({ "sessions": sessions })))
    }
    .await;
    reader.respond(&state, result)
}

// Preserve the wire types while excluding machine credentials, launch
// settings and private activity details before serialization. Construct
// explicitly so that a new protocol field requires a disclosure decision.
fn target_summary(target: Target) -> Target {
    match target {
        Target::Local { id, name, created_at, .. } => {
            Target::Local { id, name, created_at, environment: None }
        }
        Target::Outbound { id, name, created_at, .. } => {
            Target::Outbound { id, name, created_at, environment: None }
        }
        Target::Wsl { id, name, created_at, .. } => Target::Wsl {
            id,
            name,
            created_at,
            environment: None,
            distro: String::new(),
            user: None,
        },
        Target::Ssh { id, name, created_at, .. } => Target::Ssh {
            id,
            name,
            created_at,
            environment: None,
            user: String::new(),
            host: String::new(),
            port: None,
            jump: None,
            identity_file: None,
        },
    }
}

fn session_summary(s: Session) -> Session {
    Session {
        id: s.id,
        name: s.name,
        tool: s.tool,
        root_dir: s.root_dir,
        created_at: s.created_at,
        last_connected_at: s.last_connected_at,
        storage: Default::default(),
        delivery: s.delivery,
        config: SessionConfig { revision: s.config.revision, launch: Default::default() },
        conversation: None,
        conversations: Vec::new(),
        status: s.status,
        driver: s.driver,
        running_revision: s.running_revision,
        pending_prompts: s.pending_prompts,
        activity: SessionActivity {
            state: s.activity.state,
            blocked_kind: s.activity.blocked_kind,
            progress: s.activity.progress,
            updated_at: s.activity.updated_at,
            completion_id: None,
            detail: None,
            observation: s.activity.observation,
            observed_at: s.activity.observed_at,
        },
    }
}

async fn get_history_status(State(state): State<AppState>, reader: Reader) -> Response {
    let result = state
        .history
        .status(&reader.owner)
        .await
        .map(|status| Json(if reader.paired { status_summary(status) } else { status }));
    reader.respond(&state, result)
}

fn status_summary(status: HistoryStatus) -> HistoryStatus {
    HistoryStatus {
        mode: DeploymentMode::Hosted,
        can_configure: false,
        coverage: status.coverage,
        embedding_running: status.embedding_running,
        embedding_eta_seconds: status.embedding_eta_seconds,
        embedding: None,
        embedding_error: status
            .embedding_error
            .map(|_| "Check indexing on your Outpost server.".into()),
        machines: status
            .machines
            .into_iter()
            .map(|m| HistoryMachineStatus {
                id: m.id,
                name: m.name,
                host: String::new(),
                checked_at: m.checked_at,
                indexing: m.indexing,
                error: m.error.map(|_| "Check this machine on your Outpost server.".into()),
                warnings: if m.warnings.is_empty() {
                    vec![]
                } else {
                    vec!["Check indexing on your Outpost server.".into()]
                },
            })
            .collect(),
    }
}

// Keep private queries and cursors out of URLs.
fn history_read<Page: DeserializeOwned + Serialize>(tool: &'static str) -> MethodRouter<AppState> {
    post(
        move |State(state): State<AppState>,
              reader: Reader,
              input: Result<Json<Value>, JsonRejection>| async move {
            let args = match input {
                Ok(Json(value)) if !reader.paired || value.is_object() => value,
                Err(rejection) if !reader.paired => return rejection.into_response(),
                _ => {
                    return ServerError::bad_request("Invalid history request.")
                        .into_response_for_mode(DeploymentMode::Hosted);
                }
            };
            let result = state.history.call(&reader.owner, tool, args).await;
            if !reader.paired {
                return reader.respond(&state, result.map(Json));
            }
            // Project on the paired server, before the result enters the tunnel.
            // Never fall back to the richer MCP response on a schema mismatch.
            let page = result.and_then(|value| {
                serde_json::from_value::<Page>(value)
                    .map(Json)
                    .map_err(|_| ServerError::internal("Unexpected history page format."))
            });
            reader.respond(&state, page)
        },
    )
    .layer(DefaultBodyLimit::max(32 * 1024))
}

#[cfg(test)]
mod tests {
    use super::*;
    use outpost_protocol::{
        harness::HarnessId,
        session::{LaunchSettings, SessionStatus},
    };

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

    #[test]
    fn status_shows_indexing_problems_without_diagnostic_details() {
        let status: HistoryStatus = serde_json::from_value(json!({
            "mode":"local", "canConfigure":true, "embeddingRunning":false,
            "coverage":{"searchableChunks":14,"embeddedChunks":12,"pendingChunks":2},
            "embeddingError":"private model error",
            "embedding":{
                "state":"error","modelDir":"private path","modelRepo":"private repo",
                "modelRev":"private rev","bytesDownloaded":0,"files":[],
                "config":{"proxyUrl":"private proxy"},"triedSources":["private endpoint"]
            },
            "machines":[{
                "id":"id","name":"Build","host":"private host","indexing":false,
                "error":"private connection error","warnings":["private details"]
            }]
        }))
        .unwrap();
        let summary = json!(status_summary(status));
        assert!(!summary.to_string().contains("private"));
        assert!(summary["embeddingError"].is_string());
        assert!(summary["machines"][0]["error"].is_string());
        assert_eq!(summary["machines"][0]["warnings"].as_array().unwrap().len(), 1);
        assert_eq!(summary["coverage"]["pendingChunks"], 2);
    }

    #[test]
    fn paired_read_omits_private_machine_and_launch_details() {
        let machine = Target::Ssh {
            id: "id".into(),
            name: "Build".into(),
            created_at: "today".into(),
            environment: None,
            user: "private-user".into(),
            host: "private-host".into(),
            port: Some(22),
            jump: None,
            identity_file: Some("private-key".into()),
        };
        let session = Session {
            id: "id".into(),
            name: "Review".into(),
            tool: HarnessId::Codex,
            root_dir: "/work".into(),
            created_at: "today".into(),
            last_connected_at: None,
            storage: [("private".into(), "storage".into())].into(),
            delivery: Default::default(),
            config: SessionConfig {
                revision: 3,
                launch: LaunchSettings {
                    args: "private-args".into(),
                    instructions: Some("private-prompt".into()),
                    env: [("key".into(), "private-env".into())].into(),
                    ..Default::default()
                },
            },
            conversation: Some("private-id".into()),
            conversations: vec![],
            status: SessionStatus::Ready,
            driver: None,
            running_revision: None,
            pending_prompts: 0,
            activity: SessionActivity::unavailable("private-error"),
        };
        let summary = json!([target_summary(machine), session_summary(session)]);
        assert_eq!(summary[0]["name"], "Build");
        assert_eq!(summary[1]["config"]["revision"], 3);
        assert_eq!(summary[1]["rootDir"], "/work");
        assert!(!summary.to_string().contains("private"));
    }
}
