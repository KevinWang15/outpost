//! Standalone CLI & local Web UI entrypoint for `outpost-history-manager`.

use anyhow::{bail, Context, Result};
use outpost_history_manager::deleter::{run_scan, ManagerConfig};
use outpost_history_manager::model::{ScanReport, TreeNode, TreeNodeKind};
use outpost_history_manager::server::{build_router, AppState};
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::net::TcpListener;

#[derive(Debug)]
struct CliArgs {
    mcp: bool,
    host: String,
    port: u16,
    history_db: Option<PathBuf>,
    data_dir: PathBuf,
    state_dir: PathBuf,
    machine_id: Option<String>,
    open_browser: bool,
    scan_only: bool,
    json: bool,
    max_depth: usize,
}

fn default_outpost_dir() -> PathBuf {
    if let Ok(d) = std::env::var("OUTPOST_DATA_DIR")
        && !d.trim().is_empty()
    {
        return PathBuf::from(d);
    }
    directories::BaseDirs::new()
        .map(|b| b.home_dir().join(".outpost"))
        .unwrap_or_else(|| PathBuf::from(".outpost"))
}

fn default_state_dir() -> PathBuf {
    if let Ok(d) = std::env::var("OUTPOST_STATE_DIRECTORY")
        && !d.trim().is_empty()
    {
        return PathBuf::from(d);
    }
    directories::BaseDirs::new()
        .map(|b| b.home_dir().join(".outpost"))
        .unwrap_or_else(|| PathBuf::from(".outpost"))
}

fn print_help() {
    println!(
        r#"outpost-history-manager {}
Manage Outpost MCP session history transcripts on disk and in the semantic database (history.sqlite).

USAGE:
    outpost-history-manager [OPTIONS]
    outpost-history-manager mcp [OPTIONS]

SUBCOMMANDS:
    mcp                   Run standalone opt-in stdio MCP server (2025-06-18) for agent recall & cleanup

OPTIONS:
    --host <ADDR>         Bind address for the local Web UI (default: 127.0.0.1)
    --port <PORT>         Port for the local Web UI (default: 6625; 0 picks an ephemeral port)
    --history-db <PATH>   Explicit path to Outpost history.sqlite (or history/<user_id>.sqlite)
    --data-dir <PATH>     Outpost server data directory (default: $OUTPOST_DATA_DIR or ~/.outpost)
    --state-dir <PATH>    Outpost machine state directory (default: $OUTPOST_STATE_DIRECTORY or ~/.outpost)
    --machine-id <ID>     Filter / match a specific machine ID inside multi-machine history.sqlite
    --open                Attempt to open the Web UI URL in the default browser
    --scan-only           Print filesystem tree & semantic DB summary to stdout and exit
    --json                With --scan-only, output full ScanReport as JSON
    --max-depth <N>       Max tree depth for --scan-only text output (default: 3)
    -V, --version         Print version
    -h, --help            Print this help message"#,
        env!("CARGO_PKG_VERSION")
    );
}

