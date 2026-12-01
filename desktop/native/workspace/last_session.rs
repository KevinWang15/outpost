//! Reopen all tabs from last session. While Desktop runs it records every window's
//! tabs: their order, names and splits, and what each pane shows, a local shell or an
//! Outpost session. At the next start that record becomes the last session, which the
//! title bar's menu reopens once. Local shells start again in their profile; Outpost
//! sessions attach again to the sessions still running on their machines.

use super::*;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

/// This run's tabs, rewritten as they change.
const OPEN_TABS: &str = "open-tabs.json";
/// The previous run's tabs, until they are reopened.
const LAST_SESSION: &str = "last-session.json";
const VERSION: u64 = 1;
/// How often the open tabs are compared with the record on disk.
const RECORD_EVERY: Duration = Duration::from_secs(2);
/// How long a reopened tab waits for its Outpost sessions before giving up on them.
const REOPEN_TIMEOUT: Duration = Duration::from_secs(45);

/// The windows of the last session, each `{"current", "tabs"}`, until reopened, and
/// the file they came from, removed once they are.
#[derive(Default)]
pub(crate) struct LastSession {
    pub(super) windows: Option<Vec<Value>>,
    pub(super) file: Option<PathBuf>,
}
impl Global for LastSession {}

fn path(name: &str) -> PathBuf {
    crate::bridge::data_dir().join(name)
}

/// The record's windows that had tabs, when it is one this version of Desktop wrote.
fn windows_of(record: &Value) -> Option<Vec<Value>> {
    let windows: Vec<Value> = items(&record["windows"])
        .iter()
        .filter(|w| !items(&w["tabs"]).is_empty())
        .cloned()
        .collect();
    (record["version"].as_u64() == Some(VERSION) && !windows.is_empty()).then_some(windows)
}

/// At startup, the previous run's record becomes the last session; then this run's
/// open tabs are recorded every few seconds, whenever they changed.
pub(crate) fn start(cx: &mut App) {
    let (open, last) = (path(OPEN_TABS), path(LAST_SESSION));
    // A run that never recorded its tabs leaves the session before it as the last one.
    if open.exists() {
        let _ = std::fs::rename(&open, &last);
    }
    let windows = std::fs::read(&last)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|record| windows_of(&record));
    cx.set_global(LastSession {
        windows,
        file: Some(last),
    });
    cx.spawn(async move |cx| {
        let mut written: Option<Value> = None;
        loop {
            cx.background_executor().timer(RECORD_EVERY).await;
            // Closing the last window quits: keep what it showed as the next last session.
            let Some(record) = cx.update(open_tabs) else {
                continue;
            };
            if written.as_ref() == Some(&record) {
                continue;
            }
            let (target, bytes) = (path(OPEN_TABS), record.to_string());
            let saved = cx
                .background_executor()
                .spawn(async move { write(&target, bytes.as_bytes()) })
                .await;
            if saved.is_ok() {
                written = Some(record);
            }
        }
    })
    .detach();
}

fn write(target: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = target.parent().unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.persist(target).map(|_| ()).map_err(|e| e.error)
}

/// Every open window's tabs, or None while no window is open.
fn open_tabs(cx: &mut App) -> Option<Value> {
    let windows: Vec<Value> = cx
        .windows()
        .into_iter()
        .filter_map(|h| h.downcast::<Workspace>())
        .filter_map(|h| h.read(cx).ok().map(|s| s.tabs_record(cx)))
        .collect();
    (!windows.is_empty()).then(|| json!({ "version": VERSION, "windows": windows }))
}

/// How many tabs the last session can reopen.
pub(super) fn last_session_tabs(cx: &App) -> usize {
    cx.try_global::<LastSession>()
        .and_then(|l| l.windows.as_ref())
        .map_or(0, |windows| {
            windows.iter().map(|w| items(&w["tabs"]).len()).sum()
        })
}

/// An Outpost session a reopened tab is waiting for.
pub(super) struct ReopenSlot {
    pane: Id,
    title: String,
    batch: Id,
}

/// A reopened tab, added once its Outpost sessions attached or failed.
pub(super) struct ReopenTab {
    layout: Option<Layout>,
    name: String,
    zoom: bool,
    /// Which pane, in layout order, was active.
    active: usize,
    /// The tab that was showing in its window.
    current: bool,
    waiting: HashSet<u64>,
}

/// Reopen progress: tabs in their saved order, and the sessions they wait for.
#[derive(Default)]
pub(super) struct Reopening {
    tabs: Vec<ReopenTab>,
    slots: HashMap<u64, ReopenSlot>,
    failures: Vec<String>,
}

