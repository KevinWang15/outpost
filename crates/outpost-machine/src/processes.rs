//! Native OS process-tree inspection, session-runner matching, teardown, and Windows
//! `.cmd` npm-shim unwrapping (zero `/bin/ps` on Linux, zero `bun:ffi`, zero PowerShell WMI).

use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessStat {
    pub pid: u32,
    pub command: String,
    pub parent: u32,
    /// Process session leader PID on Unix (`getsid`), or 0 on Windows.
    pub session: u32,
    /// OS-specific process start identifier used to guard against PID reuse.
    pub start: String,
}

const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ash", "ksh", "mksh", "busybox"];

/// Inspect one running process, or `None` if exited / zombie.
#[cfg(target_os = "linux")]
pub fn process_stat(pid: u32) -> Option<ProcessStat> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let command = stat[open + 1..close].to_owned();
    let fields: Vec<&str> = stat.get(close + 2..)?.split(' ').collect();
    if fields.len() < 20 || matches!(fields[0], "Z" | "X") {
        return None;
    }
    let parent = fields[1].parse().ok()?;
    let session = fields[3].parse().ok()?;
    let start = fields[19].to_owned();
    Some(ProcessStat { pid, command, parent, session, start })
}

#[cfg(target_os = "linux")]
pub fn all_process_stats() -> Vec<ProcessStat> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(process_stat)
        .collect()
}

#[cfg(target_os = "macos")]
pub fn process_stat(pid: u32) -> Option<ProcessStat> {
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let sz = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let ret = libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            sz,
        );
        if ret != sz {
            return None;
        }
        // SZOMB = 5 on Darwin
        if info.pbi_status == 5 {
            return None;
        }
        let sid = libc::getsid(pid as libc::pid_t);
        if sid < 0 {
            return None;
        }
        let comm_bytes: Vec<u8> = info
            .pbi_comm
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        let command = String::from_utf8_lossy(&comm_bytes).into_owned();
        let start = format!("{}.{}", info.pbi_start_tvsec, info.pbi_start_tvusec);
        Some(ProcessStat {
            pid,
            command,
            parent: info.pbi_ppid,
            session: sid as u32,
            start,
        })
    }
}

#[cfg(target_os = "macos")]
pub fn all_process_stats() -> Vec<ProcessStat> {
    unsafe {
        let count = libc::proc_listallpids(std::ptr::null_mut(), 0);
        if count <= 0 {
            return Vec::new();
        }
        let mut pids = vec![0i32; (count as usize) + 64];
        let bytes = (pids.len() * std::mem::size_of::<i32>()) as libc::c_int;
        let actual = libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes);
        if actual <= 0 {
            return Vec::new();
        }
        pids.truncate(actual as usize);
        pids.into_iter()
            .filter(|&p| p > 0)
            .filter_map(|p| process_stat(p as u32))
            .collect()
    }
}

#[cfg(windows)]
pub fn process_stat(pid: u32) -> Option<ProcessStat> {
    all_process_stats().into_iter().find(|p| p.pid == pid)
}

#[cfg(windows)]
pub fn all_process_stats() -> Vec<ProcessStat> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let command = String::from_utf16_lossy(&entry.szExeFile[..len]);
                let mut start = String::new();
                let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID);
                if !handle.is_null() {
                    let mut creation: FILETIME = std::mem::zeroed();
                    let mut z: FILETIME = std::mem::zeroed();
                    if GetProcessTimes(handle, &mut creation, &mut z, &mut z, &mut z) != 0 {
                        let ticks = ((creation.dwHighDateTime as u64) << 32)
                            | (creation.dwLowDateTime as u64);
                        start = ticks.to_string();
                    }
                    CloseHandle(handle);
                }
                out.push(ProcessStat {
                    pid: entry.th32ProcessID,
                    command,
                    parent: entry.th32ParentProcessID,
                    session: 0,
                    start,
                });
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    out
}

