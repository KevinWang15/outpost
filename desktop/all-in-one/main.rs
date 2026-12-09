#![cfg_attr(windows, windows_subsystem = "windows")]
use anyhow::{Context, Result, bail};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::{
    fs::{self, File},
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const PORT: u16 = 6620;

fn directory() -> Result<PathBuf> {
    let base = directories::BaseDirs::new().context("Find the user's application data")?;
    let dir = base.data_local_dir().join("Outpost All-in-One");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn parse_http_json(raw: &[u8]) -> Option<serde_json::Value> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let header = std::str::from_utf8(&raw[..split]).ok()?;
    let status = header.lines().next()?.split_whitespace().nth(1)?;
    if status != "200" {
        return None;
    }
    serde_json::from_slice(&raw[split + 4..]).ok()
}

/// Fast loopback probe using plain HTTP/1.0 over TCP (no TLS/root-cert init).
fn probe_running() -> Result<bool> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, PORT));
    #[cfg(windows)]
    {
        // On Windows, TcpStream::connect_timeout stalls ~500-1000ms on a closed loopback port
        // while TcpListener::bind (without SO_REUSEADDR) returns immediately if free.
        if let Ok(listener) = TcpListener::bind(addr) {
            drop(listener);
            return Ok(false);
        }
    }
    let mut stream = match TcpStream::connect_timeout(&addr, Duration::from_millis(500)) {
        Ok(stream) => stream,
        Err(err) if err.kind() == std::io::ErrorKind::ConnectionRefused => return Ok(false),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            if TcpListener::bind(addr).is_ok() {
                return Ok(false);
            }
            match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
                Ok(stream) => stream,
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => return Ok(false),
                Err(e) => return Err(e).context("Port 6620 is unavailable"),
            }
        }
        Err(err) => return Err(err.into()),
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.write_all(
        b"GET /api/auth/session HTTP/1.0\r\nHost: 127.0.0.1:6620\r\nConnection: close\r\n\r\n",
    );
    let mut raw = Vec::new();
    let _ = stream.take(8192).read_to_end(&mut raw);
    let session = parse_http_json(&raw);
    if matches!(session, Some(s) if s["mode"] == "local" && s.get("user").is_some_and(|v| v.is_null()))
    {
        Ok(true)
    } else {
        bail!("Port 6620 is occupied. Outpost could not confirm a local-mode server there.")
    }
}

fn find_server_binary(exe: &Path) -> Result<PathBuf> {
    if let Some(override_bin) = std::env::var_os("OUTPOST_SERVER_BIN") {
        let path = PathBuf::from(override_bin);
        if path.is_file() {
            return Ok(path);
        }
        bail!("Configured OUTPOST_SERVER_BIN not found: {}", path.display());
    }
    let bin = exe.parent().context("Find application directory")?;
    let name = if cfg!(windows) { "outpost-server.exe" } else { "outpost-server" };
    let candidates = [
        bin.join(name),
        bin.join("../Resources").join(name),
        bin.join("resources").join(name),
    ];
    for candidate in &candidates {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    bail!(
        "Bundled Outpost server binary not found beside {}",
        exe.display()
    )
}

fn find_machine_assets_dir(exe: &Path) -> Option<PathBuf> {
    if std::env::var_os("OUTPOST_TERMINAL_ASSET_DIR").is_some() {
        return None;
    }
    let bin = exe.parent()?;
    [
        bin.join("machine-assets"),
        bin.join("machine"),
        bin.join("../Resources/machine-assets"),
        bin.join("../Resources/machine"),
        bin.join("resources/machine-assets"),
        bin.join("resources/machine"),
    ]
    .into_iter()
    .find(|dir| dir.is_dir())
}

fn find_linux_helper_bin_dir(exe: &Path) -> Option<PathBuf> {
    if std::env::var_os("OUTPOST_LOCAL_HELPER_BIN").is_some() {
        return None;
    }
    let bin = exe.parent()?;
    [
        bin.join("../Resources/linux-desktop/bin"),
        bin.join("resources/linux-desktop/bin"),
    ]
    .into_iter()
    .find(|dir| dir.join("Xvfb").is_file())
}

fn server_command(exe: &Path) -> Result<Command> {
    let server = find_server_binary(exe)?;
    let mut cmd = Command::new(server);
    cmd.arg("--supervise-local");
    if let Some(assets) = find_machine_assets_dir(exe) {
        cmd.env("OUTPOST_TERMINAL_ASSET_DIR", assets);
    }
    if let Some(helpers) = find_linux_helper_bin_dir(exe) {
        cmd.env("OUTPOST_LOCAL_HELPER_BIN", helpers);
    }
    Ok(cmd)
}

#[cfg(windows)]
fn detach_standard_handles() -> Result<()> {
    use std::io::{stderr, stdin, stdout};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };

    // CreateProcess inherits other inheritable handles even with redirected stdio.
    // Keep the background server from holding the launcher's caller's pipes open.
    for handle in [
        stdin().as_raw_handle(),
        stdout().as_raw_handle(),
        stderr().as_raw_handle(),
    ] {
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            // SAFETY: these are borrowed process standard handles; ownership stays with std.
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
                return Err(std::io::Error::last_os_error())
                    .context("Detach the local server from the terminal");
            }
        }
    }
    Ok(())
}

fn ensure(on_starting: impl Fn()) -> Result<()> {
    if probe_running()? {
        return Ok(());
    }
    on_starting();
    let dir = directory()?;
    let log = dir.join("server-startup.log");
    let mut cmd = server_command(&std::env::current_exe()?)?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Detach completely into a new session + process group (no controlling TTY),
        // preventing SIGTTIN/SIGTTOU/SIGHUP when the detached server outlives the launcher
        // or spawns login shells for local machine setup.
        // SAFETY: `setsid()` is async-signal-safe and called in the forked child before exec.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        detach_standard_handles()?;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    let mut child = cmd
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(File::options().create(true).append(true).open(&log)?)
        .stderr(File::options().create(true).append(true).open(&log)?)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if probe_running()? {
            return Ok(());
        }
        if let Some(status) = child.try_wait()?
            && status.code() != Some(75)
        {
            bail!("Local server startup failed. See {}", log.display());
        }
        if Instant::now() >= deadline {
            bail!("Local server startup timed out. See {}", log.display());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--ensure-server") => ensure(|| {}),
        _ => {
            outpost_desktop::run_all_in_one(Box::new(|on_starting| {
                ensure(on_starting).map_err(|e| format!("{e:#}"))
            }));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{find_server_binary, parse_http_json};

    #[test]
    fn parse_http_json_checks_status_and_parses_local_session() {
        let ok = b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"mode\":\"local\",\"user\":null}";
        assert_eq!(parse_http_json(ok).unwrap()["mode"], "local");

        let not_ok = b"HTTP/1.1 503 Service Unavailable\r\n\r\n{\"mode\":\"local\",\"user\":null}";
        assert!(parse_http_json(not_ok).is_none());

        let invalid = b"HTTP/1.1 200 OK\r\n\r\nnot-json";
        assert!(parse_http_json(invalid).is_none());
    }

    #[test]
    fn find_server_binary_locates_sibling_outpost_server() {
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) { "outpost-server.exe" } else { "outpost-server" };
        let server = dir.path().join(name);
        std::fs::write(&server, b"stub").unwrap();
        let exe = dir.path().join("outpost-all-in-one");
        assert_eq!(find_server_binary(&exe).unwrap(), server);
    }
}
