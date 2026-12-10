//! Background machine software installation supervisor with per-target critical sections,
//! disjoint tool concurrency, exclusive core setup, 256 KiB rolling log buffers, and NDJSON streaming.

use crate::activity_bus::{ActivityBus, LogInput};
use crate::auth::Owner;
use crate::error::{ServerError, ServerResult};
use crate::sessions::TargetContext;
use crate::signed::now_iso;
use crate::software::{visible_software, SoftwareClient};
use bytes::Bytes;
use futures_util::Stream;
use outpost_protocol::logs::{LogDetailValue, LogKind, LogLevel};
use outpost_protocol::target::{
    Installation, InstallationEvent, InstallationStatus, SoftwareId,
};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::{mpsc, Notify};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const LOG_LIMIT: usize = 256 * 1024;
const FINISHED_HISTORY_LIMIT: usize = 16;

fn target_key(owner: &Owner, target_id: &str) -> String {
    format!("{}\0{target_id}", owner.user_id)
}

fn same_software(a: &[SoftwareId], b: &[SoftwareId]) -> bool {
    a.len() == b.len() && a.iter().all(|id| b.contains(id))
}

fn overlaps_software(a: &[SoftwareId], b: &[SoftwareId]) -> bool {
    a.iter().any(|id| b.contains(id))
}

fn includes_core(ids: &[SoftwareId]) -> bool {
    ids.iter().any(|id| SoftwareId::CORE.contains(id))
}

fn describe_software(ids: &[SoftwareId]) -> String {
    visible_software(ids)
        .into_iter()
        .map(|s| s.label())
        .collect::<Vec<_>>()
        .join(", ")
}

struct JobState {
    installation: Installation,
    output: String,
    omitted: bool,
    subscribers: Vec<mpsc::Sender<Bytes>>,
}

struct Job {
    state: Mutex<JobState>,
    cancel: CancellationToken,
    done: Arc<Notify>,
}

impl Job {
    fn snapshot(&self) -> Installation {
        self.state.lock().installation.clone()
    }

    fn emit(&self, event: &InstallationEvent) {
        let Ok(mut line) = serde_json::to_string(event) else { return };
        line.push('\n');
        let bytes = Bytes::from(line);
        let mut g = self.state.lock();
        g.subscribers.retain(|tx| tx.try_send(bytes.clone()).is_ok());
    }

    fn append_output(&self, text: &str) {
        {
            let mut g = self.state.lock();
            if g.output.len() + text.len() > LOG_LIMIT {
                g.omitted = true;
            }
            g.output.push_str(text);
            if g.output.len() > LOG_LIMIT {
                let keep_from = g.output.len() - LOG_LIMIT;
                let cut = g.output.ceil_char_boundary(keep_from);
                g.output.drain(..cut);
            }
        }
        self.emit(&InstallationEvent::Output { text: text.to_owned() });
    }
}

pub struct Installations {
    software: Arc<SoftwareClient>,
    activity: Arc<ActivityBus>,
    jobs: Mutex<HashMap<String, Vec<Arc<Job>>>>,
    target_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    closed: Mutex<bool>,
}

impl Installations {
    pub fn new(software: Arc<SoftwareClient>, activity: Arc<ActivityBus>) -> Self {
        Self {
            software,
            activity,
            jobs: Mutex::new(HashMap::new()),
            target_locks: Mutex::new(HashMap::new()),
            closed: Mutex::new(false),
        }
    }