/// Check whether `pid` is actually an Outpost driver process (`serve` / `chat-serve`).
pub fn is_driver_process(pid: u32, executable: &Path, role: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            return false;
        };
        let parts: Vec<String> = raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        let exe_s = executable.to_string_lossy();
        parts.iter().any(|p| p == role)
            && parts.iter().any(|p| p == exe_s.as_ref() || p.ends_with("outpost-terminal"))
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/bin/ps")
            .args(["-ww", "-p", &pid.to_string(), "-o", "command="])
            .output();
        let Ok(out) = out else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let line = String::from_utf8_lossy(&out.stdout);
        let trimmed = line.trim();
        trimmed == format!("{} {role}", executable.display())
            || (trimmed.contains("outpost-terminal") && trimmed.ends_with(&format!(" {role}")))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let _ = role;
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut buf = vec![0u16; 4096];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) != 0;
            CloseHandle(handle);
            if !ok {
                return false;
            }
            let img = String::from_utf16_lossy(&buf[..len as usize]);
            img.eq_ignore_ascii_case(&executable.to_string_lossy())
        }
    }
}

/// Process session leader of the coding tool that invoked this hook (skipping intermediate shells).
pub fn runner_session(pid: u32) -> Option<u32> {
    if cfg!(windows) {
        return Some(pid);
    }
    let mut ancestor = process_stat(pid)?.parent;
    for _ in 0..32 {
        if ancestor <= 1 {
            break;
        }
        let stat = process_stat(ancestor)?;
        if !SHELLS.contains(&stat.command.as_str()) {
            return Some(stat.session);
        }
        ancestor = stat.parent;
    }
    None
}

/// Verify whether `runner` belongs to `child_pid`'s terminal session / process tree.
pub fn terminal_runner(child_pid: u32, runner: u32) -> bool {
    #[cfg(unix)]
    {
        process_stat(child_pid).is_some_and(|st| st.session == runner)
    }
    #[cfg(windows)]
    {
        process_tree_contains(child_pid, runner)
    }
}

#[cfg(windows)]
fn process_tree_contains(root: u32, member: u32) -> bool {
    let all = all_process_stats();
    let Some(first) = all.iter().find(|p| p.pid == root).cloned() else {
        return false;
    };
    let mut tree = vec![first];
    let mut i = 0;
    while i < tree.len() {
        if tree[i].pid == member {
            return true;
        }
        let parent = tree[i].pid;
        let parent_start = tree[i].start.clone();
        for cand in &all {
            if cand.parent == parent
                && cand.start >= parent_start
                && !tree.iter().any(|k| k.pid == cand.pid)
            {
                tree.push(cand.clone());
            }
        }
        i += 1;
    }
    false
}

/// Terminate `root_pid` and all of its descendants (children first, SIGTERM then SIGKILL on Unix;
/// native `TerminateProcess` with creation-time PID-reuse check on Windows).
pub async fn end_tree(root_pid: u32) {
    #[cfg(unix)]
    {
        let Some(first) = process_stat(root_pid) else {
            return;
        };
        let all = all_process_stats();
        let mut tree = vec![first];
        let mut idx = 0;
        while idx < tree.len() {
            let parent = tree[idx].pid;
            for item in &all {
                if item.parent == parent && !tree.iter().any(|k| k.pid == item.pid) {
                    tree.push(item.clone());
                }
            }
            idx += 1;
        }
        tree.reverse();
        let same = |p: &ProcessStat| process_stat(p.pid).is_some_and(|cur| cur.start == p.start);
        let send_sig = |sig: libc::c_int| {
            for item in &tree {
                if same(item) {
                    unsafe {
                        libc::kill(item.pid as libc::pid_t, sig);
                    }
                }
            }
        };
        send_sig(libc::SIGTERM);
        let deadline = Instant::now() + Duration::from_secs(3);
        while tree.iter().any(same) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        send_sig(libc::SIGKILL);
        let kill_deadline = Instant::now() + Duration::from_secs(2);
        while tree.iter().any(same) && Instant::now() < kill_deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
        let all = all_process_stats();
        let Some(first) = all.iter().find(|p| p.pid == root_pid).cloned() else {
            return;
        };
        let mut tree = vec![first];
        let mut idx = 0;
        while idx < tree.len() {
            let parent = tree[idx].pid;
            let parent_start = tree[idx].start.clone();
            for item in &all {
                if item.parent == parent
                    && item.start >= parent_start
                    && !tree.iter().any(|k| k.pid == item.pid)
                {
                    tree.push(item.clone());
                }
            }
            idx += 1;
        }
        tree.reverse();
        for item in &tree {
            if process_stat(item.pid).is_some_and(|cur| cur.start == item.start) {
                unsafe {
                    let h = OpenProcess(PROCESS_TERMINATE, 0, item.pid);
                    if !h.is_null() {
                        TerminateProcess(h, 1);
                        CloseHandle(h);
                    }
                }
            }
        }
    }
}

