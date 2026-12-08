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

fn server_command(exe: &Path) -> Result<Command> {
    let bin = exe.parent().context("Find application resources")?;
    #[cfg(not(windows))]
    {
        let resources = bin.join("../Resources/local-server");
        let mut cmd = Command::new("/bin/sh");
        cmd.arg(resources.join("start-server.sh")).arg(resources);
        Ok(cmd)
    }
    #[cfg(windows)]
    {
        let powershell = PathBuf::from(std::env::var_os("SystemRoot").context("Find Windows")?)
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let mut cmd = Command::new(powershell);
        // Windows PowerShell 5.1 must discover its own modules even when launched from PowerShell 7.
        cmd.env_remove("PSModulePath");
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(bin.join("resources/windows-server/start-server.ps1"));
        Ok(cmd)
    }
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
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        detach_standard_handles()?;
        // Windows PowerShell exits without executing the script under DETACHED_PROCESS.
        // Give it a hidden console and its own group so it outlives the terminal.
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
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if probe_running()? {
            return Ok(());
        }
        if let Some(status) = child.try_wait()?
            && status.code() != Some(75)
        {
            bail!("Local server setup failed. See {}", log.display());
        }
        if Instant::now() >= deadline {
            bail!("Local server startup timed out. See {}", log.display());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--ensure-server") => ensure(|| {}),
        _ => {
            outpost_desktop::run_all_in_one(Box::new(|on_starting| {
                ensure(move || on_starting()).map_err(|e| format!("{e:#}"))
            }));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_http_json;

    #[test]
    fn parse_http_json_checks_status_and_parses_local_session() {
        let ok = b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"mode\":\"local\",\"user\":null}";
        assert_eq!(parse_http_json(ok).unwrap()["mode"], "local");

        let not_ok = b"HTTP/1.1 503 Service Unavailable\r\n\r\n{\"mode\":\"local\",\"user\":null}";
        assert!(parse_http_json(not_ok).is_none());

        let invalid = b"HTTP/1.1 200 OK\r\n\r\nnot-json";
        assert!(parse_http_json(invalid).is_none());
    }
}
