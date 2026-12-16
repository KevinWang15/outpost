//! Codex turns a visualization into a local file link or a placeholder *before*
//! writing to the PTY. Capture the reference from the completed assistant message
//! and publish a portable, sandboxed document through the ordinary file store.

use crate::commands::files_changed;
use crate::db::MachineDb;
use crate::error::{MachineError, MachineResult};
use crate::files::StoredFile;
use crate::state::Binding;
use crate::stores::confined;
use outpost_protocol::files::{
    MAX_SESSION_FILES, SessionFileSource, VISUALIZATION_SUFFIX, sandboxed_html,
};
use outpost_protocol::harness::HarnessId;
use pulldown_cmark::{Event, Parser, Tag};
use serde::Deserialize;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const REFERENCE: &str = "\u{e200}visualize\u{e202}";
const DIRECTIVE: &str = "::codex-inline-vis{";
const MAX_FRAGMENT: u64 = 2 * 1024 * 1024; // Same limit as Codex CLI.
const CSS: &str = include_str!("../../../assets/codex/visualize.css");
const RUNTIME: &str = include_str!("../../../assets/codex/visualize.html");
const CDNS: &str = "https://cdnjs.cloudflare.com https://cdn.jsdelivr.net https://esm.sh https://unpkg.com https://fonts.bunny.net https://fonts.googleapis.com https://fonts.gstatic.com https://persistent.oaistatic.com/plugins/visualize/";

#[derive(Deserialize)]
struct Chart {
    path: PathBuf,
    title: Option<String>,
    mode: Option<String>,
}

fn reference(line: &str) -> Option<Chart> {
    let json = line.strip_prefix(REFERENCE)?.strip_suffix('\u{e201}')?;
    let chart: Chart = serde_json::from_str(json).ok()?;
    chart.path.is_absolute().then_some(chart)
}

fn directive(line: &str) -> Option<Chart> {
    let body = line.strip_prefix(DIRECTIVE)?.strip_suffix('}')?.trim();
    let file = body.strip_prefix("file=\"")?.strip_suffix('"')?;
    (!file.is_empty() && !file.contains('"')).then(|| Chart {
        path: file.into(),
        mode: None,
        title: None,
    })
}

fn charts(message: &str) -> Vec<Chart> {
    if !message.contains(REFERENCE) && !message.contains(DIRECTIVE) {
        return vec![];
    }
    let mut blocks = Parser::new(message)
        .into_offset_iter()
        .filter_map(|(event, range)| {
            matches!(event, Event::Start(Tag::CodeBlock(_))).then_some(range)
        })
        .peekable();
    let mut charts = Vec::new();
    let mut offset = 0;
    for line in message.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let line = line.trim();
        let Some(chart) = reference(line).or_else(|| directive(line)) else {
            continue;
        };
        while blocks.peek().is_some_and(|r| r.end <= start) {
            blocks.next();
        }
        if blocks.peek().is_none_or(|r| r.start >= offset)
            && !charts.iter().any(|other: &Chart| other.path == chart.path)
        {
            charts.push(chart);
            if charts.len() == MAX_SESSION_FILES {
                break;
            }
        }
    }
    charts
}

fn thread_dir(home: &Path, thread: &str) -> Option<PathBuf> {
    let (seconds, _) = Uuid::parse_str(thread).ok()?.get_timestamp()?.to_unix();
    let date = jiff::Timestamp::from_second(seconds.try_into().ok()?).ok()?;
    Some(
        home.join("visualizations")
            .join(date.strftime("%Y/%m/%d").to_string())
            .join(thread),
    )
}

impl Chart {
    fn read(&self, root: &Path, home: &Path, thread: &str) -> MachineResult<(String, String)> {
        let invalid = || MachineError::bad_request("Invalid Codex visualization.");
        let stem = self
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(invalid)?;
        if self.path.extension().and_then(|s| s.to_str()) != Some("html") {
            return Err(invalid());
        }

        // A relative file in the older directive always belongs to the thread.
        // Full-access Codex instead writes beneath the project's work directory.
        let dir = thread_dir(home, thread).ok_or_else(invalid)?;
        let path = dir.join(&self.path);
        if path.parent() == Some(&dir) {
            confined(home, &path)?;
        } else if self.path.is_absolute() && path.starts_with(root.join("work")) {
            confined(root, &path)?;
        } else {
            return Err(invalid());
        }
        let file = File::open(path)?;
        if file.metadata()?.len() > MAX_FRAGMENT {
            return Err(invalid());
        }
        let mut fragment = String::new();
        file.take(MAX_FRAGMENT + 1).read_to_string(&mut fragment)?;
        if fragment.len() as u64 > MAX_FRAGMENT || fragment.trim().is_empty() {
            return Err(invalid());
        }
        let title = self.title.as_deref().unwrap_or(stem);
        Ok((
            format!("{stem}{VISUALIZATION_SUFFIX}"),
            document(title, &fragment, self.mode.as_deref() == Some("wide")),
        ))
    }
}

