//! Interactive SSH bridge for local Outpost Desktop terminals.
//!
//! Unless `OUTPOST_DISABLE_SSH_BRIDGE=1` is set, local terminals override `ssh` so
//! interactive logins bootstrap `~/.outpost/bin/ssh-shell` on remote machines that have
//! the Outpost machine service installed, and fall back to `$SHELL -l` on all other hosts.

mod paste;

pub use paste::{SshBridgeActions, SshBridgePane};

use portable_pty::CommandBuilder;
use std::{fs, path::Path};

pub fn is_enabled() -> bool {
    std::env::var("OUTPOST_DISABLE_SSH_BRIDGE").as_deref() != Ok("1")
}

/// Remote POSIX bootstrap command passed on interactive `ssh` logins.
/// Checks for the dedicated `ssh-shell` helper so hosts without Outpost (or older versions)
/// execute the user's normal login shell with zero error or delay.
const REMOTE_BOOTSTRAP: &str = r#"if [ -x "$HOME/.outpost/bin/ssh-shell" ]; then exec "$HOME/.outpost/bin/ssh-shell"; else exec "${SHELL:-/bin/sh}" -l; fi"#;

const POSIX_SSH_HOOK: &str = r#"# Outpost Desktop interactive SSH bridge (override `ssh` for interactive logins only).
__outpost_ssh_bootstrap='__OUTPOST_REMOTE_BOOTSTRAP__'
function ssh {
  if [ "${OUTPOST_DISABLE_SSH_BRIDGE:-}" = "1" ] || [ ! -t 0 ] || [ ! -t 1 ]; then
    command ssh "$@"
    return $?
  fi
  local __dest="" __user="" __skip=0 __opt_o=0 __opt_l=0 __passthrough=0 __no_job=0 __arg __ch __rest
  for __arg in "$@"; do
    if [ "$__skip" -eq 1 ]; then
      if [ "$__opt_o" -eq 1 ]; then
        case "$__arg" in
          [Rr][Ee][Mm][Oo][Tt][Ee][Cc][Oo][Mm][Mm][Aa][Nn][Dd]*)
            __passthrough=1
            ;;
          [Rr][Ee][Qq][Uu][Ee][Ss][Tt][Tt][Tt][Yy]=[Nn][Oo])
            __passthrough=1
            __no_job=1
            break
            ;;
        esac
        __opt_o=0
      elif [ "$__opt_l" -eq 1 ]; then
        __user="$__arg"
        __opt_l=0
      fi
      __skip=0
      continue
    fi
    if [ -n "$__dest" ]; then
      __passthrough=1
      break
    fi
    case "$__arg" in
      --)
        __passthrough=1
        break
        ;;
      -*)
        __rest="${__arg#-}"
        while [ -n "$__rest" ]; do
          __ch="${__rest%"${__rest#?}"}"
          __rest="${__rest#?}"
          case "$__ch" in
            G|N|O|T|V|W|f|M|s)
              __passthrough=1
              __no_job=1
              break 2
              ;;
            l)
              if [ -z "$__rest" ]; then
                __skip=1
                __opt_l=1
              else
                __user="$__rest"
              fi
              break
              ;;
            o)
              if [ -z "$__rest" ]; then
                __skip=1
                __opt_o=1
              else
                case "$__rest" in
                  [Rr][Ee][Mm][Oo][Tt][Ee][Cc][Oo][Mm][Mm][Aa][Nn][Dd]*)
                    __passthrough=1
                    ;;
                  [Rr][Ee][Qq][Uu][Ee][Ss][Tt][Tt][Tt][Yy]=[Nn][Oo])
                    __passthrough=1
                    __no_job=1
                    break 2
                    ;;
                esac
              fi
              break
              ;;
            B|b|c|D|E|e|F|I|i|J|L|m|p|Q|R|S|w)
              if [ -z "$__rest" ]; then
                __skip=1
              fi
              break
              ;;
          esac
        done
        ;;
      *)
        __dest="$__arg"
        ;;
    esac
  done
  local __bridge=1 __job="" __target=""
  if [ "$__passthrough" -eq 1 ] || [ -z "$__dest" ]; then
    __bridge=0
  fi
  case "$__dest" in
    ""|git@*|hg@*|svn@*)
      __bridge=0
      __no_job=1
      ;;
  esac
  if [ "$__no_job" -eq 0 ] && [ -n "$__dest" ]; then
    case "$__dest" in
      *@*) __target="$__dest" ;;
      *)
        if [ -n "$__user" ]; then
          __target="${__user}@${__dest}"
        else
          __target="$__dest"
        fi
        ;;
    esac
    case "$__target" in
      *[[:cntrl:]]*) __target="$(printf '%s' "$__target" | tr -d '\000-\037\177')" ;;
    esac
    if [ -n "$__target" ]; then
      __job="ssh $__target"
    fi
  fi
  if [ -n "$__job" ]; then
    (
      trap 'printf "\033]7770;outpost;job;\007"' EXIT
      printf '\033]7770;outpost;job;%s\007' "$__job"
      if [ "$__bridge" -eq 1 ]; then
        command ssh -t "$@" "$__outpost_ssh_bootstrap"
      else
        command ssh "$@"
      fi
    )
    return $?
  fi
  if [ "$__bridge" -eq 1 ]; then
    command ssh -t "$@" "$__outpost_ssh_bootstrap"
  else
    command ssh "$@"
  fi
}
"#;

