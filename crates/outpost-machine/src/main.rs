//! `outpost-terminal` (symlinked as `outpost`): single-binary Outpost machine service.

use outpost_machine::db::InstallationMode;
use outpost_machine::error::{MachineError, MachineResult};
use outpost_machine::installation::{authorize_node, enroll_ssh, format_status, unenroll};
use outpost_machine::node::serve_node;
use outpost_machine::outbound::{enroll_outbound, run_outbound};
use outpost_machine::ssh_bridge::{run_ssh_shell, run_ssh_wrap};
use outpost_machine::state::{read_mcp_binding, read_session_binding, StateDir};
use outpost_machine::terminal::serve_terminal;
use outpost_protocol::terminal::TERMINAL_PROTOCOL_VERSION;
use std::path::PathBuf;

const USAGE: &str = "\
Usage: outpost COMMAND
  new [DIR] [OPTIONS]  create a new session (interactive TUI or --yes) and open in Outpost
  ls                   list Outpost sessions on this machine
  attach SESSION       open an existing session in an enclosing Outpost terminal
  install-cli          install the `outpost` command onto PATH (~/.local/bin/outpost)
  node --socket PATH   the machine end of Outpost's connection (Outpost runs it)
  serve | chat-serve   a session's terminal service or chat host (the node runs them)
  enroll ssh SOCKET    bind this machine to the Outpost instance opening SSH
  enroll outbound URL ID enroll with a single-use code read on stdin
  connect              maintain this machine's enrolled outbound connection
  status | unenroll    inspect ownership or release the local enrollment
  uninstall            disconnect and remove the installed executable after sessions stop
  mcp | hook           Outpost's MCP server and activity hook (coding tools run them)
  publish FILE [NAME]  share a file with the user of this session
  open URL             open a link on the user's computer
  signal TYPE JSON     send a signal to the user's terminal
  agent codex | kimi KIMI | deepseek DSH | antigravity AGY | pi PI | nex NEX   ACP adapters for chat
  --version";

#[tokio::main]
async fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let role = raw_args.first().map(String::as_str).unwrap_or("");
    let args = if raw_args.len() > 1 { &raw_args[1..] } else { &[] };
    let initial_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    match dispatch(role, args, &initial_cwd).await {
        Ok(code) => {
            if code != 0 {
                std::process::exit(code);
            }
        }
        Err(err) => {
            if role == "hook" {
                // An observation failure must never veto a coding tool's action.
                return;
            }
            eprintln!("outpost: {}", err.message);
            std::process::exit(1);
        }
    }
}

async fn dispatch(role: &str, args: &[String], initial_cwd: &std::path::Path) -> MachineResult<i32> {
    let session_cmd = matches!(role, "mcp" | "hook" | "publish" | "open" | "signal");
    let binding = if role == "mcp" {
        read_mcp_binding()?
    } else if session_cmd {
        read_session_binding()?
    } else {
        None
    };

    let state = binding
        .as_ref()
        .map(|b| b.state_dir().clone())
        .unwrap_or_else(StateDir::default_user);

    let should_enter = !matches!(role, "agent" | "--version" | "ssh-shell" | "ssh-wrap")
        && (!session_cmd || binding.is_some());
    if should_enter {
        state.enter()?;
    }

    match role {
        "--version" => {
            if !args.is_empty() {
                if args.len() != 2 || args[0] != "--socket" {
                    return Err(MachineError::bad_request(USAGE));
                }
                let owner = authorize_node(&state, &args[1])?;
                if owner.mode != InstallationMode::Ssh {
                    return Err(MachineError::conflict(
                        "This machine uses outbound enrollment.",
                    ));
                }
            }
            println!(
                "outpost-terminal {} protocol {}",
                env!("CARGO_PKG_VERSION"),
                TERMINAL_PROTOCOL_VERSION
            );
            Ok(0)
        }
        "enroll" => {
            let (install, rest) = if args.first().map(String::as_str) == Some("--install") {
                (true, &args[1..])
            } else {
                (false, args)
            };
            match rest {
                [mode, socket] if mode == "ssh" => {
                    enroll_ssh(&state, socket, install).await?;
                    Ok(0)
                }
                [mode, url, target_id] if mode == "outbound" => {
                    enroll_outbound(&state, url, target_id, install).await?;
                    Ok(0)
                }
                _ => Err(MachineError::bad_request(USAGE)),
            }
        }
        "unenroll" | "uninstall" => {
            if !args.is_empty() {
                return Err(MachineError::bad_request(USAGE));
            }
            unenroll(&state, role == "uninstall").await?;
            Ok(0)
        }
        "status" => {
            if !args.is_empty() {
                return Err(MachineError::bad_request(USAGE));
            }
            println!("{}", format_status(&state)?);
            Ok(0)
        }
        "connect" => {
            if !args.is_empty() {
                return Err(MachineError::bad_request(USAGE));
            }
            run_outbound(&state).await?;
            Ok(0)
        }
        "node" => {
            if args.len() != 2 || args[0] != "--socket" {
                return Err(MachineError::bad_request(USAGE));
            }
            serve_node(state, &args[1]).await?;
            Ok(0)
        }
        "serve" => {
            serve_terminal(state).await?;
            Ok(0)
        }
        "ssh-shell" => run_ssh_shell(&state, initial_cwd),
        "ssh-wrap" => {
            run_ssh_wrap(
                &state,
                args.first().map(String::as_str),
                if args.len() > 1 { &args[1..] } else { &[] },
                initial_cwd,
            )
            .await
        }
        // Phase 4 commands (`chat-serve`, `mcp`, `hook`, `publish`, `open`, `signal`, `agent`, CLI/TUI).
        "chat-serve" | "mcp" | "hook" | "publish" | "open" | "signal" | "agent" | "new"
        | "create" | "ls" | "list" | "attach" | "install-cli" => Err(MachineError::new(
            501,
            format!("Command `{role}` is scheduled for Phase 4."),
        )),
        _ => Err(MachineError::bad_request(USAGE)),
    }
}
