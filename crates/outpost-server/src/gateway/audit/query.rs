//! Read-only journal queries. The CLI needs only the archive. The admin console
//! uses recorded server names and resolves account details from the live directory.
use super::{Journal, recording};
use anyhow::{Context, Result, ensure};
use rusqlite::{OpenFlags, Row, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize, serde::Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Terminal,
    Request,
    Response,
    Activity,
    Acknowledgement,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Success,
    Errors,
    Client,
    Server,
    Ended,
    Unfinished,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(in crate::gateway) struct Filters {
    before: Option<i64>,
    limit: Option<usize>,
    phase: Option<Phase>,
    outcome: Option<Outcome>,
    from: Option<i64>,
    until: Option<i64>,
    q: String,
    account: String,
    server: String,
}

impl Filters {
    pub(in crate::gateway) fn validate(&self) -> Result<(), &'static str> {
        if self.before.is_some_and(|n| n < 1) {
            return Err("Invalid page cursor.");
        }
        if self.limit.is_some_and(|n| !(1..=100).contains(&n)) {
            return Err("Choose a page size between 1 and 100.");
        }
        if self.from.zip(self.until).is_some_and(|(a, b)| a >= b) {
            return Err("The end of the time range must follow the start.");
        }
        if [&self.q, &self.account, &self.server]
            .iter()
            .any(|s| s.chars().count() > 256)
        {
            return Err("Use at most 256 characters per search field.");
        }
        Ok(())
    }
}

const FIELDS: &str = "e.seq, e.at_ms, e.id, e.account, e.login, e.workstation, e.revision,
    e.operation, e.bytes, e.status, e.results, e.notice_sha256, r.target, r.session, r.reason, r.duration_us";
const EVENTS: &str = "FROM gateway_events e LEFT JOIN gateway_recordings r ON r.id=e.id";

/// The command-line export never consults the Gateway account database.
pub fn read_audit(path: &Path, after: Option<i64>, limit: usize) -> Result<Vec<Value>> {
    ensure!(
        after.is_none_or(|seq| seq >= 0),
        "--after must be nonnegative"
    );
    ensure!(
        (1..=1000).contains(&limit),
        "--limit must be between 1 and 1000"
    );
    let journal = Journal::open(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let order = if after.is_some() { "ASC" } else { "DESC" };
    let mut query = journal.conn.prepare(&format!(
        "SELECT {FIELDS}, NULL, NULL, NULL {EVENTS} WHERE e.seq > ?1 ORDER BY e.seq {order} LIMIT ?2"
    ))?;
    let mut rows = query.query(params![after.unwrap_or(0), limit])?;
    let mut page = Vec::new();
    while let Some(row) = rows.next()? {
        page.push(Entry::read(row)?.json());
    }
    if after.is_none() {
        page.reverse();
    }
    Ok(page)
}

pub(in crate::gateway) fn search(
    path: &Path,
    accounts: &Path,
    mut filters: Filters,
    cancelled: &CancellationToken,
) -> Result<Value> {
    let limit = filters.limit.unwrap_or(50);
    let journal = Journal::open(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let conn = &journal.conn;
    conn.pragma_update(None, "query_only", true)?;
    conn.execute(
        "ATTACH DATABASE ?1 AS directory",
        [accounts.to_str().context("account database path")?],
    )?;
    let selection = if filters.phase == Some(Phase::Terminal) {
        recording::STARTS
    } else {
        "1"
    };
    // Older archives are read-only and may predate name capture.
    let server_name = if conn.table_exists(Some("main"), "gateway_server_names")? {
        "COALESCE((SELECT name FROM gateway_server_names WHERE id=e.workstation), s.name)"
    } else {
        "s.name"
    };
    let mut query = conn.prepare(&format!(
        "SELECT {FIELDS}, u.email, {server_name}, u.name {EVENTS}
         LEFT JOIN directory.users u ON u.id=e.account
         LEFT JOIN directory.gateway_servers s ON s.account=u.id AND s.id=e.workstation
         WHERE e.seq > 0 AND e.seq <= ?1 AND {selection} ORDER BY e.seq DESC LIMIT ?2"
    ))?;
    for text in [&mut filters.q, &mut filters.account, &mut filters.server] {
        *text = text.trim().to_lowercase();
    }
    // Only the first request collects page boundaries. Keep one sequence number
    // per page so jumps are cheap and new arrivals never shift existing pages.
    let boundaries = filters.before.is_none();
    let simple = filters.from.is_none()
        && filters.until.is_none()
        && matches!(filters.phase, None | Some(Phase::Terminal))
        && filters.outcome.is_none()
        && filters.q.is_empty()
        && filters.account.is_empty()
        && filters.server.is_empty();
    let mut keys = conn.prepare(&format!(
        "SELECT e.seq FROM gateway_events e WHERE e.seq > 0 AND e.seq <= ?1
         AND {selection} ORDER BY e.seq DESC LIMIT ?2"
    ))?;
    let mut page = Vec::new();
    let mut starts = Vec::new();
    let mut count = 0usize;
    let mut upper = filters.before.map_or(i64::MAX, |n| n.saturating_sub(1));
    // Release the read lock between batches so searches cannot starve recording.
    const BATCH: usize = 512;
    'scan: loop {
        ensure!(!cancelled.is_cancelled(), "audit search cancelled");
        let only_keys = simple && page.len() == limit;
        let mut rows = if only_keys {
            keys.query(params![upper, BATCH])?
        } else {
            query.query(params![upper, BATCH])?
        };
        for _ in 0..BATCH {
            let Some(row) = rows.next()? else {
                break 'scan;
            };
            let seq = row.get::<_, i64>(0)?;
            upper = seq - 1;
            if !only_keys {
                let entry = Entry::read(row)?;
                if !entry.matches(&filters) {
                    continue;
                }
                if page.len() < limit {
                    let mut item = entry.json();
                    item["accountEmail"] = json!(entry.email);
                    item["accountName"] = json!(entry.account_name);
                    item["serverName"] = json!(entry.server_name);
                    item["operationLabel"] = json!(entry.operation_label());
                    item["eventLabel"] = json!(entry.event_label());
                    page.push(item);
                }
            }
            if boundaries && count.is_multiple_of(limit) {
                starts.push(seq);
            }
            count += 1;
            if !boundaries && count > limit {
                break 'scan;
            }
        }
    }
    let mut result = json!({"events":page,"older":count>limit});
    if boundaries {
        result["starts"] = json!(starts);
        result["total"] = json!(count);
    }
    Ok(result)
}

// Borrow text while examining a row. Only materialize JSON for the returned page.
struct Entry<'a> {
    seq: i64,
    at: jiff::Timestamp,
    id: &'a str,
    account: &'a str,
    login: &'a str,
    server: &'a str,
    revision: &'a str,
    operation: &'a str,
    bytes: usize,
    status: Option<u16>,
    results: Option<usize>,
    notice: Option<&'a str>,
    target: Option<&'a str>,
    session: Option<&'a str>,
    reason: Option<&'a str>,
    duration: Option<u64>,
    email: Option<&'a str>,
    server_name: Option<&'a str>,
    account_name: Option<&'a str>,
    phase: Phase,
}

