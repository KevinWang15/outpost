//! Target resolution, `SessionClient`, true streaming `SessionFileClient` (constant <= 4 MiB RAM
//! per 256 MiB transfer!), provider/proxy RPC clients, and shared session actions.

use crate::activity_bus::{ActivityBus, LogInput};
use crate::auth::{Deployment, Owner};
use crate::db::ServerDb;
use crate::error::{ServerError, ServerResult};
use crate::machines::{close_info_into_result, empty_args, MachineConnection, MachineStream, Machines};
use crate::signed::{ConnectTokens, TerminalGrant, TerminalLaunchToken};
use crate::software::SoftwareClient;
use crate::transport::{list_wsl_distros, Transport, TransportOptions};
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use hmac::{Hmac, Mac};
use outpost_protocol::auth::DesktopSession;
use outpost_protocol::files::{SessionFile, MAX_SESSION_FILES, MAX_SESSION_FILE_BYTES};
use outpost_protocol::harness::HarnessId;
use outpost_protocol::logs::{LogDetailValue, LogKind};
use outpost_protocol::machine::{RemoteError, StreamKind, TerminalDelivery};
use outpost_protocol::provider::{ProviderChoice, ProviderInput, ProviderView};
use outpost_protocol::proxy::{ProxyChoice, ProxyInput, ProxyTestResult, ProxyView};
use outpost_protocol::session::{
    DirectorySuggestions, Session, SessionFormOptions, SessionInput, SessionUpdate,
    MAX_LAUNCH_BYTES,
};
use outpost_protocol::target::{
    MachineMethodOption, SoftwareId, SoftwareReport, SoftwareState, SoftwareStatus, Target,
};
use outpost_protocol::terminal::Scrollback;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::Sha256;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

type HmacSha256 = Hmac<Sha256>;

/// One resolved workspace target together with its transport, multiplexed machine connection,
/// and DB handle.
#[derive(Clone)]
pub struct TargetContext {
    pub owner: Owner,
    pub target: Target,
    pub transport: Option<Transport>,
    pub machine: Arc<MachineConnection>,
    pub db: ServerDb,
}

pub async fn resolve_target(
    deployment: &Deployment,
    machines: &Machines,
    multiplex_dir: Option<PathBuf>,
    owner: &Owner,
    target_id: &str,
) -> ServerResult<TargetContext> {
    let target = deployment
        .db
        .get_target(owner.user_id.clone(), target_id.to_owned())
        .await?;
    deployment.check_target_policy(&target)?;
    let identity = if matches!(target, Target::Ssh { .. }) {
        deployment.ssh_identity(owner).await?
    } else {
        None
    };
    let transport = Transport::for_target(
        &target,
        identity,
        TransportOptions { multiplex: multiplex_dir, scope: owner.user_id.clone() },
    );
    let node_id = if matches!(target, Target::Local { .. }) {
        deployment
            .db
            .local_node_id(owner.user_id.clone(), target.id().to_owned())
            .await?
    } else {
        target.id().to_owned()
    };
    let machine = machines.get(owner, target.id(), transport.clone(), &node_id);
    Ok(TargetContext {
        owner: owner.clone(),
        target,
        transport,
        machine,
        db: deployment.db.clone(),
    })
}

