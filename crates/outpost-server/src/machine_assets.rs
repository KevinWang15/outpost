//! 6-target Rust machine binary asset management (`linux-x64`, `linux-arm64`, `darwin-x64`,
//! `darwin-arm64`, `windows-x64`, `windows-arm64`) and simplified zero-glibc-detection installers.

use crate::db::{ensure_private_dir, hex_lower, sha256_hex};
use crate::error::{ServerError, ServerResult};
use crate::transport::{
    run_command, shell_quote, windows_machine_executable, CommandSpec, CommandStdin, RunOptions,
};
use futures_util::StreamExt;
use outpost_protocol::machine::MACHINE_PROTOCOL_VERSION;
use outpost_protocol::target::SoftwareId;
use outpost_protocol::WORKSPACE_VERSION;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

pub const DEFAULT_RELEASE_BASE: &str =
    "https://github.com/kevinwang15/outpost/releases/latest/download";

pub const SUPPORTED_PLATFORMS: [&str; 6] = [
    "linux-x64",
    "linux-arm64",
    "darwin-x64",
    "darwin-arm64",
    "windows-x64",
    "windows-arm64",
];

pub fn validate_platform(value: &str) -> ServerResult<&'static str> {
    SUPPORTED_PLATFORMS
        .iter()
        .copied()
        .find(|&p| p == value)
        .ok_or_else(|| {
            ServerError::bad_request("Unsupported machine operating system or architecture.")
        })
}

pub fn asset_filename(platform: &str) -> String {
    if platform.starts_with("windows-") {
        format!("outpost-terminal-{platform}.exe")
    } else {
        format!("outpost-terminal-{platform}")
    }
}

#[derive(Debug, Clone)]
pub struct MachineAsset {
    pub path: PathBuf,
    pub sha256: String,
}

fn parse_checksum(manifest: &str, filename: &str) -> ServerResult<String> {
    let mut found: Vec<&str> = Vec::new();
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.len() < 67 {
            continue;
        }
        let (hash, rest) = trimmed.split_at(64);
        if !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            continue;
        }
        let rest = rest
            .strip_prefix("  ")
            .or_else(|| rest.strip_prefix(" *"))
            .unwrap_or("");
        if rest == filename {
            found.push(hash);
        }
    }
    if found.len() != 1 {
        return Err(ServerError::bad_gateway(format!(
            "Expected one SHA-256 checksum for {filename}."
        )));
    }
    Ok(found[0].to_owned())
}