impl Workspace {
    /// This window's tabs as the last session records them. A pane with nothing to
    /// reopen leaves its tab without it; a tab left empty is dropped.
    pub(super) fn tabs_record(&self, cx: &App) -> Value {
        let mut tabs = Vec::new();
        let mut current = 0;
        for (i, tab) in self.tabs.iter().enumerate() {
            let mut panes = Vec::new();
            let Some(layout) = self.layout_record(&tab.layout, &mut panes, cx) else {
                continue;
            };
            if i == self.current {
                current = tabs.len();
            }
            tabs.push(json!({
                "name": tab.name,
                "zoom": tab.zoom,
                "active": panes.iter().position(|id| *id == tab.active).unwrap_or(0),
                "layout": layout,
            }));
        }
        json!({ "current": current, "tabs": tabs })
    }

    fn layout_record(&self, layout: &Layout, panes: &mut Vec<Id>, cx: &App) -> Option<Value> {
        match layout {
            Layout::Pane(id) => {
                let pane = self.panes.get(id)?.read(cx).reopen_record()?;
                panes.push(*id);
                Some(json!({ "pane": pane }))
            }
            Layout::Split {
                axis,
                ratio,
                first,
                second,
                ..
            } => match (
                self.layout_record(first, panes, cx),
                self.layout_record(second, panes, cx),
            ) {
                (Some(first), Some(second)) => Some(json!({
                    "axis": if *axis == Axis::Across { "across" } else { "down" },
                    "ratio": ratio,
                    "first": first,
                    "second": second,
                })),
                (one, other) => one.or(other),
            },
        }
    }

    /// Reopen all tabs from last session: the first window's tabs join this window,
    /// and each other window opens again with its own.
    pub(super) fn reopen_last_session(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        let last = cx.default_global::<LastSession>();
        let (Some(mut windows), file) = (last.windows.take(), last.file.take()) else {
            return;
        };
        if let Some(file) = file {
            cx.background_executor()
                .spawn(async move { std::fs::remove_file(file) })
                .detach();
        }
        if windows.is_empty() {
            return;
        }
        let first = windows.remove(0);
        self.reopen_window(&first, w, cx);
        if !windows.is_empty() {
            cx.defer(move |cx| {
                for record in windows {
                    if let Ok(handle) = crate::open_workspace(false, cx) {
                        let _ = handle.update(cx, |s, w, cx| s.reopen_window(&record, w, cx));
                    }
                }
            });
        }
        cx.notify();
    }

    /// Rebuild a recorded window's tabs after this window's own. Local shells are
    /// ready at once; a tab with Outpost sessions is added once they attached, after
    /// the tabs before it, so the tabs keep their order.
    pub(super) fn reopen_window(&mut self, record: &Value, w: &mut Window, cx: &mut Context<Self>) {
        let batch = next_id();
        let current = record["current"].as_u64().unwrap_or(0) as usize;
        for (i, tab) in items(&record["tabs"]).iter().enumerate() {
            let mut reopened = ReopenTab {
                layout: None,
                name: strval(tab, "name"),
                zoom: tab["zoom"] == true,
                active: tab["active"].as_u64().unwrap_or(0) as usize,
                current: i == current,
                waiting: HashSet::new(),
            };
            reopened.layout =
                self.reopen_layout(&tab["layout"], batch, &mut reopened.waiting, w, cx);
            if reopened.layout.is_some() {
                self.reopening.tabs.push(reopened);
            }
        }
        self.add_reopened_tabs(w, cx);
        cx.spawn_in(w, async move |this, cx| {
            cx.background_executor().timer(REOPEN_TIMEOUT).await;
            let _ = this.update_in(cx, |s, w, cx| {
                let late: Vec<u64> = s
                    .reopening
                    .slots
                    .iter()
                    .filter(|(_, slot)| slot.batch == batch)
                    .map(|(n, _)| *n)
                    .collect();
                for slot in late {
                    s.reopen_failed(slot, "Its server did not answer in time.", w, cx);
                }
            });
        })
        .detach();
    }