pub fn check_launch_size(env: Option<&std::collections::BTreeMap<String, String>>, args: Option<&str>) -> ServerResult<()> {
    let payload = json!({
        "env": env,
        "args": args.unwrap_or(""),
    });
    if serde_json::to_vec(&payload)?.len() > MAX_LAUNCH_BYTES {
        return Err(ServerError::bad_request(
            "Environment variables and arguments must fit within 16 KiB.",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
struct SessionsListReply {
    sessions: Vec<Session>,
}

#[derive(Deserialize)]
struct ProvidersListReply {
    providers: Vec<ProviderView>,
}

#[derive(Deserialize)]
struct ProxiesListReply {
    proxies: Vec<ProxyView>,
}

/// RPC client for all session, provider, proxy, and stream operations on a machine node.
#[derive(Clone, Default)]
pub struct SessionClient;

impl SessionClient {
    pub async fn list(
        &self,
        ctx: &TargetContext,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<Vec<Session>> {
        let reply: SessionsListReply = ctx
            .machine
            .call("sessions.list", empty_args(), Duration::from_secs(30), cancel)
            .await?;
        Ok(reply.sessions)
    }

    pub async fn get(
        &self,
        ctx: &TargetContext,
        id: &str,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<Session> {
        ctx.machine
            .call("sessions.get", json!({ "id": id }), Duration::from_secs(30), cancel)
            .await
    }

    pub async fn create(
        &self,
        ctx: &TargetContext,
        input: &SessionInput,
        creation_key: Option<&str>,
    ) -> ServerResult<Session> {
        input.validate()?;
        check_launch_size(input.env.as_ref(), input.args.as_deref())?;
        let mut args = json!({ "input": input });
        if let Some(k) = creation_key {
            args["creationKey"] = Value::String(k.to_owned());
        }
        ctx.machine
            .call("sessions.create", args, Duration::from_secs(120), None)
            .await
    }

    pub async fn update(
        &self,
        ctx: &TargetContext,
        id: &str,
        update: &SessionUpdate,
    ) -> ServerResult<Session> {
        update.validate()?;
        let env = match &update.env {
            outpost_protocol::validate::Patch::Set(e) => Some(e),
            outpost_protocol::validate::Patch::Unchanged => None,
        };
        let args_s = match &update.args {
            outpost_protocol::validate::Patch::Set(a) => Some(a.as_str()),
            outpost_protocol::validate::Patch::Unchanged => None,
        };
        check_launch_size(env, args_s)?;
        ctx.machine
            .call(
                "sessions.update",
                json!({ "id": id, "update": update }),
                Duration::from_secs(30),
                None,
            )
            .await
    }

    pub async fn switch(
        &self,
        ctx: &TargetContext,
        id: &str,
        conversation: &str,
        reclaim: bool,
    ) -> ServerResult<Session> {
        let mut args = json!({ "id": id, "conversation": conversation });
        if reclaim {
            args["reclaim"] = Value::Bool(true);
        }
        ctx.machine
            .call("sessions.switch", args, Duration::from_secs(30), None)
            .await
    }

    pub async fn new_conversation(&self, ctx: &TargetContext, id: &str) -> ServerResult<Session> {
        ctx.machine
            .call(
                "sessions.newConversation",
                json!({ "id": id }),
                Duration::from_secs(120),
                None,
            )
            .await
    }

    pub async fn acknowledge(
        &self,
        ctx: &TargetContext,
        id: &str,
        completion_id: &str,
    ) -> ServerResult<Session> {
        ctx.machine
            .call(
                "sessions.acknowledge",
                json!({ "id": id, "completionId": completion_id }),
                Duration::from_secs(30),
                None,
            )
            .await
    }

    pub async fn deliver(
        &self,
        ctx: &TargetContext,
        id: &str,
        key: &str,
        text: &str,
        files: &[String],
    ) -> ServerResult<TerminalDelivery> {
        ctx.machine
            .call(
                "sessions.deliver",
                json!({ "id": id, "key": key, "text": text, "files": files }),
                Duration::from_secs(30),
                None,
            )
            .await
    }

    pub async fn deliveries(
        &self,
        ctx: &TargetContext,
        id: &str,
        keys: &[String],
    ) -> ServerResult<Vec<TerminalDelivery>> {
        ctx.machine
            .call(
                "sessions.deliveries",
                json!({ "id": id, "keys": keys }),
                Duration::from_secs(30),
                None,
            )
            .await
    }

    pub async fn terminate(&self, ctx: &TargetContext, id: &str) -> ServerResult<Session> {
        ctx.machine
            .call("sessions.terminate", json!({ "id": id }), Duration::from_secs(60), None)
            .await
    }

    pub async fn remove(&self, ctx: &TargetContext, id: &str) -> ServerResult<()> {
        let _: Value = ctx
            .machine
            .call_raw("sessions.delete", json!({ "id": id }), Duration::from_secs(30), None)
            .await?;
        Ok(())
    }

    pub async fn directories(
        &self,
        ctx: &TargetContext,
        path: &str,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<DirectorySuggestions> {
        ctx.machine
            .call("directories", json!({ "path": path }), Duration::from_secs(30), cancel)
            .await
    }

    pub async fn list_providers(
        &self,
        ctx: &TargetContext,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<Vec<ProviderView>> {
        let reply: ProvidersListReply = ctx
            .machine
            .call("providers.list", empty_args(), Duration::from_secs(30), cancel)
            .await?;
        Ok(reply.providers)
    }

    pub async fn save_provider(
        &self,
        ctx: &TargetContext,
        input: &ProviderInput,
        id: Option<&str>,
    ) -> ServerResult<ProviderView> {
        input.validate(id.is_some())?;
        let mut args = json!({ "input": input });
        if let Some(pid) = id {
            args["id"] = Value::String(pid.to_owned());
        }
        ctx.machine
            .call("providers.save", args, Duration::from_secs(30), None)
            .await
    }

    pub async fn remove_provider(&self, ctx: &TargetContext, id: &str) -> ServerResult<()> {
        let _: Value = ctx
            .machine
            .call_raw("providers.remove", json!({ "id": id }), Duration::from_secs(30), None)
            .await?;
        Ok(())
    }

    pub async fn list_proxies(
        &self,
        ctx: &TargetContext,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<Vec<ProxyView>> {
        let reply: ProxiesListReply = ctx
            .machine
            .call("proxies.list", empty_args(), Duration::from_secs(30), cancel)
            .await?;
        Ok(reply.proxies)
    }

    pub async fn save_proxy(
        &self,
        ctx: &TargetContext,
        input: &ProxyInput,
        id: Option<&str>,
    ) -> ServerResult<ProxyView> {
        input.validate()?;
        let mut args = json!({ "input": input });
        if let Some(pid) = id {
            args["id"] = Value::String(pid.to_owned());
        }
        ctx.machine
            .call("proxies.save", args, Duration::from_secs(30), None)
            .await
    }

    pub async fn remove_proxy(&self, ctx: &TargetContext, id: &str) -> ServerResult<()> {
        let _: Value = ctx
            .machine
            .call_raw("proxies.remove", json!({ "id": id }), Duration::from_secs(30), None)
            .await?;
        Ok(())
    }

    pub async fn test_proxy(&self, ctx: &TargetContext, id: &str) -> ServerResult<ProxyTestResult> {
        ctx.machine
            .call("proxies.test", json!({ "id": id }), Duration::from_secs(45), None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn attach(
        &self,
        ctx: &TargetContext,
        session_id: &str,
        cols: u16,
        rows: u16,
        start: bool,
        scrollback: Option<Scrollback>,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<MachineStream> {
        let mut args = json!({
            "session": session_id,
            "cols": cols,
            "rows": rows,
            "start": start,
        });
        if let Some(sb) = scrollback {
            args["scrollback"] = serde_json::to_value(sb)?;
        }
        ctx.machine.open(StreamKind::Terminal, args, cancel).await
    }

    pub async fn chat_attach(
        &self,
        ctx: &TargetContext,
        session_id: &str,
        start: bool,
    ) -> ServerResult<MachineStream> {
        ctx.machine
            .open(StreamKind::Chat, json!({ "session": session_id, "start": start }), None)
            .await
    }
}

// ------------------------------------------------------------------------------------------------
// True End-to-End Streaming SessionFileClient (constant <= 4 MiB RAM per 256 MiB transfer!)
// ------------------------------------------------------------------------------------------------

#[derive(Clone, Default)]
pub struct SessionFileClient;

impl SessionFileClient {
    pub async fn list(
        &self,
        ctx: &TargetContext,
        session_id: &str,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<Vec<SessionFile>> {
        let files: Vec<SessionFile> = ctx
            .machine
            .call("files.list", json!({ "session": session_id }), Duration::from_secs(30), cancel)
            .await?;
        if files.len() > MAX_SESSION_FILES {
            return Err(ServerError::bad_gateway("Invalid session file list."));
        }
        Ok(files)
    }

    pub async fn remove(&self, ctx: &TargetContext, session_id: &str, file_id: &str) -> ServerResult<()> {
        let _: Value = ctx
            .machine
            .call_raw(
                "files.remove",
                json!({ "session": session_id, "file": file_id }),
                Duration::from_secs(30),
                None,
            )
            .await?;
        Ok(())
    }

    /// Stream an upload of arbitrary size up to 256 MiB directly from an HTTP body stream to the
    /// machine's `file-receive` stream in <= 64 KiB chunks with bounded backpressure (never buffers
    /// the whole file in server RAM!).
    pub async fn receive_stream<S, E>(
        &self,
        ctx: &TargetContext,
        session_id: &str,
        name: &str,
        declared_size: u64,
        mut body: S,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<SessionFile>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        if declared_size > MAX_SESSION_FILE_BYTES {
            return Err(ServerError::payload_too_large(
                "Files must be at most 256 MiB.",
            ));
        }
        let stream = ctx
            .machine
            .open(
                StreamKind::FileReceive,
                json!({ "session": session_id, "name": name, "size": declared_size }),
                cancel,
            )
            .await?;
        let (_rd, wr, close_rx) = stream.split();

        let mut sent: u64 = 0;
        let send_res: ServerResult<()> = async {
            while let Some(chunk) = body.next().await {
                if cancel.is_some_and(CancellationToken::is_cancelled) {
                    return Err(ServerError::cancelled("The upload was cancelled."));
                }
                let bytes = chunk.map_err(|e| ServerError::bad_request(format!("Upload stream failed: {e}")))?;
                sent = sent.saturating_add(bytes.len() as u64);
                if sent > MAX_SESSION_FILE_BYTES || sent > declared_size {
                    return Err(ServerError::payload_too_large(
                        "Upload exceeded declared file size.",
                    ));
                }
                if !bytes.is_empty() {
                    wr.write(&bytes).await?;
                }
            }
            if sent != declared_size {
                return Err(ServerError::bad_request("Upload ended before declared size."));
            }
            Ok(())
        }
        .await;

        match send_res {
            Ok(()) => {
                wr.end_async(None).await;
                let reply = close_rx
                    .await
                    .map_err(|_| ServerError::bad_gateway("The connection to the machine was lost."))
                    .and_then(close_info_into_result)?;
                let val = reply.ok_or_else(|| ServerError::bad_gateway("Missing upload reply."))?;
                serde_json::from_value(val)
                    .map_err(|e| ServerError::bad_gateway(format!("Invalid uploaded file metadata: {e}")))
            }
            Err(err) => {
                wr.end_async(Some(RemoteError {
                    status: err.status.as_u16(),
                    message: err.message.clone(),
                    details: Default::default(),
                }))
                .await;
                Err(err)
            }
        }
    }

    /// Open a true zero-buffering download stream directly from the machine's `file-read` stream
    /// (constant <= 4 MiB RAM even for 256 MiB downloads!).
    pub async fn open_read_stream(
        &self,
        ctx: &TargetContext,
        session_id: &str,
        file_id: &str,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<(
        SessionFile,
        impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
    )> {
        let stream = ctx
            .machine
            .open(
                StreamKind::FileRead,
                json!({ "session": session_id, "file": file_id }),
                cancel,
            )
            .await?;
        let file: SessionFile = serde_json::from_value(stream.opened.clone())
            .map_err(|e| ServerError::bad_gateway(format!("Invalid session file metadata: {e}")))?;
        let declared = file.size;
        let (mut rd, wr, close_rx) = stream.split();

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(32);
        tokio::spawn(async move {
            let mut received: u64 = 0;
            while let Some(chunk) = rd.recv().await {
                received = received.saturating_add(chunk.len() as u64);
                if received > declared {
                    let _ = tx
                        .send(Err(std::io::Error::other(
                            "Session file exceeds its declared size.",
                        )))
                        .await;
                    wr.end(None);
                    return;
                }
                if tx.send(Ok(chunk)).await.is_err() {
                    wr.end(None);
                    return;
                }
            }
            wr.end(None);
            if let Ok(info) = close_rx.await
                && let Err(e) = close_info_into_result(info)
            {
                let _ = tx.send(Err(std::io::Error::other(e.message))).await;
                return;
            }
            if received != declared {
                let _ = tx
                    .send(Err(std::io::Error::other(
                        "Session file transfer was incomplete.",
                    )))
                    .await;
            }
        });

        Ok((file, tokio_stream::wrappers::ReceiverStream::new(rx)))
    }

    /// Bounded memory read (ONLY for small page previews <= `limit`, e.g. HTML/PDF `maxPageBytes`).
    pub async fn read_bounded(
        &self,
        ctx: &TargetContext,
        session_id: &str,
        file_id: &str,
        limit: u64,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<(SessionFile, Vec<u8>)> {
        let stream = ctx
            .machine
            .open(
                StreamKind::FileRead,
                json!({ "session": session_id, "file": file_id }),
                cancel,
            )
            .await?;
        let file: SessionFile = serde_json::from_value(stream.opened.clone())
            .map_err(|e| ServerError::bad_gateway(format!("Invalid session file metadata: {e}")))?;
        if file.size > limit {
            stream.end(None);
            return Err(ServerError::payload_too_large(
                "This file is too large to preview.",
            ));
        }
        let (mut rd, wr, close_rx) = stream.split();
        let mut out = Vec::with_capacity(file.size as usize);
        while let Some(chunk) = rd.recv().await {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                wr.end(None);
                return Err(ServerError::cancelled("The download was cancelled."));
            }
            if (out.len() as u64).saturating_add(chunk.len() as u64) > file.size {
                wr.end(None);
                return Err(ServerError::bad_gateway(
                    "Session file exceeds its declared size.",
                ));
            }
            out.extend_from_slice(&chunk);
        }
        wr.end(None);
        if let Ok(info) = close_rx.await {
            close_info_into_result(info)?;
        }
        if out.len() as u64 != file.size {
            return Err(ServerError::bad_gateway(
                "Session file transfer was incomplete.",
            ));
        }
        Ok((file, out))
    }
}

// ------------------------------------------------------------------------------------------------
// Shared session actions & workspace discovery helpers
// ------------------------------------------------------------------------------------------------

pub fn session_creation_key(secret: &str, user_id: &str, target_id: &str, request_id: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC key");
    mac.update(serde_json::json!([user_id, target_id, request_id]).to_string().as_bytes());
    crate::db::hex_lower(&mac.finalize().into_bytes())
}

pub fn describe_session_changes(u: &SessionUpdate) -> Vec<&'static str> {
    let mut out = Vec::new();
    if u.name.is_set() { out.push("name"); }
    if u.tool.is_set() { out.push("coding tool"); }
    if u.root_dir.is_set() { out.push("directory"); }
    if u.conversation.is_set() { out.push("conversation"); }
    if u.instructions.is_set() { out.push("instructions"); }
    if u.model.is_set() { out.push("model"); }
    if u.mode.is_set() { out.push("mode"); }
    if u.mcp_servers.is_set() { out.push("MCP servers"); }
    if u.args.is_set() { out.push("arguments"); }
    if u.env.is_set() { out.push("environment"); }
    if u.proxy.is_set() { out.push("proxy"); }
    if u.provider.is_set() { out.push("provider"); }
    if u.delivery.is_set() { out.push("message delivery"); }
    out
}

pub fn log_session_created(
    activity: &ActivityBus,
    ctx: &TargetContext,
    session: &Session,
    fork_source: Option<&Session>,
    fork_branch: Option<&str>,
    started_by: Option<&str>,
) {
    if let Some(src) = fork_source {
        let msg = match fork_branch {
            Some(b) if !b.is_empty() => format!("{} was forked from {} onto branch {b}", session.name, src.name),
            _ => format!("{} was forked from {}", session.name, src.name),
        };
        let mut entry = LogInput::info(LogKind::Session, "forked", msg)
            .machine(ctx.target.id(), ctx.target.name())
            .session(&session.id, &session.name)
            .detail("source", LogDetailValue::String(src.id.clone()))
            .detail("directory", LogDetailValue::String(session.root_dir.clone()));
        if let Some(b) = fork_branch.filter(|b| !b.is_empty()) {
            entry = entry.detail("branch", LogDetailValue::String(b.to_owned()));
        }
        activity.record(&ctx.owner, entry);
    } else {
        let msg = match started_by {
            Some(by) => format!("{} was started by {by}", session.name),
            None => format!("{} was created", session.name),
        };
        let mut entry = LogInput::info(LogKind::Session, "created", msg)
            .machine(ctx.target.id(), ctx.target.name())
            .session(&session.id, &session.name)
            .detail("tool", LogDetailValue::String(session.tool.as_str().to_owned()))
            .detail("directory", LogDetailValue::String(session.root_dir.clone()));
        if let Some(by) = started_by {
            entry = entry.detail("startedBy", LogDetailValue::String(by.to_owned()));
        }
        activity.record(&ctx.owner, entry);
    }
}

pub fn desktop_session_view(session: &Session, target: &Target) -> DesktopSession {
    let parse_ms = |s: &str| {
        s.parse::<jiff::Timestamp>()
            .ok()
            .map(|ts| ts.as_millisecond().max(0) as u64)
    };
    let last_used = parse_ms(session.last_used_at());
    let last_activity = session.last_activity_at().and_then(parse_ms);
    let status = serde_json::to_value(session.status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "stopped".into());
    let detail: String = format!("{} · {} · {status}", session.tool.as_str(), session.root_dir)
        .chars()
        .take(4096)
        .collect();
    DesktopSession {
        session_id: session.id.clone(),
        target_id: target.id().to_owned(),
        title: format!("{} · {}", session.name, target.name()),
        detail,
        tool: session.tool,
        last_used_at: last_used,
        last_activity_at: last_activity,
        pending_prompts: session.pending_prompts,
    }
}

pub fn session_creation_readiness(software: &[SoftwareStatus]) -> (Vec<HarnessId>, Vec<SoftwareId>) {
    let required_core: Vec<SoftwareId> = if software.is_empty() {
        SoftwareId::CORE.to_vec()
    } else {
        SoftwareId::CORE
            .iter()
            .copied()
            .filter(|id| *id == SoftwareId::OutpostTerminal || software.iter().any(|s| s.id == *id))
            .collect()
    };
    let tools: Vec<HarnessId> = HarnessId::ALL
        .iter()
        .copied()
        .filter(|&tool| {
            let sid = SoftwareId::from_harness(tool);
            software
                .iter()
                .any(|s| s.id == sid && s.status == SoftwareState::Installed)
        })
        .collect();
    let missing: Vec<SoftwareId> = required_core
        .into_iter()
        .filter(|&id| {
            !software
                .iter()
                .any(|s| s.id == id && s.status == SoftwareState::Installed)
        })
        .collect();
    (tools, missing)
}

pub async fn inspect_target_software(
    software: &SoftwareClient,
    active_check: impl Fn(&Owner) -> bool,
    ctx: &TargetContext,
    cancel: Option<&CancellationToken>,
) -> ServerResult<SoftwareReport> {
    let report = software.inspect(ctx, cancel).await?;
    if !active_check(&ctx.owner) {
        return Err(ServerError::unauthorized(
            "Sign in again to inspect this machine.",
        ));
    }
    let (_, missing) = session_creation_readiness(&report.software);
    if missing.is_empty() {
        let _ = ctx
            .db
            .set_target_environment(
                ctx.owner.user_id.clone(),
                ctx.target.id().to_owned(),
                report.environment.clone(),
            )
            .await;
    }
    Ok(report)
}

pub async fn build_session_form_options(
    software: &SoftwareClient,
    sessions: &SessionClient,
    active_check: impl Fn(&Owner) -> bool,
    ctx: &TargetContext,
    cancel: Option<&CancellationToken>,
) -> ServerResult<SessionFormOptions> {
    let (report, proxies, providers) = tokio::try_join!(
        inspect_target_software(software, active_check, ctx, cancel),
        sessions.list_proxies(ctx, cancel),
        sessions.list_providers(ctx, cancel),
    )?;
    let proxy_choices: Vec<ProxyChoice> = proxies
        .into_iter()
        .map(|p| ProxyChoice { id: p.id, name: p.name })
        .collect();
    let provider_choices: Vec<ProviderChoice> = providers
        .into_iter()
        .map(|p| ProviderChoice { id: p.id, name: p.name, api: p.api, model: p.model })
        .collect();
    Ok(SessionFormOptions::from_software(&report, proxy_choices, provider_choices))
}

pub async fn available_machine_methods(
    local_targets: bool,
    existing: &[Target],
) -> Vec<MachineMethodOption> {
    let mut methods = Vec::new();
    if local_targets {
        if !existing.iter().any(|t| matches!(t, Target::Local { .. })) {
            methods.push(MachineMethodOption::Local);
        }
        let distros = list_wsl_distros().await;
        if !distros.is_empty() {
            methods.push(MachineMethodOption::Wsl { distros });
        }
    }
    methods.push(MachineMethodOption::Ssh);
    methods.push(MachineMethodOption::Outbound);
    methods
}

pub fn issue_terminal_launch(
    tokens: &ConnectTokens,
    active_check: impl Fn(&Owner) -> bool,
    ctx: &TargetContext,
    session: &Session,
) -> ServerResult<(TerminalLaunchToken, String)> {
    if !active_check(&ctx.owner) {
        return Err(ServerError::unauthorized("Sign in again to connect."));
    }
    let grant = TerminalGrant {
        owner: ctx.owner.clone(),
        target_id: ctx.target.id().to_owned(),
        session_id: session.id.clone(),
    };
    let launch = tokens.issue(&grant);
    let title = format!("{} · {}", session.name, ctx.target.name());
    Ok((launch, title))
}
