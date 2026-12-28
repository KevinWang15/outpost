//! DeepSeek Harness (`dsh`): ACP chat only, multi-frame Zstandard JSONL history decoded in pure
//! Rust via `ruzstd`, and hashed Cordis YAML provider patch (`OUTPOST_DSH_PATCH`).

use crate::db::StoredSession;
use crate::error::{MachineError, MachineResult};
use crate::harnesses::{
    ChatLaunch, Harness, HistoryBytes, HistoryMessage, HistoryMessageKind, HistoryMessageRole,
    LaunchContext, NativeConversation, ProviderLaunch,
};
use crate::providers::write_hashed_provider_file;
use crate::rpc::with_rpc;
use crate::state::StateDir;
use crate::stores::{
    decode_json_object, file_mtime_ns, glob_confined, join_extracted_strings,
    timestamp_from_system_time, timestamp_from_value, visit_lines, Scan, ScanCache,
};
use futures_util::future::BoxFuture;
use outpost_protocol::harness::{map_reasoning_effort_for_harness, DriverKind, HarnessId};
use outpost_protocol::provider::{Provider, ProviderApi};
use regex::Regex;
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

const MAX_DECODED_BYTES: usize = 256 * 1024 * 1024;

pub struct DeepSeekHarness;

fn generation_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^session(?:\.v([0-9]+))?\.jsonl(?:\.zstd)?$").unwrap())
}

const PI_AI_THINKING_LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];
const DEEPSEEK_OFFICIAL_EFFORTS: &[&str] = &["off", "low", "high", "max"];

fn push_pi_ai_reasoning_efforts(lines: &mut Vec<String>) {
    lines.extend([
        "            reasoningEfforts:".to_owned(),
        "              off: null".to_owned(),
        "              minimal: \"minimal\"".to_owned(),
        "              low: \"low\"".to_owned(),
        "              medium: \"medium\"".to_owned(),
        "              high: \"high\"".to_owned(),
        "              xhigh: \"xhigh\"".to_owned(),
        "              max: \"max\"".to_owned(),
    ]);
}

/// Build a Cordis `--patch` YAML overlay routing DeepSeek Harness to a 3rd-party provider.
pub fn deepseek_provider_patch(
    provider: &Provider,
    model: Option<&str>,
    context_window: Option<u64>,
    reasoning_effort: Option<&str>,
) -> String {
    let q = |v: &str| serde_json::to_string(v).unwrap_or_else(|_| "\"\"".into());
    let mapped_effort = reasoning_effort
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|e| map_reasoning_effort_for_harness(HarnessId::Deepseek, e));
    let pi_ai_effort = mapped_effort.filter(|e| PI_AI_THINKING_LEVELS.contains(e));
    if provider.api == ProviderApi::Gemini {
        let resolved = model.unwrap_or("gemini-2.5-pro");
        let mut lines = vec![
            "- id: llm-pi-ai".to_owned(),
            "  config:".to_owned(),
            "    providers:".to_owned(),
            "      google:".to_owned(),
            format!("        displayName: {}", q(&provider.name)),
            "        apiKeyEnv: OUTPOST_PROVIDER_API_KEY".to_owned(),
            format!("        baseURL: {}", q(&provider.base_url)),
        ];
        if context_window.is_some() || mapped_effort.is_some() {
            lines.extend([
                "        models:".to_owned(),
                format!("          - id: {}", q(resolved)),
                format!("            name: {}", q(resolved)),
            ]);
            if let Some(tokens) = context_window {
                lines.push(format!("            contextWindow: {tokens}"));
            }
            if mapped_effort.is_some() {
                push_pi_ai_reasoning_efforts(&mut lines);
            }
        }
        lines.extend([
            "- id: agent-default-model".to_owned(),
            "  config:".to_owned(),
            "    provider: google".to_owned(),
            format!("    model: {}", q(resolved)),
        ]);
        if let Some(eff) = pi_ai_effort {
            lines.push(format!("    reasoningEffort: {}", q(eff)));
        }
        lines.extend([
            "- id: acp".to_owned(),
            "  config:".to_owned(),
            "    provider: google".to_owned(),
            format!("    model: {}", q(resolved)),
            String::new(),
        ]);
        return lines.join("\n");
    }
    let api = match provider.api {
        ProviderApi::Anthropic => "anthropic-messages",
        ProviderApi::OpenAiResponses => "openai-responses",
        _ => "openai-completions",
    };
    let resolved = model.unwrap_or("deepseek-v4-flash");
    let mut lines = vec![
        "- id: llm-pi-ai".to_owned(),
        "  config:".to_owned(),
        "    providers:".to_owned(),
        "      outpost:".to_owned(),
        format!("        displayName: {}", q(&provider.name)),
        "        apiKeyEnv: OUTPOST_PROVIDER_API_KEY".to_owned(),
        format!("        api: {}", q(api)),
        format!("        baseURL: {}", q(&provider.base_url)),
        "        models:".to_owned(),
        format!("          - id: {}", q(resolved)),
        format!("            name: {}", q(resolved)),
    ];
    if let Some(tokens) = context_window {
        lines.push(format!("            contextWindow: {tokens}"));
    }
    if mapped_effort.is_some() {
        push_pi_ai_reasoning_efforts(&mut lines);
    }
    lines.extend([
        "- id: agent-default-model".to_owned(),
        "  config:".to_owned(),
        "    provider: outpost".to_owned(),
        format!("    model: {}", q(resolved)),
    ]);
    if let Some(eff) = pi_ai_effort {
        lines.push(format!("    reasoningEffort: {}", q(eff)));
    }
    lines.extend([
        "- id: acp".to_owned(),
        "  config:".to_owned(),
        "    provider: outpost".to_owned(),
        format!("    model: {}", q(resolved)),
        String::new(),
    ]);
    lines.join("\n")
}