    fn lock_for(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut g = self.target_locks.lock();
        g.entry(key.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub fn latest(&self, owner: &Owner, target_id: &str) -> Option<Installation> {
        let key = target_key(owner, target_id);
        self.jobs
            .lock()
            .get(&key)
            .and_then(|v| v.first())
            .map(|j| j.snapshot())
    }

    pub fn list(&self, owner: &Owner, target_id: &str) -> Vec<Installation> {
        let key = target_key(owner, target_id);
        self.jobs
            .lock()
            .get(&key)
            .map(|v| v.iter().map(|j| j.snapshot()).collect())
            .unwrap_or_default()
    }

    pub fn has_running(&self, owner: &Owner, target_id: &str) -> bool {
        let key = target_key(owner, target_id);
        self.jobs.lock().get(&key).is_some_and(|v| {
            v.iter()
                .any(|j| j.snapshot().status == InstallationStatus::Running)
        })
    }

    pub async fn wait_for_core(
        &self,
        owner: &Owner,
        target_id: &str,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<()> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(ServerError::cancelled("The operation was cancelled."));
        }
        let running_core = {
            let key = target_key(owner, target_id);
            self.jobs.lock().get(&key).and_then(|list| {
                list.iter()
                    .find(|j| {
                        let s = j.snapshot();
                        s.status == InstallationStatus::Running && includes_core(&s.software)
                    })
                    .cloned()
            })
        };
        let Some(job) = running_core else {
            return Ok(());
        };
        let notified = job.done.notified();
        if job.snapshot().status != InstallationStatus::Running {
            return Ok(());
        }
        tokio::select! {
            _ = notified => Ok(()),
            _ = async {
                if let Some(c) = cancel {
                    c.cancelled().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => Err(ServerError::cancelled("The operation was cancelled.")),
        }
    }

    pub async fn dismiss(
        &self,
        owner: &Owner,
        target_id: &str,
        installation_id: Option<&str>,
    ) -> ServerResult<()> {
        let key = target_key(owner, target_id);
        let lock = self.lock_for(&key);
        let _guard = lock.lock().await;
        let mut map = self.jobs.lock();
        let Some(existing) = map.get(&key) else {
            return Ok(());
        };
        let next: Vec<Arc<Job>> = if let Some(id) = installation_id {
            if let Some(found) = existing.iter().find(|j| j.snapshot().id == id) {
                if found.snapshot().status == InstallationStatus::Running {
                    return Err(ServerError::conflict(
                        "Cannot dismiss a setup while it is still running.",
                    ));
                }
                existing.iter().filter(|j| j.snapshot().id != id).cloned().collect()
            } else {
                return Ok(());
            }
        } else {
            existing
                .iter()
                .filter(|j| j.snapshot().status != InstallationStatus::Failed)
                .cloned()
                .collect()
        };
        if next.is_empty() {
            map.remove(&key);
        } else {
            map.insert(key, next);
        }
        Ok(())
    }

    pub async fn remove_target<F, Fut>(
        &self,
        owner: &Owner,
        target_id: &str,
        remove_fn: F,
    ) -> ServerResult<()>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = ServerResult<()>>,
    {
        let key = target_key(owner, target_id);
        let lock = self.lock_for(&key);
        let _guard = lock.lock().await;
        let running: Vec<Arc<Job>> = self
            .jobs
            .lock()
            .get(&key)
            .map(|list| {
                list.iter()
                    .filter(|j| j.snapshot().status == InstallationStatus::Running)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for job in &running {
            job.cancel.cancel();
        }
        for job in &running {
            let fut = job.done.notified();
            if job.snapshot().status == InstallationStatus::Running {
                fut.await;
            }
        }
        remove_fn().await?;
        self.jobs.lock().remove(&key);
        self.software.invalidate(&owner.user_id, target_id);
        Ok(())
    }

    pub async fn start(
        &self,
        ctx: TargetContext,
        requested: Option<Vec<SoftwareId>>,
    ) -> ServerResult<Installation> {
        let key = target_key(&ctx.owner, ctx.target.id());
        let lock = self.lock_for(&key);
        let _guard = lock.lock().await;

        if *self.closed.lock() {
            return Err(ServerError::service_unavailable(
                "Outpost is shutting down. No new installations can start.",
            ));
        }

        // Verify target still exists.
        let fresh_target = ctx
            .db
            .get_target(ctx.owner.user_id.clone(), ctx.target.id().to_owned())
            .await?;

        let specific = requested.as_ref().is_some_and(|r| !r.is_empty());
        let software: Vec<SoftwareId> = if let Some(ref req) = requested
            && !req.is_empty()
        {
            let mut seen = HashSet::new();
            req.iter().copied().filter(|id| seen.insert(*id)).collect()
        } else {
            SoftwareId::CORE.to_vec()
        };
        let is_core = includes_core(&software);
        let subject = specific.then(|| describe_software(&software));

        let installation = {
            let mut map = self.jobs.lock();
            let existing = map.get(&key).cloned().unwrap_or_default();
            let running: Vec<Installation> = existing
                .iter()
                .map(|j| j.snapshot())
                .filter(|s| s.status == InstallationStatus::Running)
                .collect();
            for active in &running {
                if same_software(&active.software, &software) {
                    return Ok(active.clone());
                }
            }
            if running.iter().any(|a| includes_core(&a.software)) {
                return Err(ServerError::conflict(
                    "Machine software setup is already running on this machine. Wait for it to finish first.",
                ));
            }
            if is_core && !running.is_empty() {
                return Err(ServerError::conflict(
                    "Another setup is already running on this machine. Wait for it to finish first.",
                ));
            }
            if running.iter().any(|a| overlaps_software(&a.software, &software)) {
                return Err(ServerError::conflict(
                    "A setup for this software is already running on this machine.",
                ));
            }

            let inst = Installation {
                id: Uuid::new_v4().to_string(),
                software: software.clone(),
                status: InstallationStatus::Running,
                started_at: now_iso(),
                finished_at: None,
                exit_code: None,
                error: None,
            };
            let job = Arc::new(Job {
                state: Mutex::new(JobState {
                    installation: inst.clone(),
                    output: String::new(),
                    omitted: false,
                    subscribers: Vec::new(),
                }),
                cancel: CancellationToken::new(),
                done: Arc::new(Notify::new()),
            });

            let mut next = vec![job.clone()];
            for j in existing.iter().filter(|j| j.snapshot().status == InstallationStatus::Running) {
                next.push(j.clone());
            }
            for j in existing
                .iter()
                .filter(|j| {
                    let s = j.snapshot();
                    s.status != InstallationStatus::Running && !same_software(&s.software, &software)
                })
                .take(FINISHED_HISTORY_LIMIT)
            {
                next.push(j.clone());
            }
            map.insert(key.clone(), next);

            let m_id = fresh_target.id().to_owned();
            let m_name = fresh_target.name().to_owned();
            let start_msg = match &subject {
                Some(sub) => format!("Setting up {sub} on {m_name}"),
                None => format!("Setting up {m_name}"),
            };
            self.activity.record(
                &ctx.owner,
                LogInput::info(LogKind::Machine, "installing", start_msg).machine(&m_id, &m_name),
            );

            let sw_client = self.software.clone();
            let activity = self.activity.clone();
            let job_bg = job.clone();
            let mut run_ctx = ctx;
            run_ctx.target = fresh_target;
            let sw_list = software.clone();
            tokio::spawn(async move {
                let job_out = job_bg.clone();
                let cb = Arc::new(move |text: &str| job_out.append_output(text));
                let res = sw_client
                    .setup(&run_ctx, cb, job_bg.cancel.clone(), requested.as_deref())
                    .await;
                sw_client.invalidate(&run_ctx.owner.user_id, &m_id);
                let final_inst = {
                    let mut g = job_bg.state.lock();
                    match res {
                        Ok(()) => {
                            g.installation.status = InstallationStatus::Succeeded;
                            g.installation.exit_code = Some(0);
                        }
                        Err(e) => {
                            g.installation.status = InstallationStatus::Failed;
                            g.installation.exit_code = Some(1);
                            g.installation.error = Some(e.message);
                        }
                    }
                    g.installation.finished_at = Some(now_iso());
                    g.installation.clone()
                };
                let ok = final_inst.status == InstallationStatus::Succeeded;
                let msg = if ok {
                    match &subject {
                        Some(sub) => format!("{sub} ready on {m_name}"),
                        None => format!("{m_name} is ready"),
                    }
                } else {
                    let err_txt = final_inst.error.as_deref().unwrap_or("Unknown error");
                    match &subject {
                        Some(sub) => format!("Could not set up {sub} on {m_name}: {err_txt}"),
                        None => format!("Could not set up {m_name}: {err_txt}"),
                    }
                };
                let mut log = LogInput::info(
                    LogKind::Machine,
                    if ok { "installed" } else { "install-failed" },
                    msg,
                )
                .level(if ok { LogLevel::Info } else { LogLevel::Error })
                .machine(&m_id, &m_name)
                .detail(
                    "software",
                    LogDetailValue::String(
                        sw_list
                            .iter()
                            .map(|s| s.label())
                            .collect::<Vec<_>>()
                            .join(","),
                    ),
                );
                if let Some(code) = final_inst.exit_code {
                    log = log.detail("exitCode", LogDetailValue::Number(f64::from(code)));
                }
                if let Some(ref e) = final_inst.error {
                    log = log.detail("error", LogDetailValue::String(e.clone()));
                }
                activity.record(&run_ctx.owner, log);

                job_bg.emit(&InstallationEvent::Complete { installation: final_inst });
                job_bg.state.lock().subscribers.clear();
                job_bg.done.notify_waiters();
            });

            inst
        };

        Ok(installation)
    }

    /// Subscribe to NDJSON installation events (`output` + `status`/`complete`).
    pub fn events(
        &self,
        owner: &Owner,
        target_id: &str,
        installation_id: &str,
    ) -> ServerResult<impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static> {
        let key = target_key(owner, target_id);
        let job = self
            .jobs
            .lock()
            .get(&key)
            .and_then(|v| v.iter().find(|j| j.snapshot().id == installation_id))
            .cloned()
            .ok_or_else(|| ServerError::not_found("Installation log is no longer available"))?;

        let (tx, rx) = mpsc::channel::<Bytes>(256);
        {
            let mut g = job.state.lock();
            if !g.output.is_empty() {
                let text = if g.omitted {
                    format!("[Earlier output omitted]\n{}", g.output)
                } else {
                    g.output.clone()
                };
                if let Ok(mut line) = serde_json::to_string(&InstallationEvent::Output { text }) {
                    line.push('\n');
                    let _ = tx.try_send(Bytes::from(line));
                }
            }
            let ev = if g.installation.status == InstallationStatus::Running {
                InstallationEvent::Status { installation: g.installation.clone() }
            } else {
                InstallationEvent::Complete { installation: g.installation.clone() }
            };
            if let Ok(mut line) = serde_json::to_string(&ev) {
                line.push('\n');
                let _ = tx.try_send(Bytes::from(line));
            }
            if g.installation.status == InstallationStatus::Running {
                g.subscribers.push(tx);
            }
        }

        let stream = async_stream_from_rx(rx);
        Ok(stream)
    }

    pub async fn close(&self) {
        *self.closed.lock() = true;
        let all: Vec<Arc<Job>> = self
            .jobs
            .lock()
            .values()
            .flat_map(|v| v.iter().cloned())
            .collect();
        for job in &all {
            job.cancel.cancel();
        }
        for job in &all {
            let fut = job.done.notified();
            if job.snapshot().status == InstallationStatus::Running {
                let _ = tokio::time::timeout(Duration::from_secs(5), fut).await;
            }
        }
        self.jobs.lock().clear();
    }
}

fn async_stream_from_rx(
    rx: mpsc::Receiver<Bytes>,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    tokio_stream::wrappers::ReceiverStream::new(rx)
        .map(Ok::<Bytes, std::io::Error>)
}

use std::time::Duration;
use tokio_stream::StreamExt;