fn parse_args() -> Result<CliArgs> {
    let mut mcp = false;
    let mut host = "127.0.0.1".to_owned();
    let mut port: u16 = 6625;
    let mut history_db: Option<PathBuf> = None;
    let mut data_dir = default_outpost_dir();
    let mut state_dir = default_state_dir();
    let mut machine_id: Option<String> = None;
    let mut open_browser = false;
    let mut scan_only = false;
    let mut json = false;
    let mut max_depth = 3usize;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "mcp" | "--mcp" => mcp = true,
            "--host" => {
                host = args.next().context("--host requires an address")?;
            }
            "--port" => {
                let raw = args.next().context("--port requires a port number")?;
                port = raw.parse().context("--port must be an integer 0..=65535")?;
            }
            "--history-db" => {
                history_db = Some(PathBuf::from(
                    args.next().context("--history-db requires a file path")?,
                ));
            }
            "--data-dir" => {
                data_dir = PathBuf::from(args.next().context("--data-dir requires a directory")?);
            }
            "--state-dir" => {
                state_dir =
                    PathBuf::from(args.next().context("--state-dir requires a directory")?);
            }
            "--machine-id" => {
                machine_id = Some(args.next().context("--machine-id requires an ID")?);
            }
            "--open" => open_browser = true,
            "--scan-only" => scan_only = true,
            "--json" => json = true,
            "--max-depth" => {
                let raw = args.next().context("--max-depth requires an integer")?;
                max_depth = raw.parse().context("--max-depth must be an integer")?;
            }
            "-V" | "--version" => {
                println!("outpost-history-manager {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            other => bail!("Unknown option: {other}. Run with --help for usage."),
        }
    }

    Ok(CliArgs {
        mcp,
        host,
        port,
        history_db,
        data_dir,
        state_dir,
        machine_id,
        open_browser,
        scan_only,
        json,
        max_depth,
    })
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut val = bytes as f64;
    let mut idx = 0usize;
    while val >= 1024.0 && idx + 1 < UNITS.len() {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else {
        format!("{val:.1} {}", UNITS[idx])
    }
}

fn print_tree_node(
    node: &TreeNode,
    prefix: &str,
    is_last: bool,
    depth: usize,
    max_depth: usize,
    db_available: bool,
) {
    let branch = if depth == 0 {
        ""
    } else if is_last {
        "└─ "
    } else {
        "├─ "
    };
    let s = &node.stats;
    let db_tag = if !db_available {
        "no DB".to_owned()
    } else if s.db_orphan_count > 0 && s.item_count == s.db_orphan_count {
        format!("db-orphan ({} msgs)", s.db_messages)
    } else if s.indexed_count == s.item_count && s.item_count > 0 {
        format!(
            "indexed ({} chunks, {} vecs)",
            s.db_embedded_chunks, s.db_vectors
        )
    } else if s.indexed_count + s.partial_count + s.text_only_count + s.stale_count > 0 {
        format!(
            "{}/{} in DB ({} emb / {} pend)",
            s.indexed_count + s.partial_count + s.text_only_count + s.stale_count,
            s.item_count,
            s.db_embedded_chunks,
            s.db_pending_chunks
        )
    } else {
        "not indexed".to_owned()
    };

    let kind_icon = match node.kind {
        TreeNodeKind::Directory => "[DIR]",
        TreeNodeKind::File => "     ",
    };
    let count_str = match node.kind {
        TreeNodeKind::Directory => format!(" ({} files)", s.item_count),
        TreeNodeKind::File => String::new(),
    };

    println!(
        "{prefix}{branch}{kind_icon} {}  {:>10}{}  [{}]",
        node.name,
        human_bytes(s.total_disk_bytes),
        count_str,
        db_tag
    );

    if depth < max_depth && !node.children.is_empty() {
        let child_prefix = if depth == 0 {
            prefix.to_owned()
        } else if is_last {
            format!("{prefix}   ")
        } else {
            format!("{prefix}│  ")
        };
        let total = node.children.len();
        let show = total.min(25);
        for (idx, child) in node.children.iter().take(show).enumerate() {
            let last = idx + 1 == show && total <= show;
            print_tree_node(child, &child_prefix, last, depth + 1, max_depth, db_available);
        }
        if total > show {
            println!("{child_prefix}└─ ... and {} more", total - show);
        }
    }
}

fn print_scan_report(report: &ScanReport, max_depth: usize) {
    println!(
        "Outpost Session History Scan ({} ms)",
        report.scan_duration_ms
    );
    println!("============================================================");
    println!(
        "Disk transcripts: {} files | {} total ({} primary + {} fallback)",
        report.summary.item_count - report.summary.db_orphan_count - report.summary.remote_count,
        human_bytes(report.summary.total_disk_bytes),
        human_bytes(report.summary.disk_bytes),
        human_bytes(report.summary.fallback_bytes)
    );
    if report.database.available {
        let db = &report.database;
        println!(
            "Semantic DB:      {} ({}, freelist {})",
            db.path.as_deref().unwrap_or(""),
            human_bytes(db.total_file_bytes),
            human_bytes(db.freelist_bytes)
        );
        println!(
            "                  {} sources | {} messages | {} docs ({} orphan) | {} chunks ({} orphan) | {} vectors ({}/{} embedded)",
            db.total_sources,
            db.total_messages,
            db.total_documents,
            db.orphan_documents,
            db.total_chunks,
            db.orphan_chunks,
            db.total_embeddings,
            db.embedded_chunks,
            db.searchable_chunks
        );
    } else {
        println!(
            "Semantic DB:      not loaded ({})",
            report
                .database
                .error
                .as_deref()
                .unwrap_or("no history.sqlite discovered")
        );
    }
    println!();
    println!("Filesystem Tree (sorted by size):");
    for (idx, root) in report.filesystem_tree.iter().enumerate() {
        print_tree_node(
            root,
            "",
            idx + 1 == report.filesystem_tree.len(),
            0,
            max_depth,
            report.database.available,
        );
    }
    if !report.db_only_tree.is_empty() {
        println!();
        println!("DB-Only / Orphaned Entries:");
        for (idx, root) in report.db_only_tree.iter().enumerate() {
            print_tree_node(
                root,
                "",
                idx + 1 == report.db_only_tree.len(),
                0,
                max_depth,
                report.database.available,
            );
        }
    }
    if !report.warnings.is_empty() {
        println!();
        for w in &report.warnings {
            println!("Warning: {w}");
        }
    }
}

fn try_open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let cmd = ("open", vec![url]);
    #[cfg(target_os = "linux")]
    let cmd = ("xdg-open", vec![url]);
    #[cfg(target_os = "windows")]
    let cmd = ("cmd", vec!["/C", "start", "", url]);

    let _ = std::process::Command::new(cmd.0)
        .args(cmd.1)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[tokio::main]
async fn main() -> Result<()> {
    let raw_args: Vec<String> = std::env::args().collect();
    if raw_args.get(1).map(String::as_str) == Some("wsl-bridge") {
        let action = raw_args
            .get(2)
            .map(String::as_str)
            .context("wsl-bridge requires an action: scan, delete, or preview")?;
        return outpost_history_manager::wsl_bridge::handle_cli_subcommand(action);
    }

    let args = parse_args()?;
    let config = ManagerConfig {
        data_dir: args.data_dir,
        state_dir: args.state_dir,
        history_db: args.history_db,
        machine_id: args.machine_id,
    };

    if args.mcp {
        return outpost_history_manager::mcp::serve_mcp_stdio(
            config,
            tokio::io::stdin(),
            tokio::io::stdout(),
        )
        .await;
    }

    if args.scan_only {
        let snap = tokio::task::spawn_blocking(move || run_scan(&config)).await?;
        if args.json {
            println!("{}", serde_json::to_string_pretty(&snap.report)?);
        } else {
            print_scan_report(&snap.report, args.max_depth);
        }
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let state = tokio::task::spawn_blocking(move || AppState::new(config)).await?;
    let router = build_router(state.clone());

    let addr: SocketAddr = format!("{}:{}", args.host, args.port)
        .parse()
        .with_context(|| format!("Invalid bind address {}:{}", args.host, args.port))?;
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("Failed to bind to {addr}"))?;
    let local_addr = listener.local_addr()?;
    let url = format!("http://{local_addr}");

    {
        let snap = state.snapshot.read();
        println!("Outpost History Manager listening at {url}");
        println!(
            "  Disk: {} indexed paths ({}) | DB: {}",
            snap.report.summary.item_count
                - snap.report.summary.db_orphan_count
                - snap.report.summary.remote_count,
            human_bytes(snap.report.summary.total_disk_bytes),
            if snap.report.database.available {
                format!(
                    "{} ({}, {} sources, {} vectors)",
                    snap.report.database.path.as_deref().unwrap_or(""),
                    human_bytes(snap.report.database.total_file_bytes),
                    snap.report.database.total_sources,
                    snap.report.database.total_embeddings
                )
            } else {
                "not loaded (pass --history-db <PATH> or load in UI)".to_owned()
            }
        );
    }

    if args.open_browser {
        try_open_browser(&url);
    }

    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            println!("\nShutting down Outpost History Manager...");
        })
        .await?;
    Ok(())
}