const BASH_RC: &str = r#"[ -r /etc/profile ] && . /etc/profile
if [ -r "$HOME/.bash_profile" ]; then
  . "$HOME/.bash_profile"
elif [ -r "$HOME/.bash_login" ]; then
  . "$HOME/.bash_login"
elif [ -r "$HOME/.profile" ]; then
  . "$HOME/.profile"
elif [ -r "$HOME/.bashrc" ]; then
  . "$HOME/.bashrc"
fi
[ -r "${OUTPOST_SSH_BRIDGE_DIR}/ssh-hook.sh" ] && . "${OUTPOST_SSH_BRIDGE_DIR}/ssh-hook.sh"
"#;

const WSL_SHELL: &str = r#"s="${SHELL:-}"
[ -z "$s" ] && s="$(getent passwd "$(id -u)" 2>/dev/null | cut -d: -f7)"
[ -x "$s" ] || s="/bin/sh"
export SHELL="$s"
case "${s##*/}" in
  bash) exec "$s" --rcfile "$OUTPOST_SSH_BRIDGE_DIR/bash.rc" -i ;;
  zsh)
    [ -n "${ZDOTDIR:-}" ] && export OUTPOST_ORIG_ZDOTDIR="$ZDOTDIR"
    export ZDOTDIR="$OUTPOST_SSH_BRIDGE_DIR/zsh"
    exec "$s" -l
    ;;
  fish)
    export XDG_DATA_DIRS="$OUTPOST_SSH_BRIDGE_DIR:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
    exec "$s" -l
    ;;
  *) exec "$s" -l ;;
esac
"#;

const ZSH_ZSHENV: &str = r#"__outpost_orig_zdotdir="${OUTPOST_ORIG_ZDOTDIR:-$HOME}"
if [ -r "$__outpost_orig_zdotdir/.zshenv" ]; then
  ZDOTDIR="$__outpost_orig_zdotdir" . "$__outpost_orig_zdotdir/.zshenv"
fi
"#;

const ZSH_ZPROFILE: &str = r#"__outpost_orig_zdotdir="${OUTPOST_ORIG_ZDOTDIR:-$HOME}"
if [ -r "$__outpost_orig_zdotdir/.zprofile" ]; then
  ZDOTDIR="$__outpost_orig_zdotdir" . "$__outpost_orig_zdotdir/.zprofile"
fi
"#;

const ZSH_ZSHRC: &str = r#"__outpost_orig_zdotdir="${OUTPOST_ORIG_ZDOTDIR:-$HOME}"
if [ -r "$__outpost_orig_zdotdir/.zshrc" ]; then
  ZDOTDIR="$__outpost_orig_zdotdir" . "$__outpost_orig_zdotdir/.zshrc"
