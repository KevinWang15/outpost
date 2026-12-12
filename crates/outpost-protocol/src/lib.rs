//! Unified wire protocols, DTOs, validation rules, binary frame codecs, and TypeScript codegen
//! for Outpost (`outpost-server`, `outpost-machine`, `outpost-vt`, `outpost-desktop`, and `frontend`).

pub mod activity;
pub mod auth;
pub mod chat;
pub mod cron;
pub mod error;
pub mod files;
pub mod frame;
pub mod harness;
pub mod history;
pub mod logs;
pub mod machine;
pub mod mentions;
pub mod osc;
pub mod pages;
pub mod provider;
pub mod proxy;
pub mod session;
pub mod software;
pub mod target;
pub mod template;
pub mod terminal;
pub mod validate;

/// Unified Outpost release version shared by server, machine service, and desktop.
pub const WORKSPACE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::{ActivityObservation, ActivityState, BlockedKind, SessionActivity};
    use crate::chat::{ChatEntryBody, ChatJournal};
    use crate::cron::{cron_matches, describe_cron, next_run, parse_cron, shortest_gap_minutes};
    use crate::files::{preview_kind, sniff_media_type, PreviewKind, StoredMediaType};
    use crate::frame::{
        encode_control, encode_frame, encode_stream_data, split_stream_data, FrameDecoder,
        FrameKind,
    };
    use crate::harness::{
        args_select_session, fork_name, preview_start_command, worktree_path, HarnessId,
    };
    use crate::history::history_message_page;
    use crate::logs::{LogKind, LogLevel, WebhookHeaderInput, WebhookInput};
    use crate::mentions::{assign_handles, parse_mentions, HandleSubject};
    use crate::osc::{
        encode_open_session_osc, encode_ssh_bridge_input, parse_inline_image_command,
        parse_open_session_osc_data, parse_tile_uri, placement_sequence, remove_image_sequence,
        tile_uri, InlineImageCommand, InlineImageCrop, InlineImagePlacement, InlineImageRemove,
        InlineImageTile, OpenSessionRequest, SshBridgeInputScanner, SshDesktopMessage,
    };
    use crate::pages::is_spa_page_path;
    use crate::provider::{
        provider_compatibility_warning, provider_supports_tool, tool_provider_hint, ProviderApi,
        ProviderInput,
    };
    use crate::proxy::{bypasses_proxy, proxy_environment, ProxyInput, ProxyType};
    use crate::session::{SessionInput, SessionUpdate};
    use crate::terminal::{ClientMessage, ImagePasteMode, Scrollback};
    use crate::validate::{server_origin, Patch};
    use jiff::tz::TimeZone;
    use jiff::Timestamp;
    use serde_json::json;

    #[test]
    fn harness_registry_and_preview_match_contract() {
        assert_eq!(harness::harnesses().len(), HarnessId::ALL.len());
        assert!(HarnessId::Opencode.valid_native_id("ses_d9319cf5cffefrf7W8pDe4fxGR"));
        assert!(!HarnessId::Opencode.valid_native_id("ses_../escape"));
        assert!(args_select_session(HarnessId::Opencode, "-s ses_test"));
        assert_eq!(preview_start_command(HarnessId::Opencode, None, None, None, None, "", Some("ses_test")).command, "opencode --session ses_test");
        assert!(HarnessId::Claude.valid_native_id("550e8400-e29b-41d4-a716-446655440000"));
        assert!(!HarnessId::Claude.valid_native_id("not-a-uuid"));
        assert!(HarnessId::Kimi.valid_native_id("session_abc-123"));
        assert!(HarnessId::Nex.valid_native_id("0e90f078"));
        assert!(!HarnessId::Deepseek.supports_terminal());
        assert!(args_select_session(HarnessId::Claude, "--resume abc --verbose"));
        assert!(!args_select_session(HarnessId::Claude, "-- --resume abc"));

        let prev = preview_start_command(
            HarnessId::Codex,
            Some("be concise"),
            Some("o3"),
            Some(500_000),
            Some("xhigh"),
            "--sandbox read-only",
            None,
        );
        assert!(prev.command.contains("codex -c"));
        assert!(prev.command.contains("model_context_window=500000"));
        assert!(prev.command.contains("model_reasoning_effort="));
        assert!(prev.command.contains("--sandbox read-only"));

        let claude_prev = preview_start_command(
            HarnessId::Claude,
            None,
            Some("opus"),
            None,
            Some("max"),
            "",
            None,
        );
        assert!(claude_prev.command.contains("--effort max"));

        let pi_prev = preview_start_command(
            HarnessId::Pi,
            None,
            None,
            None,
            Some("none"),
            "",
            None,
        );
        assert!(pi_prev.command.contains("--thinking off"));

        assert_eq!(fork_name("api", &["api (2)".into()]), "api (3)");
        assert_eq!(worktree_path("/home/me/app", "feat/rust rewrite"), "/home/me/app-feat-rust-rewrite");
    }

    #[test]
    fn provider_compatibility_and_validation() {
        assert!(provider_supports_tool(ProviderApi::Anthropic, HarnessId::Claude));
        assert!(!provider_supports_tool(ProviderApi::OpenAiCompletions, HarnessId::Claude));
        assert!(provider_supports_tool(ProviderApi::Gemini, HarnessId::Antigravity));
        assert!(provider_supports_tool(ProviderApi::OpenAiCompletions, HarnessId::Antigravity));
        assert!(tool_provider_hint(HarnessId::Antigravity).contains("Google Gemini"));
        assert!(provider_compatibility_warning(ProviderApi::Gemini, HarnessId::Codex).is_some());

        let valid = ProviderInput {
            name: "Gateway".into(),
            api: ProviderApi::OpenAiResponses,
            base_url: "https://gw.example.com/v1".into(),
            model: Some("gpt-5".into()),
            skip_tls_verify: true,
            api_key: Some("sk-secret".into()),
        };
        assert!(valid.validate(false).is_ok());

        let missing_key = ProviderInput { api_key: None, ..valid.clone() };
        assert!(missing_key.validate(false).is_err());
        assert!(missing_key.validate(true).is_ok());
    }

    #[test]
    fn proxy_validation_cidr_and_env() {
        let ok = ProxyInput {
            name: "Corp".into(),
            kind: ProxyType::Http,
            host: "proxy.corp.local".into(),
            port: 3128,
            username: Some("alice".into()),
            password: Patch::Set(Some("pw".into())),
            tls: true,
            skip_tls_verify: true,
            no_proxy: vec![".internal.corp".into(), "10.0.0.0/8".into()],
        };
        assert!(ok.validate().is_ok());

        let bad_socks_tls = ProxyInput { kind: ProxyType::Socks5, ..ok.clone() };
        assert!(bad_socks_tls.validate().is_err());

        let rules = vec![".example.com".into(), "10.0.0.0/8".into(), "[::1]".into()];
        assert!(bypasses_proxy("api.example.com", &rules));
        assert!(bypasses_proxy("example.com", &rules));
        assert!(!bypasses_proxy("notexample.com", &rules));
        assert!(bypasses_proxy("10.42.1.9", &rules));
        assert!(!bypasses_proxy("11.0.0.1", &rules));
        assert!(bypasses_proxy("::1", &rules));

        let env = proxy_environment(12345, "abc", &["internal.local".into()]);
        assert_eq!(env["HTTPS_PROXY"], "http://outpost:abc@127.0.0.1:12345");
        assert!(env["NO_PROXY"].contains("127.0.0.1") && env["NO_PROXY"].contains("internal.local"));
    }

    #[test]
    fn session_update_patch_distinguishes_omitted_vs_null() {
        let patch: SessionUpdate =
            serde_json::from_str(r#"{"revision": 2, "model": null}"#).unwrap();
        assert_eq!(patch.revision, 2);
        assert_eq!(patch.model, Patch::Set(None));
        assert_eq!(patch.name, Patch::Unchanged);
        assert_eq!(patch.provider, Patch::Unchanged);
        assert!(patch.validate().is_ok());

        let empty: SessionUpdate = serde_json::from_str(r#"{"revision": 2}"#).unwrap();
        assert!(empty.validate().is_err());

        let create = SessionInput {
            name: "work".into(),
            root_dir: "~/dev/outpost".into(),
            create_directory: Some(true),
            tool: HarnessId::Claude,
            instructions: None,
            model: None,
            context_window: Some(500_000),
            reasoning_effort: Some("high".into()),
            mode: None,
            mcp_servers: None,
            args: None,
            env: None,
            proxy: None,
            provider: None,
            fork: None,
        };
        assert!(create.validate().is_ok());
    }

    #[test]
    fn frame_codec_round_trips_and_handles_fragmentation() {
        let f1 = encode_frame(FrameKind::Output, b"hello world").unwrap();
        let f2 = encode_control(&json!({"type": "ready"})).unwrap();
        let f3 = encode_stream_data(42, b"payload").unwrap();

        let mut combined = Vec::new();
        combined.extend_from_slice(&f1);
        combined.extend_from_slice(&f2);
        combined.extend_from_slice(&f3);

        let mut decoder = FrameDecoder::new();
        let mut decoded = Vec::new();
        for chunk in combined.chunks(3) {
            decoded.extend(decoder.feed(chunk).unwrap());
        }
        assert_eq!(decoded.len(), 3);
        assert_eq!(decoded[0].kind, FrameKind::Output);
        assert_eq!(&decoded[0].payload[..], b"hello world");
        assert_eq!(decoded[1].kind, FrameKind::Control);
        let (stream_id, data) = split_stream_data(decoded[2].payload.clone()).unwrap();
        assert_eq!(stream_id, 42);
        assert_eq!(&data[..], b"payload");
    }

    #[test]
    fn terminal_client_messages_and_scrollback_validate() {
        let sb: Scrollback = serde_json::from_str("\"unlimited\"").unwrap();
        assert_eq!(sb, Scrollback::Unlimited);
        let sb_n: Scrollback = serde_json::from_str("25000").unwrap();
        assert_eq!(sb_n, Scrollback::Lines(25_000));
        assert!(serde_json::from_str::<Scrollback>("2000000").is_err());

        let msg = ClientMessage::FileWrite {
            id: "w1".into(),
            transfer: "t1".into(),
            name: "hello.txt".into(),
            size: 0,
            offset: 0,
            chunk: String::new(),
        };
        assert!(msg.validate().is_ok());
    }

    #[test]
    fn activity_validation_enforces_invariants() {
        let ok = SessionActivity {
            state: ActivityState::Waiting,
            blocked_kind: Some(BlockedKind::Permission),
            progress: Some(50),
            updated_at: Some("2026-12-08T12:00:00Z".into()),
            completion_id: None,
            detail: Some("Approve command".into()),
            observation: ActivityObservation::Current,
            observed_at: Some("2026-12-08T12:00:00Z".into()),
        };
        assert!(ok.clone().validated().is_ok());
        assert_eq!(ok.label(), "Needs approval");

        let bad_finished = SessionActivity {
            state: ActivityState::Finished,
            blocked_kind: None,
            progress: None,
            completion_id: None,
            ..ok
        };
        assert!(bad_finished.validated().is_err());
    }

    #[test]
    fn chat_journal_coalesces_chunks_and_tool_output() {
        let mut j = ChatJournal::default();
        j.record(
            ChatEntryBody::Update {
                turn: Some("t1".into()),
                update: json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Hel"}}),
            },
            "2026-12-08T00:00:00Z".into(),
        );
        j.record(
            ChatEntryBody::Update {
                turn: Some("t1".into()),
                update: json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "lo!"}}),
            },
            "2026-12-08T00:00:01Z".into(),
        );
        assert_eq!(j.entries().len(), 1);
        assert_eq!(j.last_seq, 2);
        if let ChatEntryBody::Update { update, .. } = &j.entries()[0].body {
            assert_eq!(update["content"]["text"], "Hello!");
        } else {
            panic!("expected update");
        }

        j.record(
            ChatEntryBody::Update {
                turn: Some("t1".into()),
                update: json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "_meta": {"terminal_output_delta": {"data": "line1\n"}}}),
            },
            "2026-12-08T00:00:02Z".into(),
        );
        j.record(
            ChatEntryBody::Update {
                turn: Some("t1".into()),
                update: json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "_meta": {"terminal_output_delta": {"data": "line2\n"}}}),
            },
            "2026-12-08T00:00:03Z".into(),
        );
        assert_eq!(j.entries().len(), 2);
        if let ChatEntryBody::Update { update, .. } = &j.entries()[1].body {
            assert_eq!(update["_meta"]["outpost"]["output"], "line1\nline2\n");
        }
    }

    #[test]
    fn cron_and_mentions_and_history_paging() {
        let c = parse_cron("30 9 * * 1-5").unwrap();
        let tz = TimeZone::get("Asia/Shanghai").unwrap();
        let ts: Timestamp = "2026-12-08T01:30:00Z".parse().unwrap(); // Tue 09:30 +08:00
        assert!(cron_matches(&c, ts, &tz));
        assert_eq!(describe_cron("30 9 * * 1-5"), "Weekdays at 09:30");

        let next = next_run(&c, "Asia/Shanghai", "2026-12-08T01:29:00Z".parse().unwrap()).unwrap();
        assert_eq!(next, Some(ts));
        let gap = shortest_gap_minutes(&parse_cron("*/15 * * * *").unwrap(), "UTC", ts, 1).unwrap();
        assert_eq!(gap, Some(15));

        let assigned = assign_handles(&[
            HandleSubject { target_id: "t1", session_id: "s1", name: "API", target: "Box A" },
            HandleSubject { target_id: "t2", session_id: "s2", name: "API", target: "Box B" },
        ]);
        assert_eq!(assigned["t1/s1"], "api-box-a");
        assert_eq!(assigned["t2/s2"], "api-box-b");

        let known = vec!["api-box-a".into(), "api-box-b".into()];
        let parsed = parse_mentions("hey @api-box-a and @all (ignore foo@api-box-b)", &known);
        assert_eq!(parsed.handles, vec!["api-box-a"]);
        assert!(parsed.everyone);

        let page = history_message_page("a🦀b中c", 1, 2);
        assert_eq!(page.text, "🦀b");
        assert_eq!(page.total_chars, 5);
        assert_eq!(page.next_offset, Some(3));
    }

    #[test]
    fn osc_ssh_bridge_inline_images_and_files() {
        let req = OpenSessionRequest {
            v: 1,
            session_id: "550e8400-e29b-41d4-a716-446655440000".into(),
            name: Some("dev".into()),
            tool: Some(HarnessId::Claude),
            origin: Some("http://127.0.0.1:6620".into()),
            target_id: Some("t-1".into()),
            hostname: Some("box".into()),
        };
        let encoded = encode_open_session_osc(req.clone(), false, false);
        let inner = encoded.strip_prefix("\x1b]7770;").unwrap().strip_suffix('\x07').unwrap();
        assert_eq!(parse_open_session_osc_data(inner), Some(req));

        let desktop_msg = SshDesktopMessage::ImgBegin {
            v: 1,
            session: "s1".into(),
            id: "i1".into(),
            mime: files::ImageMediaType::Png,
            size: 1234,
            mode: ImagePasteMode::Attachment,
        };
        let framed = format!("abc{}def", encode_ssh_bridge_input(&desktop_msg));
        let mut scanner = SshBridgeInputScanner::default();
        let mut passthrough = Vec::new();
        let mut msgs = Vec::new();
        for chunk in framed.as_bytes().chunks(5) {
            let (pt, m) = scanner.scan(chunk);
            passthrough.extend(pt);
            msgs.extend(m);
        }
        assert_eq!(passthrough, b"abcdef");
        assert_eq!(msgs, vec![desktop_msg]);

        let id = "0123456789abcdef0123456789abcdef";
        let place = InlineImagePlacement { id: id.into(), cols: 20, rows: 10, fixed: true, crop: None };
        let seq = placement_sequence(&place);
        let cmd = parse_inline_image_command(seq.strip_prefix("\x1b]7502;").unwrap().strip_suffix('\x07').unwrap());
        assert_eq!(cmd, Some(InlineImageCommand::Place(place)));

        let cropped_place = InlineImagePlacement {
            id: id.into(),
            cols: 12,
            rows: 4,
            fixed: true,
            crop: Some(InlineImageCrop { y: 36, h: 72 }),
        };
        let cropped_seq = placement_sequence(&cropped_place);
        assert_eq!(
            parse_inline_image_command(
                cropped_seq.strip_prefix("\x1b]7502;").unwrap().strip_suffix('\x07').unwrap()
            ),
            Some(InlineImageCommand::Place(cropped_place))
        );
        assert_eq!(
            parse_inline_image_command(
                remove_image_sequence(&InlineImageRemove::Visible)
                    .strip_prefix("\x1b]7502;")
                    .unwrap()
                    .strip_suffix('\x07')
                    .unwrap()
            ),
            Some(InlineImageCommand::Remove(InlineImageRemove::Visible))
        );
        assert_eq!(
            parse_inline_image_command(
                remove_image_sequence(&InlineImageRemove::Id(id.into()))
                    .strip_prefix("\x1b]7502;")
                    .unwrap()
                    .strip_suffix('\x07')
                    .unwrap()
            ),
            Some(InlineImageCommand::Remove(InlineImageRemove::Id(id.into())))
        );
        assert_eq!(parse_inline_image_command(&format!("{id};12;4;fixed;y=10;h=0")), None);

        let tile = InlineImageTile { id: id.into(), row: 2, left: 4, cols: 20, rows: 10, fixed: false, crop: None };
        assert_eq!(parse_tile_uri(&tile_uri(&tile)), Some(tile));
        let cropped_tile = InlineImageTile {
            id: id.into(),
            row: 1,
            left: 2,
            cols: 12,
            rows: 4,
            fixed: true,
            crop: Some(InlineImageCrop { y: 36, h: 72 }),
        };
        assert_eq!(parse_tile_uri(&tile_uri(&cropped_tile)), Some(cropped_tile));

        assert_eq!(sniff_media_type(b"\x89PNG\r\n\x1a\nrest"), StoredMediaType::Png);
        assert_eq!(preview_kind("README.md", StoredMediaType::OctetStream), Some(PreviewKind::Markdown));
        assert!(is_spa_page_path("/guide/02-machines"));
        assert!(!is_spa_page_path("/api/targets"));
        assert_eq!(server_origin("https://outpost.example.com/"), Ok("https://outpost.example.com".into()));
        assert!(server_origin("http://outpost.example.com").is_err());

        let bad_wh = WebhookInput {
            name: "Hook".into(),
            url: "https://hooks.example.com/in".into(),
            headers: vec![WebhookHeaderInput { name: "Host".into(), value: Some("evil".into()) }],
            kinds: vec![LogKind::Agent],
            level: LogLevel::Info,
            enabled: true,
        };
        assert!(bad_wh.validate().is_err());
    }
}