/// Build a Cordis `--patch` YAML overlay overriding context window and/or reasoning effort
/// on DeepSeek's default providers.
pub fn deepseek_default_patch(
    model: Option<&str>,
    context_window: Option<u64>,
    reasoning_effort: Option<&str>,
) -> Option<String> {
    let official_effort = reasoning_effort
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|e| map_reasoning_effort_for_harness(HarnessId::Deepseek, e))
        .filter(|e| DEEPSEEK_OFFICIAL_EFFORTS.contains(e));
    if context_window.is_none() && official_effort.is_none() {
        return None;
    }
    let q = |v: &str| serde_json::to_string(v).unwrap_or_else(|_| "\"\"".into());
    let mut model_ids: Vec<&str> = vec!["deepseek-flash", "deepseek-v4-pro"];
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty())
        && !model_ids.contains(&m)
    {
        model_ids.push(m);
    }
    let mut lines = Vec::new();
    for plugin_id in ["llm-deepseek", "llm-deepseek-account"] {
        lines.push(format!("- id: {plugin_id}"));
        lines.push("  config:".to_owned());
        if let Some(eff) = official_effort {
            lines.push(format!("    reasoningEffort: {}", q(eff)));
        }
        if let Some(tokens) = context_window {
            lines.push(format!("    defaultContextWindow: {tokens}"));
            lines.push("    models:".to_owned());
            for mid in &model_ids {
                lines.push(format!("      - id: {}", q(mid)));
                lines.push(format!("        contextWindow: {tokens}"));
            }
        }
    }
    lines.push(String::new());
    Some(lines.join("\n"))
}

/// Build a Cordis `--patch` YAML overlay overriding context window on DeepSeek's default providers.
pub fn deepseek_context_window_patch(model: Option<&str>, context_window: u64) -> String {
    deepseek_default_patch(model, Some(context_window), None).unwrap_or_default()
}