fn document(title: &str, fragment: &str, wide: bool) -> String {
    let width = if wide { "none" } else { "768px" };
    let runtime = RUNTIME.replacen("<!--__INLINE_VISUALIZATION_FRAGMENT__-->", fragment, 1);
    let html = format!(
        r#"<!doctype html><html><head><meta charset="utf-8">
<meta name="referrer" content="no-referrer">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; base-uri 'none'; form-action 'none'; script-src 'unsafe-inline' 'unsafe-eval' blob: data: {CDNS}; style-src 'unsafe-inline' blob: data: {CDNS}; img-src blob: data: {CDNS}; font-src blob: data: {CDNS}; media-src blob: data:; worker-src blob:; connect-src blob: data:">
<style>{CSS}
html>body{{max-width:{width};margin:0 auto;box-sizing:border-box;padding:clamp(10px,3vw,20px)}}</style></head><body>{runtime}</body></html>"#
    );
    sandboxed_html(title, &html)
}

/// The Stop hook and live ACP completion each see the final message once.
/// A missing or unsupported chart must never affect delivery of the answer.
pub(crate) async fn publish(
    binding: &Binding,
    thread: &str,
    message: &str,
) -> Option<&'static str> {
    let charts = charts(message);
    if charts.is_empty() {
        return None;
    }
    let Binding::Session {
        state_dir,
        session_id,
        driver,
    } = binding
    else {
        return None;
    };
    let session = MachineDb::open(state_dir)
        .ok()?
        .require_session(session_id)
        .ok()?;
    if session.tool != HarnessId::Codex || session.conversation.as_deref() != Some(thread) {
        return None;
    }
    let home = PathBuf::from(session.primary_storage_home());
    let mut published = 0;
    for chart in &charts {
        let Ok((name, html)) = chart.read(Path::new(&session.root_dir), &home, thread) else {
            continue;
        };
        let Ok(mut file) =
            StoredFile::create(state_dir, session_id, &name, SessionFileSource::Published)
        else {
            break;
        };
        if file.write_chunk(html.as_bytes()).is_ok()
            && let Ok(file) = file.commit().await
        {
            files_changed(state_dir, session_id, *driver, &file).await;
            published += 1;
        }
    }
    Some(match published {
        0 => {
            "Couldn’t save the visualization. Check the file location, size and available space in Session files."
        }
        1 => "Open the visualization in Outpost → Session files.",
        _ => "Open the visualizations in Outpost → Session files.",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const THREAD: &str = "018cc251-f400-7000-8000-000000000001";

    #[test]
    fn only_standalone_references_outside_code_are_rendered() {
        let example = r#"::codex-inline-vis{file="example.html"}"#;
        let text = format!(
            "Before\n\n```text\n{example}\n```\n\n    {example}\n\n> {example}\n\n{example} trailing\n\n~~~\n{example}\n~~~\n\n{example}\n{example}\nAfter"
        );
        let items = charts(&text);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, Path::new("example.html"));
        assert!(
            charts(&format!(
                "{REFERENCE}{{\"path\":\"relative.html\"}}\u{e201}\n{REFERENCE}{{}}\u{e201}"
            ))
            .is_empty()
        );
        assert!(charts(&format!("```\n{example}\n")).is_empty());
    }

    #[test]
    fn thread_files_are_scoped_and_work_files_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let home = root.join(".codex");
        let scoped = home.join("visualizations/2024/01/01").join(THREAD);
        fs::create_dir_all(&scoped).unwrap();
        fs::write(scoped.join("test.html"), "<h3>Chart</h3>").unwrap();
        let mut chart = directive(r#"::codex-inline-vis{file="test.html"}"#).unwrap();
        assert!(chart.read(root, &home, THREAD).is_ok());
        chart.path = scoped.join("test.html");
        assert!(chart.read(root, &home, THREAD).is_ok());
        assert!(
            chart
                .read(root, &home, "018cc251-f400-7000-8000-000000000002")
                .is_err()
        );

        fs::create_dir(root.join("work")).unwrap();
        fs::write(root.join("private.html"), "private").unwrap();
        for path in ["private.html", "work/../private.html", "work/missing.html"] {
            chart.path = root.join(path);
            assert!(chart.read(root, &home, THREAD).is_err());
        }
        #[cfg(unix)]
        {
            chart.path = root.join("work/symlink.html");
            std::os::unix::fs::symlink(root.join("private.html"), &chart.path).unwrap();
            assert!(chart.read(root, &home, THREAD).is_err());
        }
        chart.path = root.join("work/big.html");
        File::create(&chart.path)
            .unwrap()
            .set_len(MAX_FRAGMENT + 1)
            .unwrap();
        assert!(chart.read(root, &home, THREAD).is_err());
    }
}