/// Windows npm `.cmd` shim unwrapper: detects npm-generated shims (`SET "_prog=node"`) and
/// returns `(node_exe, entry_js_path)` so `cmd.exe` never quote-mangles JSON/args.
pub fn unwrap_npm_cmd_shim(command: &Path) -> Option<(PathBuf, PathBuf)> {
    let ext = command.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("cmd") {
        return None;
    }
    let shim = std::fs::read_to_string(command).ok()?;
    let lower = shim.to_ascii_lowercase();
    if !lower.contains("set \"_prog=node\"") {
        return None;
    }
    // Look for `"%_prog%"  "%dp0%\<script.(mjs|cjs|js)>" %*`
    let re = regex::Regex::new(r#"(?i)"%_prog%"\s+"%dp0%\\([^"\r\n]+?\.(?:mjs|cjs|js))"\s+%\*\s*$"#)
        .ok()?;
    for line in shim.lines() {
        if let Some(cap) = re.captures(line.trim()) {
            let dir = command.parent()?;
            let rel = if cfg!(windows) {
                cap[1].to_owned()
            } else {
                cap[1].replace('\\', "/")
            };
            let entry = dir.join(rel);
            if entry.exists() {
                let local_node = dir.join("node.exe");
                let node = if local_node.exists() { local_node } else { PathBuf::from("node.exe") };
                return Some((node, entry));
            }
        }
    }
    None
}

/// Resolve a command & argv for spawning on the current OS (unwrapping Windows npm `.cmd` shims).
pub fn platform_command(command: &Path, args: &[String]) -> (PathBuf, Vec<String>) {
    if cfg!(windows)
        && let Some((node, entry)) = unwrap_npm_cmd_shim(command)
    {
        let mut full_args = Vec::with_capacity(args.len() + 1);
        full_args.push(entry.to_string_lossy().into_owned());
        full_args.extend(args.iter().cloned());
        return (node, full_args);
    }
    (command.to_path_buf(), args.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_process_stat_and_npm_shim_unwrap_work() {
        let me = std::process::id();
        let st = process_stat(me).expect("current process stat");
        assert_eq!(st.pid, me);
        assert!(!st.start.is_empty());

        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("node_modules/codex/bin/codex.js");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, "// js").unwrap();
        let shim = tmp.path().join("codex.cmd");
        std::fs::write(
            &shim,
            "@ECHO off\r\nSET \"_prog=node\"\r\n\"%_prog%\"  \"%dp0%\\node_modules\\codex\\bin\\codex.js\" %*\r\n",
        )
        .unwrap();
        let (node, entry) = unwrap_npm_cmd_shim(&shim).expect("unwrap npm shim");
        assert_eq!(node, PathBuf::from("node.exe"));
        assert_eq!(entry, script);
    }
}