fi
[ -r "${OUTPOST_SSH_BRIDGE_DIR}/ssh-hook.sh" ] && . "${OUTPOST_SSH_BRIDGE_DIR}/ssh-hook.sh"
"#;

const ZSH_ZLOGIN: &str = r#"__outpost_orig_zdotdir="${OUTPOST_ORIG_ZDOTDIR:-$HOME}"
if [ -n "${OUTPOST_ORIG_ZDOTDIR:-}" ]; then
  export ZDOTDIR="$OUTPOST_ORIG_ZDOTDIR"
else
  unset ZDOTDIR
fi
unset OUTPOST_ORIG_ZDOTDIR
if [ -r "$__outpost_orig_zdotdir/.zlogin" ]; then
  . "$__outpost_orig_zdotdir/.zlogin"
fi
unset __outpost_orig_zdotdir
"#;

const FISH_HOOK: &str = r#"function ssh --wraps ssh
  if test "$OUTPOST_DISABLE_SSH_BRIDGE" = "1"; or not isatty stdin; or not isatty stdout
    command ssh $argv
    return $status
  end
  set -l dest ""
  set -l user ""
  set -l skip 0
  set -l opt_o 0
  set -l opt_l 0
  set -l passthrough 0
  set -l no_job 0
  for arg in $argv
    if test $skip -eq 1
      if test $opt_o -eq 1
        if string match -qir '^remotecommand' -- $arg
          set passthrough 1
        else if string match -qir '^requesttty=no' -- $arg
          set passthrough 1
          set no_job 1
          break
        end
        set opt_o 0
      else if test $opt_l -eq 1
        set user $arg
        set opt_l 0
      end
      set skip 0
      continue
    end
    if test -n "$dest"
      set passthrough 1
      break
    end
    if test "$arg" = "--"
      set passthrough 1
      break
    else if string match -q -- '-*' $arg
      set -l rest (string sub -s 2 -- $arg)
      while test -n "$rest"
        set -l ch (string sub -l 1 -- $rest)
        set rest (string sub -s 2 -- $rest)
        if contains -- $ch G N O T V W f M s
          set passthrough 1
          set no_job 1
          break
        else if test "$ch" = "l"
          if test -z "$rest"
            set skip 1
            set opt_l 1
          else
            set user $rest
          end
          break
        else if test "$ch" = "o"
          if test -z "$rest"
            set skip 1
            set opt_o 1
          else if string match -qir '^remotecommand' -- $rest
            set passthrough 1
          else if string match -qir '^requesttty=no' -- $rest
            set passthrough 1
            set no_job 1
          end
          break
        else if contains -- $ch B b c D E e F I i J L m p Q R S w
          if test -z "$rest"
            set skip 1
          end
          break
        end
      end
      if test $no_job -eq 1
        break
      end
    else
      set dest $arg
    end
  end
  set -l bridge 1
  if test $passthrough -eq 1; or test -z "$dest"; or string match -qr '^(git|hg|svn)@' -- $dest
    set bridge 0
  end
  set -l job ""
  if test $no_job -eq 0; and test -n "$dest"; and not string match -qr '^(git|hg|svn)@' -- $dest
    set -l target $dest
    if test -n "$user"; and not string match -q '*@*' -- $dest
      set target "$user@$dest"
    end
    set target (string replace -ra '[\x00-\x1f\x7f]' '' -- $target)
    if test -n "$target"
      set job "ssh $target"
    end
  end
  if test -n "$job"
    printf '\033]7770;outpost;job;%s\007' "$job"
  end
  if test $bridge -eq 1
    command ssh -t $argv '__OUTPOST_REMOTE_BOOTSTRAP__'
  else
    command ssh $argv
  end
  set -l rc $status
  if test -n "$job"
    printf '\033]7770;outpost;job;\007'
  end
  return $rc
end
"#;

const PWSH_INIT: &str = r#"function global:__OutpostResolveRealSsh {
  $cmd = Get-Command ssh -CommandType Application -ErrorAction SilentlyContinue |
    Where-Object { $_.Source -notlike '*\ssh-bridge\*' } |
    Select-Object -First 1
  if ($cmd) { return $cmd.Source }
  return 'ssh.exe'
}