impl<'a> Entry<'a> {
    fn read(row: &'a Row<'_>) -> Result<Self> {
        let text = |i: usize| row.get_ref(i)?.as_str().map_err(anyhow::Error::from);
        let optional = |i: usize| {
            row.get_ref(i)?
                .as_str_or_null()
                .map_err(anyhow::Error::from)
        };
        let operation = text(7)?;
        let status = row.get(9)?;
        let notice = optional(11)?;
        let phase = match (notice, status) {
            _ if operation.starts_with("WS ") => Phase::Activity,
            (Some(_), _) => Phase::Acknowledgement,
            (_, Some(_)) => Phase::Response,
            _ => Phase::Request,
        };
        Ok(Self {
            seq: row.get(0)?,
            at: jiff::Timestamp::from_millisecond(row.get(1)?)?,
            id: text(2)?,
            account: text(3)?,
            login: text(4)?,
            server: text(5)?,
            revision: text(6)?,
            operation,
            bytes: row.get(8)?,
            status,
            results: row.get(10)?,
            notice,
            target: optional(12)?,
            session: optional(13)?,
            reason: optional(14)?,
            duration: row.get(15)?,
            email: optional(16)?,
            server_name: optional(17)?,
            account_name: optional(18)?,
            phase,
        })
    }

    fn json(&self) -> Value {
        let mut item = json!({
            "seq": self.seq,
            "time": self.at.to_string(),
            "phase": self.phase,
            "operationId": self.id,
            "accountId": self.account,
            "loginId": self.login,
            "serverId": self.server,
            "revision": self.revision,
            "operation": self.operation,
            "bytes": self.bytes,
            "status": self.status,
            "resultCount": self.results,
            "noticeSha256": self.notice,
        });
        if let Some(target) = self.target {
            item["targetId"] = json!(target);
            item["sessionId"] = json!(self.session);
            item["reason"] = json!(self.reason);
            item["durationUs"] = json!(self.duration);
        }
        item
    }

    fn recording(&self) -> bool {
        self.session.is_some() && self.phase != Phase::Activity
    }