async fn hash_file_sha256(path: &Path) -> ServerResult<String> {
    let mut f = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

pub struct MachineAssets {
    directory: PathBuf,
    env: HashMap<String, String>,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl MachineAssets {
    pub fn new(directory: PathBuf, env: HashMap<String, String>) -> Self {
        Self { directory, env, locks: Mutex::new(HashMap::new()) }
    }

    pub async fn service(&self, platform: &str) -> ServerResult<MachineAsset> {
        let platform_id = validate_platform(platform)?;
        let file = asset_filename(platform_id);
        let lock = {
            let mut g = self.locks.lock();
            g.entry(file.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().await;
        self.load(&file).await
    }

    pub async fn approved_tool(
        &self,
        platform: &str,
        id: SoftwareId,
    ) -> ServerResult<Option<MachineAsset>> {
        let Some(root) = self.env.get("OUTPOST_TOOL_ASSET_DIR").filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let plat = validate_platform(platform)?;
        let dir = PathBuf::from(root).join(plat);
        let id_str = serde_json::to_value(id)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let file = format!("{id_str}.tar.gz");
        let manifest = tokio::fs::read_to_string(dir.join("SHA256SUMS"))
            .await
            .map_err(|_| {
                ServerError::conflict(format!(
                    "Supply {plat}/{file} and its SHA256SUMS in OUTPOST_TOOL_ASSET_DIR."
                ))
            })?;
        let sha256 = parse_checksum(&manifest, &file).map_err(|_| {
            ServerError::conflict(format!(
                "Supply {plat}/{file} and its SHA256SUMS in OUTPOST_TOOL_ASSET_DIR."
            ))
        })?;
        Ok(Some(MachineAsset { path: dir.join(&file), sha256 }))
    }

    async fn load(&self, file: &str) -> ServerResult<MachineAsset> {
        let local_dir = self
            .env
            .get("OUTPOST_TERMINAL_ASSET_DIR")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let base = self
            .env
            .get("OUTPOST_TERMINAL_RELEASE_BASE")
            .filter(|s| !s.is_empty())
            .map(String::as_str)
            .unwrap_or(DEFAULT_RELEASE_BASE);

        let manifest = if let Some(ref dir) = local_dir {
            tokio::fs::read_to_string(dir.join("SHA256SUMS"))
                .await
                .map_err(|e| {
                    ServerError::bad_gateway(format!("Could not read SHA256SUMS: {e}"))
                })?
        } else {
            let parsed = Url::parse(base).map_err(|_| {
                ServerError::bad_gateway("Machine release downloads require HTTPS.")
            })?;
            if parsed.scheme() != "https" {
                return Err(ServerError::bad_gateway(
                    "Machine release downloads require HTTPS.",
                ));
            }
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()
                .map_err(|e| ServerError::internal(e.to_string()))?;
            let url = format!("{}/SHA256SUMS", base.trim_end_matches('/'));
            let resp = client.get(&url).send().await.map_err(|e| {
                ServerError::bad_gateway(format!("Could not obtain SHA256SUMS: {e}"))
            })?;
            if !resp.status().is_success() || resp.url().scheme() != "https" {
                return Err(ServerError::bad_gateway(format!(
                    "Could not obtain SHA256SUMS from the machine release (HTTP {}).",
                    resp.status().as_u16()
                )));
            }
            let bytes = resp.bytes().await.map_err(|e| {
                ServerError::bad_gateway(format!("Could not read SHA256SUMS: {e}"))
            })?;
            if bytes.len() > 64 * 1024 {
                return Err(ServerError::bad_gateway(
                    "Machine release checksum manifest exceeds the size limit.",
                ));
            }
            String::from_utf8_lossy(&bytes).into_owned()
        };

        let sha256 = parse_checksum(&manifest, file)?;
        let cache_dir = self
            .directory
            .join("machine-releases")
            .join(WORKSPACE_VERSION);
        ensure_private_dir(&cache_dir)?;
        let final_path = cache_dir.join(&sha256);
        if final_path.is_file()
            && hash_file_sha256(&final_path).await.ok().as_deref() == Some(sha256.as_str())
        {
            return Ok(MachineAsset { path: final_path, sha256 });
        }

        let temp_path = cache_dir.join(format!("{}.tmp", Uuid::new_v4()));
        let write_res: ServerResult<()> = async {
            let mut out_file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
                .await?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&temp_path, std::fs::Permissions::from_mode(0o600));
            }
            let mut hasher = Sha256::new();
            let mut total = 0usize;
            const MAX_BIN: usize = 192 * 1024 * 1024;

            if let Some(ref dir) = local_dir {
                let mut src = tokio::fs::File::open(dir.join(file)).await.map_err(|e| {
                    ServerError::bad_gateway(format!("Could not read local asset {file}: {e}"))
                })?;
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    let n = src.read(&mut buf).await?;
                    if n == 0 {
                        break;
                    }
                    total += n;
                    if total > MAX_BIN {
                        return Err(ServerError::bad_gateway(
                            "Machine release exceeds size limit.",
                        ));
                    }
                    hasher.update(&buf[..n]);
                    out_file.write_all(&buf[..n]).await?;
                }
            } else {
                let client = reqwest::Client::builder()
                    .timeout(Duration::from_secs(300))
                    .build()
                    .map_err(|e| ServerError::internal(e.to_string()))?;
                let url = format!("{}/{file}", base.trim_end_matches('/'));
                let resp = client.get(&url).send().await.map_err(|e| {
                    ServerError::bad_gateway(format!("Could not download {file}: {e}"))
                })?;
                if !resp.status().is_success() || resp.url().scheme() != "https" {
                    return Err(ServerError::bad_gateway(format!(
                        "Could not obtain {file} from the machine release (HTTP {}).",
                        resp.status().as_u16()
                    )));
                }
                let mut stream = resp.bytes_stream();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|e| {
                        ServerError::bad_gateway(format!("Download interrupted for {file}: {e}"))
                    })?;
                    total += chunk.len();
                    if total > MAX_BIN {
                        return Err(ServerError::bad_gateway(
                            "Machine release exceeds size limit.",
                        ));
                    }
                    hasher.update(&chunk);
                    out_file.write_all(&chunk).await?;
                }
            }
            out_file.flush().await?;
            drop(out_file);
            if hex_lower(&hasher.finalize()) != sha256 {
                return Err(ServerError::bad_gateway(format!(
                    "Checksum mismatch for {file}."
                )));
            }
            tokio::fs::rename(&temp_path, &final_path).await?;
            Ok(())
        }
        .await;

        if write_res.is_err() {
            let _ = tokio::fs::remove_file(&temp_path).await;
        }
        write_res?;
        Ok(MachineAsset { path: final_path, sha256 })
    }
}