function global:__OutpostInvokeSsh {
  param([string[]]$SshArgs)
  $realSsh = __OutpostResolveRealSsh
  if ($env:OUTPOST_DISABLE_SSH_BRIDGE -eq '1' -or [Console]::IsInputRedirected -or [Console]::IsOutputRedirected) {
    & $realSsh @SshArgs
    return
  }
  $dest = $null
  $sshUser = $null
  $skip = $false
  $optO = $false
  $optL = $false
  $passthrough = $false
  $noJob = $false
  foreach ($arg in $SshArgs) {
    if ($skip) {
      if ($optO) {
        if ($arg -match '^(?i)RemoteCommand') { $passthrough = $true }
        elseif ($arg -match '^(?i)RequestTTY=no') { $passthrough = $true; $noJob = $true; break }
        $optO = $false
      } elseif ($optL) {
        $sshUser = $arg
        $optL = $false
      }
      $skip = $false
      continue
    }
    if ($null -ne $dest) { $passthrough = $true; break }
    if ($arg -eq '--') { $passthrough = $true; break }
    if ($arg.StartsWith('-') -and $arg.Length -gt 1) {
      $rest = $arg.Substring(1)
      for ($i = 0; $i -lt $rest.Length; $i++) {
        $ch = $rest[$i]
        if ('GNOTVWfMs'.IndexOf($ch) -ge 0) { $passthrough = $true; $noJob = $true; break }
        if ($ch -eq 'l') {
          if ($i + 1 -ge $rest.Length) { $skip = $true; $optL = $true }
          else { $sshUser = $rest.Substring($i + 1) }
          break
        }
        if ($ch -eq 'o') {
          if ($i + 1 -ge $rest.Length) { $skip = $true; $optO = $true }
          elseif ($rest.Substring($i + 1) -match '^(?i)RemoteCommand') { $passthrough = $true }
          elseif ($rest.Substring($i + 1) -match '^(?i)RequestTTY=no') { $passthrough = $true; $noJob = $true }
          break
        }
        if ('BbcDEeFIiJLmpQRSw'.IndexOf($ch) -ge 0) {
          if ($i + 1 -ge $rest.Length) { $skip = $true }
          break
        }
      }
      if ($noJob) { break }
    } else {
      $dest = $arg
    }
  }
  $bridge = (-not $passthrough) -and $dest -and ($dest -notmatch '^(?i)(git|hg|svn)@')
  $jobTitle = $null
  if ((-not $noJob) -and $dest -and ($dest -notmatch '^(?i)(git|hg|svn)@')) {
    $target = if ($dest.Contains('@') -or -not $sshUser) { $dest } else { "$sshUser@$dest" }
    $target = ($target -replace '[\x00-\x1F\x7F]', '').Trim()
    if ($target) { $jobTitle = "ssh $target" }
  }
  $bootstrap = '__OUTPOST_REMOTE_BOOTSTRAP__'
  if ($jobTitle) {
    try {
      [Console]::Write("$([char]27)]7770;outpost;job;$jobTitle$([char]7)")
      if ($bridge) {
        & $realSsh -t @SshArgs $bootstrap
      } else {
        & $realSsh @SshArgs
      }
    } finally {
      [Console]::Write("$([char]27)]7770;outpost;job;$([char]7)")
    }
  } elseif ($bridge) {
    & $realSsh -t @SshArgs $bootstrap
  } else {
    & $realSsh @SshArgs
  }
}

function global:ssh {
  __OutpostInvokeSsh -SshArgs $args
}
"#;

const PWSH_CMD_RUNNER: &str = r#". "$PSScriptRoot\pwsh-init.ps1"
__OutpostInvokeSsh -SshArgs $args
exit $LASTEXITCODE
"#;

const CMD_SSH_SHIM: &str = "@echo off\r\npowershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File \"%~dp0..\\ssh-cmd.ps1\" %*\r\n";

fn write_if_changed(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::read_to_string(path).ok().as_deref() == Some(content) {
        return Ok(());
    }
    fs::write(path, content)
}

fn render_hook(template: &str) -> String {
    template.replace("__OUTPOST_REMOTE_BOOTSTRAP__", REMOTE_BOOTSTRAP)
}