    fn matches(&self, filter: &Filters) -> bool {
        if filter
            .from
            .is_some_and(|start| self.at.as_millisecond() < start)
            || filter
                .until
                .is_some_and(|end| self.at.as_millisecond() >= end)
            || filter
                .phase
                .is_some_and(|p| p != Phase::Terminal && p != self.phase)
        {
            return false;
        }
        let outcome = match filter.outcome {
            None => true,
            Some(Outcome::Success) => matches!(self.status, Some(100..=399)),
            Some(Outcome::Errors) => matches!(self.status, Some(400..=599)),
            Some(Outcome::Client) => matches!(self.status, Some(400..=499)),
            Some(Outcome::Server) => matches!(self.status, Some(500..=599)),
            Some(Outcome::Ended) => self.recording() && self.reason.is_some(),
            Some(Outcome::Unfinished) => self.recording() && self.reason.is_none(),
        };
        if !outcome {
            return false;
        }
        let account = [
            self.account,
            self.email.unwrap_or_default(),
            self.account_name.unwrap_or_default(),
        ];
        let server = [self.server, self.server_name.unwrap_or_default()];
        if !contains(&account, &filter.account) || !contains(&server, &filter.server) {
            return false;
        }
        if filter.q.is_empty() {
            return true;
        }
        let mut text = String::with_capacity(384);
        for field in account.into_iter().chain(server).chain([
            self.id,
            self.login,
            self.revision,
            self.operation,
            self.operation_label(),
            self.event_label(),
            self.target.unwrap_or_default(),
            self.session.unwrap_or_default(),
            self.reason.unwrap_or_default(),
            self.notice.unwrap_or_default(),
        ]) {
            text.push_str(field);
            text.push(' ');
        }
        use std::fmt::Write;
        let _ = write!(text, "{} {} {}", self.at, self.seq, self.bytes);
        if let Some(code) = self.status {
            let _ = write!(text, " {code}");
        }
        if let Some(n) = self.results {
            let _ = write!(text, " {n} results");
        }
        let text = text.to_lowercase();
        filter.q.split_whitespace().all(|word| text.contains(word))
    }

    fn event_label(&self) -> &'static str {
        match self.phase {
            Phase::Request if self.recording() => "Attach",
            Phase::Response if self.recording() => "Close",
            Phase::Request => "Request",
            Phase::Response => "Response",
            Phase::Activity => "Activity",
            Phase::Acknowledgement => "Acknowledged",
            Phase::Terminal => unreachable!(),
        }
    }

    fn operation_label(&self) -> &str {
        if self.recording() {
            return "Remote terminal";
        }
        let (method, path) = self
            .operation
            .split_once(" /api/")
            .unwrap_or(("", self.operation));
        match (method, path.strip_prefix("desktop/").unwrap_or(path)) {
            ("", "/api/chat") => "Chat connection",
            ("WS", "chat input") => "Chat input",
            ("WS", "chat output") => "Chat output",
            ("WS", "terminal download") => "Terminal download",
            ("WS", "terminal upload") => "Terminal upload",
            ("WS", "terminal remove") => "Remove terminal file",
            ("GET", "targets") => "List machines",
            ("GET", "targets/{target_id}/sessions") => "List sessions",
            ("POST", "targets/{target_id}/sessions") => "Create session",
            ("GET", "targets/{target_id}/sessions/{session_id}") => "View session",
            ("PATCH", "targets/{target_id}/sessions/{session_id}") => "Update session",
            ("POST", "targets/{target_id}/sessions/{session_id}/connect") => "Connect to session",
            ("POST", "targets/{target_id}/sessions/{session_id}/terminate") => "Terminate session",
            ("GET", "targets/{target_id}/sessions/{session_id}/files") => "List session files",
            ("POST", "targets/{target_id}/sessions/{session_id}/files") => "Upload file",
            ("GET", "targets/{target_id}/sessions/{session_id}/files/{file_id}") => "Download file",
            ("POST", "targets/{target_id}/sessions/{session_id}/files/{file_id}/view") => {
                "Create preview link"
            }
            ("DELETE", "targets/{target_id}/sessions/{session_id}/files/{file_id}") => {
                "Remove file"
            }
            ("GET", "history/status") => "Index status",
            ("POST", "history/search") => "History search",
            ("POST", "history/context") => "Read context",
            ("POST", "history/message") => "Read message",
            ("", "/api/gateway/servers/{id}/acknowledge") => "Audit notice",
            _ => self.operation,
        }
    }
}

fn contains(fields: &[&str], query: &str) -> bool {
    query.is_empty()
        || fields
            .iter()
            .any(|field| field.to_lowercase().contains(query))
}
