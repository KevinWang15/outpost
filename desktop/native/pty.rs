use anyhow::{Context, Result};
use portable_pty::{ChildKiller, MasterPty, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    path::Path,
    sync::mpsc,
    thread,
};

pub enum Output {
    Bytes(Vec<u8>),
    Closed(String),
}

pub struct Local {
    master: Box<dyn MasterPty + Send>,
    input: Option<mpsc::SyncSender<Vec<u8>>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    shell_pid: Option<u32>,
}
impl Local {
    pub fn open(
        shell: &str,
        args: &[String],
        dir: &Path,
        cols: u16,
        rows: u16,
    ) -> Result<(Self, async_channel::Receiver<Output>)> {
        let pair = native_pty_system().openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;
        let command = crate::ssh_bridge::build_local_command(shell, args, dir);
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let mut child = pair
            .slave
            .spawn_command(command)
            .with_context(|| format!("Could not start {shell}"))?;
        drop(pair.slave);
        let shell_pid = child.process_id();
        let killer = child.clone_killer();
        let (output, rx) = async_channel::bounded(32);
        let (input, commands) = mpsc::sync_channel::<Vec<u8>>(128);
        thread::spawn(move || {
            for bytes in commands {
                if writer
                    .write_all(&bytes)
                    .and_then(|_| writer.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        thread::spawn(move || {
            let mut buf = [0u8; 16384];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if output
                            .send_blocking(Output::Bytes(buf[..n].to_vec()))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let reason = match child.wait() {
                Ok(s) => format!("Shell exited ({s})"),
                Err(e) => e.to_string(),
            };
            let _ = output.send_blocking(Output::Closed(reason));
        });
        Ok((
            Self {
                master: pair.master,
                input: Some(input),
                killer,
                shell_pid,
            },
            rx,
        ))
    }
    pub fn send(&self, bytes: Vec<u8>) -> Result<()> {
        if let Some(tx) = &self.input {
            tx.try_send(bytes)
                .map_err(|_| anyhow::anyhow!("Shell input queue unavailable"))?;
        }
        Ok(())
    }
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        self.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
    }

    /// Inspects the OS for the active foreground non-shell job running in this local PTY
    /// (e.g. `ssh root@10.9.185.84`, `vim`, `python3`), returning `None` when the shell
    /// itself is in the foreground.
    pub fn foreground_job_title(&self) -> Option<String> {
        #[cfg(target_os = "linux")]
        {
            let fg_pid = self.master.process_group_leader()?;
            if fg_pid <= 0 || self.shell_pid == Some(fg_pid as u32) {
                return None;
            }
            let raw = std::fs::read(format!("/proc/{fg_pid}/cmdline")).ok()?;
            let argv: Vec<String> = raw
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect();
            format_foreground_job(&argv)
        }
        #[cfg(target_os = "macos")]
        {
            let fg_pid = self.master.process_group_leader()?;
            if fg_pid <= 0 || self.shell_pid == Some(fg_pid as u32) {
                return None;
            }
            let argv = macos_process_argv(fg_pid)?;
            format_foreground_job(&argv)
        }
        #[cfg(windows)]
        {
            let shell_pid = self.shell_pid?;
            windows_foreground_job(shell_pid)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            None
        }
    }
}
impl Drop for Local {
    fn drop(&mut self) {
        self.input.take();
        let _ = self.killer.kill();
    }
}

fn executable_stem(arg0: &str) -> &str {
    let base = arg0
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(arg0)
        .trim_start_matches('-');
    for ext in [".exe", ".cmd", ".bat", ".com"] {
        if base.len() > ext.len() && base[base.len() - ext.len()..].eq_ignore_ascii_case(ext) {
            return &base[..base.len() - ext.len()];
        }
    }
    base
}

fn is_shell_or_console_helper(name_lower: &str) -> bool {
    matches!(
        name_lower,
        "sh" | "bash"
            | "zsh"
            | "fish"
            | "dash"
            | "ash"
            | "ksh"
            | "csh"
            | "tcsh"
            | "nu"
            | "nushell"
            | "cmd"
            | "powershell"
            | "pwsh"
            | "wsl"
            | "wslhost"
            | "conhost"
            | "openconsole"
    )
}

fn parse_ssh_destination(args: &[String]) -> Option<String> {
    let mut user: Option<&str> = None;
    let mut dest: Option<&str> = None;
    let mut skip_next = false;
    let mut expect_user = false;
    let mut after_double_dash = false;

    for arg in args {
        if skip_next {
            if expect_user && !arg.is_empty() {
                user = Some(arg.as_str());
            }
            skip_next = false;
            expect_user = false;
            continue;
        }
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            continue;
        }
        if !after_double_dash && arg.starts_with('-') && arg.len() > 1 {
            let bytes = arg.as_bytes();
            let mut idx = 1;
            while idx < bytes.len() {
                let ch = bytes[idx] as char;
                idx += 1;
                if ch == 'l' {
                    if idx < bytes.len() {
                        user = Some(&arg[idx..]);
                    } else {
                        skip_next = true;
                        expect_user = true;
                    }
                    break;
                }
                if matches!(
                    ch,
                    'B' | 'b'
                        | 'c'
                        | 'D'
                        | 'E'
                        | 'e'
                        | 'F'
                        | 'I'
                        | 'i'
                        | 'J'
                        | 'L'
                        | 'm'
                        | 'O'
                        | 'o'
                        | 'p'
                        | 'Q'
                        | 'R'
                        | 'S'
                        | 'W'
                        | 'w'
                ) {
                    if idx >= bytes.len() {
                        skip_next = true;
                    }
                    break;
                }
            }
            continue;
        }
        dest = Some(arg.as_str());
        break;
    }

    let raw_dest = dest?;
    let combined = if raw_dest.contains('@') {
        raw_dest.to_owned()
    } else if let Some(u) = user {
        format!("{u}@{raw_dest}")
    } else {
        raw_dest.to_owned()
    };
    let clean: String = combined
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect();
    let trimmed = clean.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(crate) fn format_foreground_job(argv: &[String]) -> Option<String> {
    let first = argv.first()?.trim();
    if first.is_empty() {
        return None;
    }
    let stem = executable_stem(first).trim();
    if stem.is_empty() {
        return None;
    }
    let lower = stem.to_ascii_lowercase();
    if is_shell_or_console_helper(&lower) {
        return None;
    }
    if lower == "ssh" {
        return Some(match parse_ssh_destination(&argv[1..]) {
            Some(dest) => format!("ssh {dest}"),
            None => "ssh".to_owned(),
        });
    }
    let clean: String = stem.chars().filter(|c| !c.is_control()).take(128).collect();
    let trimmed = clean.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(any(windows, test))]
fn parse_windows_cmdline(cmdline: &str) -> Vec<String> {
    let mut args = Vec::new();
    let chars: Vec<char> = cmdline.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let mut arg = String::new();
        let mut in_quotes = false;
        while i < chars.len() {
            let c = chars[i];
            if c == '\\' {
                let mut slashes = 0;
                while i < chars.len() && chars[i] == '\\' {
                    slashes += 1;
                    i += 1;
                }
                if i < chars.len() && chars[i] == '"' {
                    for _ in 0..(slashes / 2) {
                        arg.push('\\');
                    }
                    if slashes % 2 == 1 {
                        arg.push('"');
                        i += 1;
                    } else {
                        in_quotes = !in_quotes;
                        i += 1;
                    }
                } else {
                    for _ in 0..slashes {
                        arg.push('\\');
                    }
                }
            } else if c == '"' {
                in_quotes = !in_quotes;
                i += 1;
            } else if !in_quotes && c.is_ascii_whitespace() {
                break;
            } else {
                arg.push(c);
                i += 1;
            }
        }
        args.push(arg);
    }
    args
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_procargs2(buf: &[u8]) -> Vec<String> {
    if buf.len() < 4 {
        return Vec::new();
    }
    let argc = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]).clamp(0, 256) as usize;
    if argc == 0 {
        return Vec::new();
    }
    let mut pos = 4;
    // Skip executable path.
    while pos < buf.len() && buf[pos] != 0 {
        pos += 1;
    }
    // Skip NUL padding between exec_path and argv[0].
    while pos < buf.len() && buf[pos] == 0 {
        pos += 1;
    }
    let mut args = Vec::with_capacity(argc);
    while pos < buf.len() && args.len() < argc {
        let start = pos;
        while pos < buf.len() && buf[pos] != 0 {
            pos += 1;
        }
        args.push(String::from_utf8_lossy(&buf[start..pos]).into_owned());
        if pos < buf.len() {
            pos += 1;
        }
    }
    args
}

#[cfg(target_os = "macos")]
fn macos_process_argv(pid: libc::pid_t) -> Option<Vec<String>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    let ok = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok != 0 || size == 0 || size > 256 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let ok = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok != 0 {
        return None;
    }
    buf.truncate(size);
    let argv = parse_macos_procargs2(&buf);
    (!argv.is_empty()).then_some(argv)
}