fn ensure_bridge_files(dir: &Path) -> std::io::Result<()> {
    write_if_changed(&dir.join("ssh-hook.sh"), &render_hook(POSIX_SSH_HOOK))?;
    write_if_changed(&dir.join("bash.rc"), BASH_RC)?;
    write_if_changed(&dir.join("wsl-shell.sh"), WSL_SHELL)?;
    write_if_changed(&dir.join("zsh/.zshenv"), ZSH_ZSHENV)?;
    write_if_changed(&dir.join("zsh/.zprofile"), ZSH_ZPROFILE)?;
    write_if_changed(&dir.join("zsh/.zshrc"), ZSH_ZSHRC)?;
    write_if_changed(&dir.join("zsh/.zlogin"), ZSH_ZLOGIN)?;
    write_if_changed(
        &dir.join("fish/vendor_conf.d/outpost-ssh.fish"),
        &render_hook(FISH_HOOK),
    )?;
    if cfg!(windows) {
        write_if_changed(&dir.join("pwsh-init.ps1"), &render_hook(PWSH_INIT))?;
        write_if_changed(&dir.join("ssh-cmd.ps1"), PWSH_CMD_RUNNER)?;
        write_if_changed(&dir.join("win-bin/ssh.cmd"), CMD_SSH_SHIM)?;
    }
    Ok(())
}

/// Local shells inherit the machine CLI when installed for this account. Keep existing commands first.
fn add_machine_cli(command: &mut CommandBuilder, home: &Path) {
    let bin = home.join(".outpost").join("bin");
    let (wrapper, service) = if cfg!(windows) {
        ("outpost.cmd", "outpost-terminal.exe")
    } else {
        ("outpost", "outpost-terminal")
    };
    if !bin.join(wrapper).is_file() || !bin.join(service).is_file() {
        return;
    }
    let Some(path) = command.get_env("PATH") else {
        return;
    };
    let mut entries: Vec<_> = std::env::split_paths(path).collect();
    if !entries.contains(&bin) {
        entries.push(bin);
        if let Ok(path) = std::env::join_paths(entries) {
            command.env("PATH", path);
        }
    }
}

