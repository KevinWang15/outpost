//! Detached local server supervisor (`outpost-server --supervise-local`) for All-in-One.
//!
//! Replaces `desktop/all-in-one/{start-server.sh,supervise.sh,start-server.ps1}` with native Rust
//! `File::try_lock()` (`flock`/`LockFileEx`), exiting with status `75` if another supervisor
//! already holds `<data_dir>/all-in-one/server.lock`.

use crate::db::ensure_private_dir;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

pub const LOCK_HELD_EXIT_CODE: i32 = 75;

pub struct SuperviseOptions {
    pub data_dir: PathBuf,
    pub port: u16,
    pub machine_assets_dir: Option<PathBuf>,
    pub client_dir: Option<PathBuf>,
}

/// Run the local server supervision loop (blocking). Never returns `Ok(0)` unless the child
/// server exited cleanly with code 0 or a termination signal was received. Returns `Ok(75)` if
/// another supervisor holds the lock.
pub fn run_supervise_local(opts: SuperviseOptions) -> anyhow::Result<i32> {
    ensure_private_dir(&opts.data_dir)?;
    let aio_dir = opts.data_dir.join("all-in-one");
    ensure_private_dir(&aio_dir)?;
    let lock_path = aio_dir.join("server.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o600));
    }

    match lock_file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(LOCK_HELD_EXIT_CODE),
        Err(e) => return Err(e.into()),
    }

    let exe = std::env::current_exe()?;
    let exe_dir = exe.parent().map(Path::to_path_buf);

    let asset_dir = opts.machine_assets_dir.or_else(|| {
        exe_dir.as_ref().and_then(|d| {
            [d.join("machine-assets"), d.join("machine")]
                .into_iter()
                .find(|p| p.is_dir())
        })
    });

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let code = rt.block_on(supervise_loop(exe, opts.data_dir, opts.port, asset_dir, opts.client_dir))?;
    // Keep lock_file open until after the child server has exited.
    drop(lock_file);
    Ok(code)
}

async fn supervise_loop(
    exe: PathBuf,
    data_dir: PathBuf,
    port: u16,
    asset_dir: Option<PathBuf>,
    client_dir: Option<PathBuf>,
) -> anyhow::Result<i32> {
    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();

    loop {
        let started = Instant::now();
        let mut cmd = tokio::process::Command::new(&exe);
        if let Some(ref cdir) = client_dir {
            cmd.arg("--client-dir").arg(cdir);
        }
        cmd.env("OUTPOST_MODE", "local")
            .env("PORT", port.to_string())
            .env("OUTPOST_DATA_DIR", &data_dir)
            .env_remove("OUTPOST_MACHINE_ORIGIN")
            .env_remove("OUTPOST_TRUST_PROXY")
            .env_remove("HOST")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if let Some(ref adir) = asset_dir {
            cmd.env("OUTPOST_TERMINAL_ASSET_DIR", adir);
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn()?;
        let stop = async {
            let ctrl_c = tokio::signal::ctrl_c();
            tokio::select! {
                _ = ctrl_c => {}
                _ = async {
                    #[cfg(unix)]
                    if let Some(ref mut s) = sigterm {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                    #[cfg(not(unix))]
                    std::future::pending::<()>().await;
                } => {}
            }
        };

        tokio::select! {
            res = child.wait() => {
                let status = res?;
                if status.success() {
                    return Ok(0);
                }
                // Surface startup/configuration errors immediately; only restart after stable runtime.
                if started.elapsed() < Duration::from_secs(10) {
                    return Ok(status.code().unwrap_or(1));
                }
            }
            _ = stop => {
                terminate_child(&mut child).await;
                return Ok(0);
            }
        }

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
            _ = async {
                let ctrl_c = tokio::signal::ctrl_c();
                tokio::select! {
                    _ = ctrl_c => {}
                    _ = async {
                        #[cfg(unix)]
                        if let Some(ref mut s) = sigterm {
                            s.recv().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                        #[cfg(not(unix))]
                        std::future::pending::<()>().await;
                    } => {}
                }
            } => return Ok(0),
        }
    }
}

async fn terminate_child(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // SAFETY: sending SIGTERM to our direct child PID.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = child.start_kill();
    }

    if tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
}