    fn reopen_layout(
        &mut self,
        node: &Value,
        batch: Id,
        waiting: &mut HashSet<u64>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Layout> {
        let pane = &node["pane"];
        if pane.is_object() {
            let id = self.id();
            if let Some(local) = pane.get("local") {
                let shell = strval(local, "shell");
                if shell.is_empty() {
                    return None;
                }
                let args: Vec<String> = items(&local["args"])
                    .iter()
                    .filter_map(|a| a.as_str().map(str::to_owned))
                    .collect();
                let p = Pane::local(&shell, &args, &home_dir(), self.prefs.font_size, w, cx);
                self.adopt(id, p, w, cx);
            } else {
                let session = strval(pane, "session");
                if session.is_empty() {
                    return None;
                }
                let slot = next_id() as u64;
                let title = strval(pane, "title");
                self.reopening.slots.insert(
                    slot,
                    ReopenSlot {
                        pane: id,
                        title,
                        batch,
                    },
                );
                waiting.insert(slot);
                self.call(json!({ "op": "reopen", "session": session, "slot": slot }));
            }
            return Some(Layout::Pane(id));
        }
        let first = self.reopen_layout(&node["first"], batch, waiting, w, cx);
        let second = self.reopen_layout(&node["second"], batch, waiting, w, cx);
        match (first, second) {
            (Some(first), Some(second)) => Some(Layout::Split {
                id: self.id(),
                axis: if node["axis"] == "down" {
                    Axis::Down
                } else {
                    Axis::Across
                },
                ratio: node["ratio"].as_f64().unwrap_or(0.5).clamp(0.05, 0.95) as f32,
                first: Box::new(first),
                second: Box::new(second),
            }),
            (one, other) => one.or(other),
        }
    }

    /// A pane joins the workspace before its tab does, so its output is kept.
    fn adopt(&mut self, id: Id, p: Entity<Pane>, w: &mut Window, cx: &mut Context<Self>) {
        let sound = self.prefs.sound;
        let history = self.prefs.history();
        p.update(cx, |p, _| {
            p.sound = sound;
            p.set_scrollback(history);
        });
        self.watch(id, &p, w, cx);
        self.panes.insert(id, p);
    }

    /// The session service attached a reopened session: its pane takes the place its tab kept.
    /// False when no tab waits for it any more, and it opens as a tab of its own.
    pub(super) fn reopen_attached(
        &mut self,
        slot: u64,
        n: u64,
        p: Entity<Pane>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), Entity<Pane>> {
        let Some(reserved) = self.reopening.slots.remove(&slot) else {
            return Err(p);
        };
        self.adopt(reserved.pane, p, w, cx);
        self.remote.insert(n, reserved.pane);
        self.reopen_settled(slot, None, w, cx);
        Ok(())
    }

    /// The session is open in another pane already, or could not be reopened: its tab
    /// goes on without it.
    pub(super) fn reopen_skipped(&mut self, slot: u64, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(reserved) = self.reopening.slots.remove(&slot) {
            self.reopen_settled(slot, Some(reserved.pane), w, cx);
        }
    }

    pub(super) fn reopen_failed(
        &mut self,
        slot: u64,
        message: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reserved) = self.reopening.slots.remove(&slot) {
            let title = if reserved.title.is_empty() {
                "A session".to_owned()
            } else {
                reserved.title
            };
            self.reopening.failures.push(format!("{title}: {message}"));
            self.reopen_settled(slot, Some(reserved.pane), w, cx);
        }
    }

    fn reopen_settled(
        &mut self,
        slot: u64,
        dropped: Option<Id>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for tab in &mut self.reopening.tabs {
            if tab.waiting.remove(&slot)
                && let Some(id) = dropped
            {
                tab.layout = tab.layout.take().and_then(|layout| layout.remove(id));
            }
        }
        self.add_reopened_tabs(w, cx);
    }

    /// Add the reopened tabs that are ready, in order, up to the first still waiting.
    fn add_reopened_tabs(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        while self
            .reopening
            .tabs
            .first()
            .is_some_and(|t| t.waiting.is_empty())
        {
            let tab = self.reopening.tabs.remove(0);
            let Some(layout) = tab.layout else {
                continue;
            };
            let mut order = Vec::new();
            layout.pane_order(&mut order);
            let active = order.get(tab.active).copied().unwrap_or(order[0]);
            self.tabs.push(Tab {
                id: next_id(),
                layout,
                active,
                name: tab.name,
                zoom: tab.zoom && order.len() > 1,
            });
            if tab.current || self.page != Page::Terminal {
                self.select(active, w, cx);
            }
        }
        if self.reopening.tabs.is_empty() && !self.reopening.failures.is_empty() {
            let failures = std::mem::take(&mut self.reopening.failures);
            self.show_error("Could not reopen every tab", failures.join("\n"), w, cx);
        }
        cx.notify();
    }
}