#[cfg(windows)]
fn windows_foreground_job(shell_pid: u32) -> Option<String> {
    use std::collections::{HashMap, HashSet, VecDeque};

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE_VALUE: isize = -1;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
    const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023u32 as i32;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> isize;
        fn Process32FirstW(h_snapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(h_snapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> isize;
        fn CloseHandle(h_object: isize) -> i32;
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(
            process_handle: isize,
            process_information_class: u32,
            process_information: *mut u8,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    fn read_process_cmdline(pid: u32) -> Option<String> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle == 0 || handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut words: Vec<u64> = vec![0; 512]; // 4096 bytes, 8-byte aligned
        let mut ret_len: u32 = 0;
        let mut status = unsafe {
            NtQueryInformationProcess(
                handle,
                PROCESS_COMMAND_LINE_INFORMATION,
                words.as_mut_ptr().cast(),
                (words.len() * 8) as u32,
                &mut ret_len,
            )
        };
        if (status == STATUS_INFO_LENGTH_MISMATCH || status == STATUS_BUFFER_TOO_SMALL)
            && ret_len > 0
            && ret_len <= 65_536
        {
            words.resize((ret_len as usize).div_ceil(8), 0);
            status = unsafe {
                NtQueryInformationProcess(
                    handle,
                    PROCESS_COMMAND_LINE_INFORMATION,
                    words.as_mut_ptr().cast(),
                    (words.len() * 8) as u32,
                    &mut ret_len,
                )
            };
        }
        let result = if status >= 0 {
            let us = unsafe { &*(words.as_ptr().cast::<UnicodeString>()) };
            if !us.buffer.is_null() && us.length > 0 {
                let len_u16 = (us.length / 2) as usize;
                let slice = unsafe { std::slice::from_raw_parts(us.buffer, len_u16) };
                Some(String::from_utf16_lossy(slice))
            } else {
                None
            }
        } else {
            None
        };
        unsafe {
            CloseHandle(handle);
        }
        result
    }

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == 0 || snapshot == INVALID_HANDLE_VALUE {
        return None;
    }

    let mut children: HashMap<u32, Vec<(u32, String)>> = HashMap::new();
    let mut entry = ProcessEntry32W {
        dw_size: std::mem::size_of::<ProcessEntry32W>() as u32,
        cnt_usage: 0,
        th32_process_id: 0,
        th32_default_heap_id: 0,
        th32_module_id: 0,
        cnt_threads: 0,
        th32_parent_process_id: 0,
        pc_pri_class_base: 0,
        dw_flags: 0,
        sz_exe_file: [0; 260],
    };
    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
    while ok != 0 {
        let nul = entry
            .sz_exe_file
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.sz_exe_file.len());
        let exe = String::from_utf16_lossy(&entry.sz_exe_file[..nul]);
        children
            .entry(entry.th32_parent_process_id)
            .or_default()
            .push((entry.th32_process_id, exe));
        ok = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    unsafe {
        CloseHandle(snapshot);
    }

    let mut descendants: Vec<(usize, u32, String)> = Vec::new();
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(shell_pid);
    queue.push_back((shell_pid, 0usize));

    while let Some((pid, depth)) = queue.pop_front() {
        if let Some(list) = children.get(&pid) {
            for (child_pid, exe) in list {
                if !visited.insert(*child_pid) {
                    continue;
                }
                let lower = executable_stem(exe).to_ascii_lowercase();
                if matches!(lower.as_str(), "conhost" | "openconsole") {
                    continue;
                }
                descendants.push((depth + 1, *child_pid, exe.clone()));
                queue.push_back((*child_pid, depth + 1));
            }
        }
    }

    // Prefer the deepest active descendant (most recently spawned on ties).
    descendants.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    for (_, pid, exe) in descendants {
        if let Some(cmdline) = read_process_cmdline(pid) {
            let argv = parse_windows_cmdline(&cmdline);
            if let Some(title) = format_foreground_job(&argv) {
                return Some(title);
            }
        }
        if let Some(title) = format_foreground_job(&[exe]) {
            return Some(title);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn formats_ssh_and_other_foreground_jobs() {
        assert_eq!(
            format_foreground_job(&vec_s(&[
                "C:\\Windows\\System32\\OpenSSH\\ssh.exe",
                "-t",
                "root@10.9.185.84",
                "if [ -x \"$HOME/.outpost/bin/ssh-shell\" ]; then exec ...; fi",
            ])),
            Some("ssh root@10.9.185.84".into())
        );
        assert_eq!(
            format_foreground_job(&vec_s(&["ssh", "-l", "root", "-p", "2222", "10.9.185.84"])),
            Some("ssh root@10.9.185.84".into())
        );
        assert_eq!(
            format_foreground_job(&vec_s(&["ssh", "-lke_wang", "-o", "ForwardAgent=yes", "devbox"])),
            Some("ssh ke_wang@devbox".into())
        );
        assert_eq!(
            format_foreground_job(&vec_s(&["/usr/bin/vim", "src/main.rs"])),
            Some("vim".into())
        );
        assert_eq!(format_foreground_job(&vec_s(&["-zsh"])), None);
        assert_eq!(format_foreground_job(&vec_s(&["C:\\Windows\\System32\\cmd.exe"])), None);
        assert_eq!(format_foreground_job(&vec_s(&["pwsh.exe", "-NoLogo"])), None);
    }

    #[test]
    fn parses_windows_cmdline_and_macos_procargs2() {
        assert_eq!(
            parse_windows_cmdline(
                r#""C:\Windows\System32\OpenSSH\ssh.exe" -t root@10.9.185.84 "if [ -x \"$HOME/.outpost/bin/ssh-shell\" ]; then exec \"$HOME/.outpost/bin/ssh-shell\"; fi""#
            ),
            vec_s(&[
                r"C:\Windows\System32\OpenSSH\ssh.exe",
                "-t",
                "root@10.9.185.84",
                r#"if [ -x "$HOME/.outpost/bin/ssh-shell" ]; then exec "$HOME/.outpost/bin/ssh-shell"; fi"#,
            ])
        );

        let mut buf = Vec::new();
        buf.extend_from_slice(&3i32.to_ne_bytes());
        buf.extend_from_slice(b"/usr/bin/ssh\0\0\0");
        buf.extend_from_slice(b"ssh\0-t\0root@10.9.185.84\0EXTRA=1\0");
        assert_eq!(
            parse_macos_procargs2(&buf),
            vec_s(&["ssh", "-t", "root@10.9.185.84"])
        );
    }
}