/// Decode complete multi-frame Zstandard data using pure-Rust `ruzstd::decoding::FrameDecoder`.
/// Torn trailing frames (still being written) after at least one complete frame set `incomplete = true`.
pub fn decode_zstd_frames(input: &[u8], first_line_only: bool) -> MachineResult<(Vec<u8>, bool)> {
    if input.len() > MAX_DECODED_BYTES {
        return Err(MachineError::payload_too_large(
            "Compressed DeepSeek history exceeds its limit.",
        ));
    }
    let mut out = Vec::new();
    let mut decoder = FrameDecoder::new();
    let mut pos = 0usize;
    let mut incomplete = false;

    while pos < input.len() {
        let mut cursor = Cursor::new(&input[pos..]);
        if let Err(err) = decoder.reset(&mut cursor) {
            if pos > 0 {
                incomplete = true;
                break;
            }
            return Err(MachineError::bad_request(format!(
                "Incomplete or invalid DeepSeek Zstd history: {err}"
            )));
        }
        let mut frame_buf = Vec::new();
        let mut failed_frame = false;
        while !decoder.is_finished() {
            match decoder.decode_blocks(&mut cursor, BlockDecodingStrategy::UptoBytes(64 * 1024)) {
                Ok(_) => {
                    if decoder.collect_to_writer(&mut frame_buf).is_err() {
                        failed_frame = true;
                        break;
                    }
                    if out.len() + frame_buf.len() > MAX_DECODED_BYTES {
                        return Err(MachineError::payload_too_large(
                            "Decoded DeepSeek history exceeds 256 MiB limit.",
                        ));
                    }
                }
                Err(_) => {
                    failed_frame = true;
                    break;
                }
            }
        }
        if !failed_frame {
            let _ = decoder.collect_to_writer(&mut frame_buf);
        }
        if failed_frame || !decoder.is_finished() {
            if pos > 0 {
                incomplete = true;
                break;
            }
            return Err(MachineError::bad_request(
                "Incomplete DeepSeek history",
            ));
        }
        let consumed = cursor.position() as usize;
        if consumed == 0 {
            break;
        }
        pos += consumed;
        out.extend_from_slice(&frame_buf);
        if first_line_only && out.contains(&b'\n') {
            break;
        }
    }
    Ok((out, incomplete))
}

fn decode_history_file(path: &Path, first_line_only: bool) -> MachineResult<(Vec<u8>, bool)> {
    let raw = std::fs::read(path)?;
    if path.to_string_lossy().ends_with(".zstd") {
        decode_zstd_frames(&raw, first_line_only)
    } else {
        Ok((raw, false))
    }
}

/// Select the newest generation file per DeepSeek session directory (`sessions/*/*`).
pub fn newest_generations(home: &Path) -> Vec<PathBuf> {
    let re = generation_regex();
    let mut out = Vec::new();
    for dir in glob_confined(home, "sessions/*/*", None) {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut best: Option<(u32, SystemTime, PathBuf)> = None;
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(caps) = re.captures(&name) else {
                continue;
            };
            let version: u32 = caps
                .get(1)
                .and_then(|m| m.as_str().parse().ok())
                .unwrap_or(0);
            let p = entry.path();
            let mtime = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            if best
                .as_ref()
                .is_none_or(|(bv, bm, _)| version > *bv || (version == *bv && mtime > *bm))
            {
                best = Some((version, mtime, p));
            }
        }
        if let Some((_, _, p)) = best {
            out.push(p);
        }
    }
    out
}

/// Replay committed user & assistant messages for DeepSeek chat history (`agent deepseek`).
pub fn committed_messages(home: &Path, conversation: &str) -> Vec<(HistoryMessageRole, String)> {
    let adapter = DeepSeekHarness;
    let mut out = Vec::new();
    for path in newest_generations(home) {
        let parent_name = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str());
        if parent_name != Some(conversation) {
            continue;
        }
        let Ok((data, _)) = decode_history_file(&path, false) else {
            continue;
        };
        for line in data.split(|&b| b == b'\n') {
            let Some(rec) = decode_json_object(line) else {
                continue;
            };
            for msg in adapter.history_messages(&rec, "") {
                if msg.kind == HistoryMessageKind::Message
                    && msg.role != HistoryMessageRole::Tool
                    && !msg.text.trim().is_empty()
                {
                    out.push((msg.role, msg.text));
                }
            }
        }
    }
    out
}