// ------------------------------------------------------------------------------------------------
// Clean 6-target installers (zero glibc/musl detection!)
// ------------------------------------------------------------------------------------------------

/// Detect `linux-x64`, `linux-arm64`, `darwin-x64`, or `darwin-arm64` cleanly without libc heuristics.
pub const DETECT_PLATFORM_SCRIPT: &str = r#"case "$(uname -s)" in
  Linux) os=linux ;;
  Darwin) os=darwin ;;
  *) echo 'Outpost machines require Linux or macOS.' >&2; exit 1 ;;
esac
case "$(uname -m)" in
  x86_64) arch=x64 ;;
  aarch64|arm64) arch=arm64 ;;
  *) echo 'Unsupported machine architecture.' >&2; exit 1 ;;
esac
platform="$os-$arch""#;

const PREPARE_SCRIPT: &str = r#"umask 077
mkdir -p "$HOME/.outpost/bin"
work=$(mktemp -d "$HOME/.outpost/bin/.setup.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM"#;

const CHECKSUM_HELPER: &str = r#"check_sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum -c -; else shasum -a 256 -c -; fi
}"#;

fn verify_script() -> String {
    format!(
        "{CHECKSUM_HELPER}\n\
         (cd \"$work\" && printf '%s  machine\\n' \"$checksum\" | check_sha256)\n\
         chmod 700 \"$work/machine\"\n\
         [ \"$(\"$work/machine\" --version)\" = 'outpost-terminal {WORKSPACE_VERSION} protocol {MACHINE_PROTOCOL_VERSION}' ] ||\n  \
           {{ echo 'Unexpected machine service build. Check the release.' >&2; exit 1; }}"
    )
}

pub fn ssh_service_installer(socket: &str, sha256: &str) -> String {
    format!(
        "set -eu\n{PREPARE_SCRIPT}\ncat > \"$work/machine\"\nchecksum={}\n{}\n\"$work/machine\" enroll --install ssh {}",
        shell_quote(sha256),
        verify_script(),
        shell_quote(socket),
    )
}

pub fn ssh_tool_installer(sha256: &str) -> String {
    format!(
        "set -eu\numask 077\nwork=$(mktemp -d)\ntrap 'rm -rf \"$work\"' EXIT\ntrap 'exit 1' HUP INT TERM\n\
         cd \"$work\"\ncat > tool.tar.gz\n{CHECKSUM_HELPER}\n\
         printf '%s  tool.tar.gz\\n' {} | check_sha256\n\
         mkdir tool\ntar -xzf tool.tar.gz -C tool\ncd tool\nsh ./install.sh",
        shell_quote(sha256)
    )
}

