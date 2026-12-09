//! Bounded, short-lived newline-delimited JSON-RPC 2.0 client over stdio
//! (used for `codex app-server` `hooks/list`, `kimi acp`, `dsh --profile acp`, `agy acp`).

use crate::error::{MachineError, MachineResult};
use crate::processes::platform_command;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, Mutex};

const MAX_LINE_BYTES: usize = 1024 * 1024;

type WaiterMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// Cloneable handle for calling methods on a running JSON-RPC subprocess.
#[derive(Clone)]
pub struct JsonRpcClient {
    write_tx: mpsc::UnboundedSender<String>,
    waiters: WaiterMap,
    next_id: Arc<AtomicU64>,
    failure: Arc<Mutex<Option<String>>>,
}

impl JsonRpcClient {
    pub fn notify(&self, method: &str, params: Value) {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        if let Ok(line) = serde_json::to_string(&msg) {
            let _ = self.write_tx.send(line);
        }
    }

    pub async fn call(&self, method: &str, params: Value) -> MachineResult<Value> {
        if let Some(ref err) = *self.failure.lock().await {
            return Err(MachineError::conflict(err.clone()));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().await.insert(id, tx);
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let line = serde_json::to_string(&msg)?;
        if self.write_tx.send(line).is_err() {
            self.waiters.lock().await.remove(&id);
            return Err(MachineError::conflict(
                "The coding tool exited during session setup.",
            ));
        }
        match rx.await {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(msg)) => Err(MachineError::conflict(msg)),
            Err(_) => Err(MachineError::conflict(
                "The coding tool exited during session setup.",
            )),
        }
    }
}

pub struct JsonRpcProcess {
    child: Child,
    client: JsonRpcClient,
    reader_task: tokio::task::JoinHandle<()>,
    writer_task: tokio::task::JoinHandle<()>,
    timeout_task: tokio::task::JoinHandle<()>,
}

impl JsonRpcProcess {
    pub fn spawn(
        command: &[String],
        env: &BTreeMap<String, String>,
        cwd: &Path,
        timeout: Duration,
    ) -> MachineResult<Self> {
        if command.is_empty() {
            return Err(MachineError::bad_request("Empty RPC command."));
        }
        let (prog, argv) = platform_command(Path::new(&command[0]), &command[1..]);
        let mut cmd = Command::new(prog);
        cmd.args(argv)
            .current_dir(cwd)
            .env_clear()
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| {
            MachineError::conflict(format!("Could not start the coding tool: {e}"))
        })?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| MachineError::internal("Missing RPC stdin pipe."))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| MachineError::internal("Missing RPC stdout pipe."))?;

        let (write_tx, mut write_rx) = mpsc::unbounded_channel::<String>();
        let waiters: WaiterMap = Arc::new(Mutex::new(HashMap::new()));
        let failure: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let writer_task = tokio::spawn(async move {
            while let Some(line) = write_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    break;
                }
            }
        });

        let w_reader = waiters.clone();
        let f_reader = failure.clone();
        let tx_reader = write_tx.clone();
        let reader_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf).await {
                    Ok(0) => {
                        fail_all(
                            &f_reader,
                            &w_reader,
                            "The coding tool exited during session setup. Check its configuration and login.",
                        )
                        .await;
                        break;
                    }
                    Ok(_) => {
                        if buf.len() > MAX_LINE_BYTES {
                            fail_all(
                                &f_reader,
                                &w_reader,
                                "The coding tool sent too large a response.",
                            )
                            .await;
                            break;
                        }
                        let trimmed = String::from_utf8_lossy(&buf);
                        let trimmed = trimmed.trim_end_matches(['\r', '\n']);
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                            fail_all(
                                &f_reader,
                                &w_reader,
                                "The coding tool sent an invalid protocol response.",
                            )
                            .await;
                            break;
                        };
                        let Some(obj) = msg.as_object() else {
                            continue;
                        };
                        if let Some(id) = obj.get("id").and_then(Value::as_u64)
                            && (obj.contains_key("result") || obj.contains_key("error"))
                        {
                            let tx = w_reader.lock().await.remove(&id);
                            if let Some(tx) = tx {
                                if let Some(err) = obj.get("error").and_then(Value::as_object) {
                                    let emsg = err
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("Unknown error");
                                    let short: String = emsg.chars().take(280).collect();
                                    let _ = tx.send(Err(format!(
                                        "The coding tool refused the request: {short}"
                                    )));
                                } else if let Some(res) = obj.get("result")
                                    && res.is_object()
                                {
                                    let _ = tx.send(Ok(res.clone()));
                                } else {
                                    let _ = tx.send(Err(
                                        "The coding tool sent an invalid protocol result.".into(),
                                    ));
                                }
                            }
                        } else if obj.contains_key("id") && obj.contains_key("method") {
                            let reply = json!({
                                "jsonrpc": "2.0",
                                "id": obj["id"],
                                "error": { "code": -32601, "message": "Not supported" }
                            });
                            if let Ok(line) = serde_json::to_string(&reply) {
                                let _ = tx_reader.send(line);
                            }
                        }
                    }
                    Err(_) => {
                        fail_all(
                            &f_reader,
                            &w_reader,
                            "The coding tool exited during session setup. Check its configuration and login.",
                        )
                        .await;
                        break;
                    }
                }
            }
        });

        let w_timeout = waiters.clone();
        let f_timeout = failure.clone();
        let timeout_task = tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            fail_all(
                &f_timeout,
                &w_timeout,
                "The coding tool did not finish session setup in time. Check its configuration and login.",
            )
            .await;
        });

        Ok(Self {
            child,
            client: JsonRpcClient {
                write_tx,
                waiters,
                next_id: Arc::new(AtomicU64::new(0)),
                failure,
            },
            reader_task,
            writer_task,
            timeout_task,
        })
    }

    pub fn client(&self) -> JsonRpcClient {
        self.client.clone()
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.client.notify(method, params);
    }

    pub async fn call(&self, method: &str, params: Value) -> MachineResult<Value> {
        self.client.call(method, params).await
    }

    pub async fn close(mut self) {
        self.timeout_task.abort();
        self.reader_task.abort();
        drop(self.client);
        let _ = tokio::time::timeout(Duration::from_millis(200), self.writer_task).await;
        let _pid = self.child.id();
        if let Ok(Ok(_)) = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await {
            return;
        }
        #[cfg(unix)]
        if let Some(p) = _pid {
            unsafe {
                libc::kill(-(p as libc::pid_t), libc::SIGKILL);
            }
        }
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

async fn fail_all(failure: &Arc<Mutex<Option<String>>>, waiters: &WaiterMap, msg: &str) {
    let mut fg = failure.lock().await;
    if fg.is_none() {
        *fg = Some(msg.to_owned());
    }
    let reason = fg.clone().unwrap_or_else(|| msg.to_owned());
    drop(fg);
    let mut wg = waiters.lock().await;
    for (_, tx) in wg.drain() {
        let _ = tx.send(Err(reason.clone()));
    }
}

/// Spawn `command`, execute `work`, and guarantee process-group teardown afterward.
pub async fn with_rpc<T, F, Fut>(
    command: &[String],
    env: &BTreeMap<String, String>,
    cwd: &Path,
    work: F,
) -> MachineResult<T>
where
    F: FnOnce(JsonRpcClient) -> Fut,
    Fut: std::future::Future<Output = MachineResult<T>>,
{
    let rpc = JsonRpcProcess::spawn(command, env, cwd, Duration::from_secs(18))?;
    let client = rpc.client();
    let res = work(client).await;
    rpc.close().await;
    res
}