impl Harness for DeepSeekHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Deepseek
    }

    fn create_uses_provider_env(&self) -> bool {
        true
    }

    fn create<'a>(
        &'a self,
        root: &'a str,
        environment: &'a BTreeMap<String, String>,
        executable: &'a Path,
    ) -> BoxFuture<'a, MachineResult<Option<String>>> {
        Box::pin(async move {
            let cmd = vec![
                executable.to_string_lossy().into_owned(),
                "--profile".into(),
                "acp".into(),
            ];
            let root_owned = root.to_owned();
            let sid = with_rpc(&cmd, environment, Path::new(root), |rpc| async move {
                rpc.call(
                    "initialize",
                    json!({
                        "protocolVersion": 1,
                        "clientCapabilities": {},
                        "clientInfo": { "name": "outpost", "version": env!("CARGO_PKG_VERSION") },
                    }),
                )
                .await?;
                let res = rpc
                    .call("session/new", json!({ "cwd": root_owned, "mcpServers": [] }))
                    .await?;
                let id = res
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .filter(|s| HarnessId::Deepseek.valid_native_id(s))
                    .ok_or_else(|| {
                        MachineError::conflict("DeepSeek returned an invalid session ID")
                    })?
                    .to_owned();
                let _ = rpc.call("session/close", json!({ "sessionId": id })).await;
                Ok(id)
            })
            .await?;
            Ok(Some(sid))
        })
    }

    fn transcript(&self, session: &StoredSession, conversation: &str) -> Option<PathBuf> {
        let home = PathBuf::from(session.primary_storage_home());
        newest_generations(&home).into_iter().find(|p| {
            p.parent()
                .and_then(|d| d.file_name())
                .and_then(|s| s.to_str())
                == Some(conversation)
        })
    }

    fn history_paths(&self, home: &Path) -> Vec<PathBuf> {
        newest_generations(home)
    }

    fn history_bytes(&self, path: &Path) -> MachineResult<Option<HistoryBytes>> {
        let meta = std::fs::metadata(path)?;
        let (data, incomplete) = decode_history_file(path, false)?;
        Ok(Some(HistoryBytes {
            data,
            incomplete,
            source_size: meta.len(),
            modified: file_mtime_ns(&meta),
        }))
    }

    fn history_session(
        &self,
        path: &Path,
        home: &Path,
        _scan: &Scan,
        _cache: &ScanCache,
    ) -> MachineResult<NativeConversation> {
        let rel = path
            .strip_prefix(home)
            .map_err(|_| MachineError::bad_request("Invalid DeepSeek history path"))?;
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if parts.len() != 4 || parts[0] != "sessions" || !generation_regex().is_match(&parts[3]) {
            return Err(MachineError::bad_request("Invalid DeepSeek history path"));
        }
        let header: Option<Map<String, Value>> = if path.to_string_lossy().ends_with(".zstd") {
            let (data, _) = decode_history_file(path, true)?;
            let slice = match data.iter().position(|&b| b == b'\n') {
                Some(nl) => &data[..nl],
                None => &data,
            };
            decode_json_object(slice)
        } else {
            let mut found = None;
            visit_lines(path, 0, |line| {
                found = line.record;
                false
            });
            found
        };
        let header = header
            .filter(|h| h.get("type").and_then(Value::as_str) == Some("session"))
            .ok_or_else(|| MachineError::bad_request("Invalid DeepSeek session header"))?;
        let id = header
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| self.valid_id(s))
            .ok_or_else(|| {
                MachineError::bad_request("Unsupported DeepSeek session identity or history format")
            })?
            .to_owned();
        let version = header
            .get("version")
            .and_then(Value::as_u64)
            .filter(|&v| v <= 4)
            .ok_or_else(|| {
                MachineError::bad_request("Unsupported DeepSeek session identity or history format")
            })?;
        let updated = std::fs::metadata(path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(timestamp_from_system_time);
        Ok(NativeConversation {
            id,
            root: header
                .get("cwd")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            created: timestamp_from_value(header.get("createdAt")),
            updated,
            history: vec![path.to_path_buf()],
            storage: self.storage(home.to_string_lossy().into_owned()),
            format: version.to_string(),
            forked_from: None,
        })
    }

    fn history_messages(&self, record: &Map<String, Value>, _format: &str) -> Vec<HistoryMessage> {
        let role = match record.get("type").and_then(Value::as_str) {
            Some("user/message" | "steering/message") => HistoryMessageRole::User,
            Some("assistant/message") => HistoryMessageRole::Assistant,
            Some("tool/result") => HistoryMessageRole::Tool,
            _ => return Vec::new(),
        };
        let Some(data) = record.get("data").and_then(Value::as_object) else {
            return Vec::new();
        };
        let entry = data
            .get("message")
            .and_then(Value::as_object)
            .unwrap_or(data);
        if role == HistoryMessageRole::User
            && let Some(src) = entry.get("source").and_then(Value::as_object)
            && src.get("kind").and_then(Value::as_str) != Some("user")
        {
            return Vec::new();
        }
        let text = entry
            .get("content")
            .map(join_extracted_strings)
            .unwrap_or_default();
        let turn_id = data.get("turn").map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        });
        vec![HistoryMessage::new(
            role,
            text,
            timestamp_from_value(record.get("time")),
            turn_id,
            HistoryMessageKind::Message,
            None,
        )]
    }

    fn configure_launch(
        &self,
        launch: &mut LaunchContext,
        _driver: DriverKind,
    ) -> MachineResult<()> {
        // Provider launches already embed `contextWindow` and `reasoningEffort` inside their Cordis patch.
        if launch.provider.is_none() {
            if let Some(yaml) = deepseek_default_patch(
                launch.session.config.launch.model.as_deref(),
                launch.session.config.launch.context_window,
                launch.session.config.launch.reasoning_effort.as_deref(),
            ) {
                let patch_path = write_hashed_provider_file(
                    &launch.state,
                    "deepseek",
                    "context",
                    "yml",
                    &yaml,
                )?;
                launch.environment.insert(
                    "OUTPOST_DSH_PATCH".into(),
                    patch_path.to_string_lossy().into_owned(),
                );
            } else if !launch
                .session
                .config
                .launch
                .env
                .contains_key("OUTPOST_DSH_PATCH")
            {
                launch.environment.remove("OUTPOST_DSH_PATCH");
            }
        }
        Ok(())
    }

    fn provider<'a>(
        &'a self,
        launch: &'a LaunchContext,
        provider: &'a Provider,
    ) -> BoxFuture<'a, MachineResult<ProviderLaunch>> {
        Box::pin(async move {
            let model = launch
                .session
                .config
                .launch
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    provider
                        .model
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                });
            let yaml = deepseek_provider_patch(
                provider,
                model,
                launch.session.config.launch.context_window,
                launch.session.config.launch.reasoning_effort.as_deref(),
            );
            let patch_path =
                write_hashed_provider_file(&launch.state, "deepseek", "patch", "yml", &yaml)?;
            let mut env = BTreeMap::new();
            env.insert("OUTPOST_PROVIDER_API_KEY".into(), provider.api_key.clone());
            let mut chat_env = BTreeMap::new();
            chat_env.insert(
                "OUTPOST_DSH_PATCH".into(),
                patch_path.to_string_lossy().into_owned(),
            );
            Ok(ProviderLaunch {
                env,
                chat_env,
                ..Default::default()
            })
        })
    }

    fn chat(
        &self,
        state: &StateDir,
        executable: &Path,
        _launch: Option<&LaunchContext>,
    ) -> MachineResult<ChatLaunch> {
        Ok(ChatLaunch {
            command: vec![
                state.executable_path().to_string_lossy().into_owned(),
                "agent".into(),
                "deepseek".into(),
                executable.to_string_lossy().into_owned(),
            ],
            env: BTreeMap::new(),
        })
    }
}