/// Build a configured `CommandBuilder` for a local shell PTY.
/// When the SSH bridge is enabled, injects the shell-appropriate `ssh` hook while
/// preserving normal user shell initialization.
pub fn build_local_command(shell: &str, args: &[String], dir: &Path) -> CommandBuilder {
    let local_command = || {
        let mut command = CommandBuilder::new(shell);
        command.cwd(dir);
        command.env_remove("NO_COLOR");
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        // Codex selects direct PNG graphics when a Kitty window is advertised.
        command.env("TERM_PROGRAM", "Outpost");
        command.env("KITTY_WINDOW_ID", "0");
        if let Some(dirs) = directories::BaseDirs::new() {
            add_machine_cli(&mut command, dirs.home_dir());
        }
        command
    };
    let default_cmd = || {
        let mut command = local_command();
        command.args(args);
        command
    };
    if !is_enabled() {
        return default_cmd();
    }
    let bridge_dir = crate::bridge::data_dir().join("ssh-bridge");
    if ensure_bridge_files(&bridge_dir).is_err() {
        return default_cmd();
    }

    let name = Path::new(shell)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut command = local_command();

    match name.as_str() {
        "bash" if args == ["-l"] => {
            command.env("OUTPOST_SSH_BRIDGE_DIR", &bridge_dir);
            command.args([
                "--rcfile",
                &bridge_dir.join("bash.rc").to_string_lossy(),
                "-i",
            ]);
        }
        "zsh" => {
            command.env("OUTPOST_SSH_BRIDGE_DIR", &bridge_dir);
            if let Ok(orig) = std::env::var("ZDOTDIR") {
                command.env("OUTPOST_ORIG_ZDOTDIR", orig);
            }
            command.env("ZDOTDIR", bridge_dir.join("zsh"));
            command.args(args);
        }
        "fish" => {
            command.env("OUTPOST_SSH_BRIDGE_DIR", &bridge_dir);
            let existing = std::env::var("XDG_DATA_DIRS")
                .unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
            command.env(
                "XDG_DATA_DIRS",
                format!("{}:{existing}", bridge_dir.to_string_lossy()),
            );
            command.args(args);
        }
        "pwsh.exe" | "powershell.exe" | "pwsh" | "powershell" => {
            let init_script = bridge_dir.join("pwsh-init.ps1");
            let escaped = init_script.to_string_lossy().replace('\'', "''");
            command.args(args);
            command.args([
                "-NoExit",
                "-Command",
                &format!("Invoke-Expression ([System.IO.File]::ReadAllText('{escaped}'))"),
            ]);
        }
        "cmd.exe" | "cmd" => {
            let win_bin = bridge_dir.join("win-bin");
            let path = command.get_env("PATH").unwrap_or_default();
            let mut next_path = win_bin.into_os_string();
            if !path.is_empty() {
                next_path.push(";");
                next_path.push(path);
            }
            command.env("PATH", next_path);
            command.args(args);
        }
        "wsl.exe" | "wsl" if args == ["--cd", "~"] => {
            // Translate the Windows bridge directory into WSL via WSLENV `/p` so WSL reuses
            // the exact same POSIX shell init files as macOS/Linux.
            // Use `-e /bin/sh` (not `--`) so wsl.exe execs directly without an outer shell
            // stripping quotes or expanding variables prematurely.
            command.env("OUTPOST_SSH_BRIDGE_DIR", &bridge_dir);
            let wslenv = match std::env::var("WSLENV") {
                Ok(existing) if !existing.is_empty() => {
                    format!("{existing}:OUTPOST_SSH_BRIDGE_DIR/p:OUTPOST_DISABLE_SSH_BRIDGE")
                }
                _ => "OUTPOST_SSH_BRIDGE_DIR/p:OUTPOST_DISABLE_SSH_BRIDGE".into(),
            };
            command.env("WSLENV", wslenv);
            command.args(args);
            command.args([
                "-e",
                "/bin/sh",
                "-c",
                r#"exec /bin/sh "$OUTPOST_SSH_BRIDGE_DIR/wsl-shell.sh""#,
            ]);
        }
        _ => {
            command.args(args);
        }
    }

    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_shell_path_appends_an_installed_cli_once() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(".outpost").join("bin");
        let first = home.path().join("bin");
        let mut command = CommandBuilder::new("shell");
        command.env("PATH", &first);
        add_machine_cli(&mut command, home.path());
        assert_eq!(command.get_env("PATH"), Some(first.as_os_str()));

        fs::create_dir_all(&bin).unwrap();
        for name in if cfg!(windows) {
            ["outpost.cmd", "outpost-terminal.exe"]
        } else {
            ["outpost", "outpost-terminal"]
        } {
            fs::write(bin.join(name), b"").unwrap();
        }
        add_machine_cli(&mut command, home.path());
        add_machine_cli(&mut command, home.path());
        let path: Vec<_> = std::env::split_paths(command.get_env("PATH").unwrap()).collect();
        assert_eq!(path, [first, bin]);
    }

    #[test]
    fn all_shell_hooks_embed_the_same_remote_bootstrap() {
        let bootstrap = REMOTE_BOOTSTRAP;
        assert!(render_hook(POSIX_SSH_HOOK).contains(bootstrap));
        assert!(render_hook(FISH_HOOK).contains(bootstrap));
        assert!(render_hook(PWSH_INIT).contains(bootstrap));
    }

    #[test]
    fn bridge_files_are_lf_and_written_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        ensure_bridge_files(dir.path()).unwrap();
        ensure_bridge_files(dir.path()).unwrap();
        for rel in [
            "ssh-hook.sh",
            "bash.rc",
            "wsl-shell.sh",
            "zsh/.zshenv",
            "zsh/.zprofile",
            "zsh/.zshrc",
            "zsh/.zlogin",
            "fish/vendor_conf.d/outpost-ssh.fish",
        ] {
            let text = fs::read_to_string(dir.path().join(rel)).unwrap();
            assert!(!text.contains('\r'), "{rel} must use LF line endings");
        }
    }
}