pub fn machine_installer_sh() -> String {
    format!(
        r#"#!/bin/sh
set -eu
[ "$#" -eq 2 ] || {{ echo 'Use the install command from the machine page.' >&2; exit 1; }}
origin=$1
target=$2
enrollment=${{OUTPOST_ENROLLMENT:?Missing enrollment code}}
unset OUTPOST_ENROLLMENT
invalid_origin() {{ echo 'Use an HTTPS server address, or HTTP on localhost, without a path or credentials.' >&2; exit 1; }}
host=${{origin#*://}}
case "$host" in ''|*/*|*@*|*'?'*|*'#'*|*'\'*|*[[:space:]]*) invalid_origin ;; esac
case "$host" in
  *']') ;;
  *:*) port=${{host##*:}}; host=${{host%:*}}
    case "$port" in ''|*[!0-9]*) invalid_origin ;; esac
    [ -n "$host" ] && [ "$port" -le 65535 ] 2>/dev/null || invalid_origin ;;
esac
case "$origin" in
  https://*) ;;
  http://*) case "$host" in localhost|127.0.0.1|'[::1]') ;; *) invalid_origin ;; esac ;;
  *) invalid_origin ;;
esac
{DETECT_PLATFORM_SCRIPT}
{PREPARE_SCRIPT}
base="$origin/api/install/$platform"
curl -fsS --connect-timeout 15 --max-time 300 "$base/binary" -o "$work/machine"
checksum=$(curl -fsS --connect-timeout 15 --max-time 60 "$base/sha256")
{}
printf '%s\n' "$enrollment" | "$work/machine" enroll --install outbound "$origin" "$target"
echo 'Follow software setup on the machine page.'
"#,
        verify_script()
    )
}

pub fn windows_machine_installer_ps1() -> String {
    format!(
        r#"param([string]$Origin, [Guid]$Target, [string]$Enrollment)
$ErrorActionPreference = 'Stop'
$uri = [Uri]$Origin
if (!$uri.IsAbsoluteUri -or $uri.UserInfo -or $uri.Query -or $uri.Fragment -or
    $uri.AbsolutePath -ne '/' -or ($uri.Scheme -ne 'https' -and
    !($uri.Scheme -eq 'http' -and @('localhost','127.0.0.1','[::1]') -contains $uri.Host))) {{
  throw 'Use an HTTPS Outpost address or localhost.'
}}
if (!$Enrollment -or $Target -eq [Guid]::Empty) {{ throw 'Generate the install command on the machine page.' }}
$arch = if ($env:PROCESSOR_ARCHITEW6432) {{ $env:PROCESSOR_ARCHITEW6432 }} else {{ $env:PROCESSOR_ARCHITECTURE }}
$platform = switch ($arch) {{ 'AMD64' {{'windows-x64'}} 'ARM64' {{'windows-arm64'}} default {{throw 'Windows x64 or ARM64 is required.'}} }}
if (![IO.Path]::IsPathRooted($env:USERPROFILE)) {{ throw 'Open PowerShell in the Windows account that will run the sessions.' }}
$root = Join-Path $env:USERPROFILE '.outpost'
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User
if (![IO.Directory]::Exists($root)) {{
  $acl = New-Object Security.AccessControl.DirectorySecurity
  $acl.SetOwner($sid)
  $acl.SetAccessRuleProtection($true,$false)
  $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sid,'FullControl','ContainerInherit,ObjectInherit','None','Allow'))
  [void][IO.Directory]::CreateDirectory($root,$acl)
}}
$trusted = @($sid.Value, 'S-1-5-18', 'S-1-5-32-544')
function Assert-PrivateDirectory($Directory) {{
  $item = Get-Item -LiteralPath $Directory -Force
  if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {{ throw "Unsafe setup directory: $Directory" }}
  $acl = $item.GetAccessControl()
  if ($trusted -notcontains $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value) {{ throw "Unexpected owner: $Directory" }}
  foreach ($rule in $acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier])) {{
    if ($rule.AccessControlType -eq 'Allow' -and $trusted -notcontains $rule.IdentityReference.Value) {{ throw "Use a private setup directory: $Directory" }}
  }}
}}
Assert-PrivateDirectory $root
$bin = Join-Path $root 'bin'
[void][IO.Directory]::CreateDirectory($bin)
Assert-PrivateDirectory $bin
$stage = Join-Path $bin ('.setup.' + [Guid]::NewGuid())
[void][IO.Directory]::CreateDirectory($stage)
try {{
  $base = $Origin.TrimEnd('/') + '/api/install/' + $platform
  $exe = Join-Path $stage 'machine.exe'
  Invoke-WebRequest -UseBasicParsing -MaximumRedirection 0 -TimeoutSec 300 -Uri ($base + '/binary') -OutFile $exe
  $hash = (Invoke-RestMethod -MaximumRedirection 0 -TimeoutSec 60 -Uri ($base + '/sha256')).Trim()
  if ($hash -notmatch '^[a-f0-9]{{64}}$' -or (Get-FileHash -Algorithm SHA256 -LiteralPath $exe).Hash -ne $hash) {{ throw 'Machine service checksum mismatch.' }}
  if ((& $exe --version) -ne 'outpost-terminal {WORKSPACE_VERSION} protocol {MACHINE_PROTOCOL_VERSION}' -or $LASTEXITCODE -ne 0) {{ throw 'Unexpected machine service version.' }}
  $Enrollment | & $exe enroll --install outbound $Origin $Target
  if ($LASTEXITCODE -ne 0) {{ throw 'Machine enrollment failed. See the error above.' }}
}} finally {{
  Remove-Item -LiteralPath $stage -Force -Recurse
}}
"#
    )
}

/// Ensure the local Windows `outpost-terminal.exe` is installed & enrolled (native, no shell).
pub async fn ensure_windows_local_service(
    assets: &MachineAssets,
    socket: &str,
    cancel: Option<CancellationToken>,
) -> ServerResult<bool> {
    let exe = windows_machine_executable();
    let expected = format!("outpost-terminal {WORKSPACE_VERSION} protocol {MACHINE_PROTOCOL_VERSION}");
    let opts = RunOptions { timeout: Duration::from_secs(30), cancel: cancel.clone(), ..Default::default() };

    if let Ok(res) = run_command(
        &CommandSpec {
            executable: exe.to_string_lossy().into_owned(),
            args: vec!["--version".into(), "--socket".into(), socket.to_owned()],
            label: "Machine service",
            retry: None,
        },
        CommandStdin::Empty,
        &opts,
    )
    .await
        && res.code == 0
        && res.stdout.trim() == expected
    {
        return Ok(false);
    }

    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    let asset = assets.service(&format!("windows-{arch}")).await?;
    let bin_dir = exe
        .parent()
        .ok_or_else(|| ServerError::internal("Invalid Windows machine executable path."))?;
    tokio::fs::create_dir_all(bin_dir).await?;
    let stage = bin_dir.join(format!(".setup.{}", Uuid::new_v4()));
    tokio::fs::create_dir_all(&stage).await?;

    let result: ServerResult<bool> = async {
        let staged_exe = stage.join("machine.exe");
        tokio::fs::copy(&asset.path, &staged_exe).await?;
        let bytes = tokio::fs::read(&staged_exe).await?;
        if sha256_hex(&bytes) != asset.sha256 {
            return Err(ServerError::bad_gateway(
                "Windows machine service checksum mismatch.",
            ));
        }
        let probe = run_command(
            &CommandSpec {
                executable: staged_exe.to_string_lossy().into_owned(),
                args: vec!["--version".into()],
                label: "Machine service setup",
                retry: None,
            },
            CommandStdin::Empty,
            &opts,
        )
        .await?;
        if probe.code != 0 || probe.stdout.trim() != expected {
            return Err(ServerError::bad_gateway(
                "Unexpected Windows machine service build.",
            ));
        }
        let enrolled = run_command(
            &CommandSpec {
                executable: staged_exe.to_string_lossy().into_owned(),
                args: vec![
                    "enroll".into(),
                    "--install".into(),
                    "ssh".into(),
                    socket.to_owned(),
                ],
                label: "Machine service setup",
                retry: None,
            },
            CommandStdin::Empty,
            &opts,
        )
        .await?;
        if enrolled.code != 0 {
            let msg = enrolled.stderr.trim();
            return Err(ServerError::bad_gateway(if msg.is_empty() {
                "Local machine enrollment failed."
            } else {
                msg
            }));
        }
        Ok(true)
    }
    .await;

    let _ = tokio::fs::remove_dir_all(&stage).await;
    result
}
