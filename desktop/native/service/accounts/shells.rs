//! The local shells Outpost Desktop offers. They are resolved
//! here; the app chooses one by id, never by command.
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct ShellProfile {
    pub id: &'static str,
    pub name: String,
    pub executable: String,
    pub args: Vec<&'static str>,
}

/// The person's login shell.
#[cfg(unix)]
pub fn shell_profiles() -> Vec<ShellProfile> {
    let executable = portable_pty::CommandBuilder::new_default_prog().get_shell();
    let name = std::path::Path::new(&executable)
        .file_name()
        .map_or_else(|| executable.clone(), |name| name.to_string_lossy().into_owned());
    vec![ShellProfile { id: "login", name, executable, args: vec!["-l"] }]
}

/// PowerShell 7 when installed, Windows PowerShell, Command Prompt, and WSL when present.
#[cfg(windows)]
pub fn shell_profiles() -> Vec<ShellProfile> {
    use std::path::PathBuf;
    let var = |key: &str| std::env::var_os(key).filter(|value| !value.is_empty());
    let system = PathBuf::from(var("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32");
    let path = std::env::vars_os()
        .find(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case("path"))
        .map(|(_, value)| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let program_files = PathBuf::from(var("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into()));
    let searched = path.split(';').filter(|dir| !dir.is_empty()).map(|dir| {
        let dir = dir.strip_prefix('"').unwrap_or(dir);
        PathBuf::from(dir.strip_suffix('"').unwrap_or(dir)).join("pwsh.exe")
    });
    let pwsh = std::iter::once(program_files.join("PowerShell").join("7").join("pwsh.exe"))
        .chain(searched)
        .find(|candidate| candidate.exists());
    let text = |path: PathBuf| path.to_string_lossy().into_owned();
    let mut profiles = Vec::new();
    if let Some(pwsh) = pwsh {
        profiles.push(ShellProfile {
            id: "pwsh",
            name: "PowerShell".into(),
            executable: text(pwsh),
            args: vec!["-NoLogo"],
        });
    }
    let powershell = system.join("WindowsPowerShell").join("v1.0").join("powershell.exe");
    if powershell.exists() {
        profiles.push(ShellProfile {
            id: "powershell",
            name: "Windows PowerShell".into(),
            executable: text(powershell),
            args: vec!["-NoLogo"],
        });
    }
    profiles.push(ShellProfile {
        id: "cmd",
        name: "Command Prompt".into(),
        executable: text(system.join("cmd.exe")),
        args: vec![],
    });
    let wsl = system.join("wsl.exe");
    if wsl.exists() {
        profiles.push(ShellProfile {
            id: "wsl",
            name: "WSL (default distribution)".into(),
            executable: text(wsl),
            args: vec!["--cd", "~"],
        });
    }
    profiles
}
