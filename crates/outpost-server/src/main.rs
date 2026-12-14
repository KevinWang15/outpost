//! `outpost-server` binary entrypoint (local, hosted, Gateway and `--supervise-local`).

use outpost_server::app::{AppOptions, AppState};
use outpost_server::auth::Deployment;
use outpost_server::loopback::{loopback_host, TrustProxy};
use outpost_server::supervisor::{run_supervise_local, SuperviseOptions};
use outpost_server::transport::{is_wsl, WslKeepalive};
use std::collections::HashMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[derive(Default)]
struct CliArgs {
    supervise_local: bool,
    create_user: Option<String>,
    client_dir: Option<PathBuf>,
    machine_assets_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    port: Option<u16>,
    host: Option<String>,
    mode: Option<String>,
}

const AUDIT_USAGE: &str = "outpost-server --read-audit PATH [--after SEQ] [--limit COUNT]";

fn read_audit(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let path = args.next().ok_or_else(|| anyhow::anyhow!(AUDIT_USAGE))?;
    let mut after = None;
    let mut limit = None;
    while let Some(arg) = args.next() {
        let value = args.next().ok_or_else(|| anyhow::anyhow!(AUDIT_USAGE))?;
        match arg.as_str() {
            "--after" if after.is_none() => after = Some(value.parse()?),
            "--limit" if limit.is_none() => limit = Some(value.parse()?),
            _ => anyhow::bail!(AUDIT_USAGE),
        }
    }
    let page = outpost_server::gateway::read_audit(path.as_ref(), after, limit.unwrap_or(100))?;
    let mut out = std::io::stdout().lock();
    for event in page {
        writeln!(out, "{event}")?;
    }
    Ok(())
}

fn parse_args(mut args: impl Iterator<Item = String>) -> anyhow::Result<CliArgs> {
    let mut out = CliArgs::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--create-user" => {
                out.create_user =
                    Some(args.next().ok_or_else(|| {
                        anyhow::anyhow!("--create-user requires an email address")
                    })?);
            }
            "--supervise-local" => out.supervise_local = true,
            "--client-dir" => {
                out.client_dir =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        anyhow::anyhow!("--client-dir requires a path")
                    })?));
            }
            "--machine-assets-dir" => {
                out.machine_assets_dir =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        anyhow::anyhow!("--machine-assets-dir requires a path")
                    })?));
            }
            "--data-dir" => {
                out.data_dir =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        anyhow::anyhow!("--data-dir requires a path")
                    })?));
            }
            "--port" => {
                let raw = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--port requires an integer"))?;
                out.port = Some(raw.parse::<u16>()?);
            }
            "--host" => {
                out.host = Some(
                    args.next()
                        .ok_or_else(|| anyhow::anyhow!("--host requires an address"))?,
                );
            }
            "--mode" => {
                out.mode =
                    Some(args.next().ok_or_else(|| {
                        anyhow::anyhow!("--mode requires local, hosted or gateway")
                    })?);
            }
            "--version" | "-V" => {
                println!("outpost-server {}", outpost_protocol::WORKSPACE_VERSION);
                std::process::exit(0);
            }
            "--help" | "-h" => {
                println!(
                    "Usage: outpost-server [--supervise-local] [--mode local|hosted|gateway] [--create-user EMAIL] [--host ADDR] [--port PORT] [--data-dir PATH] [--client-dir PATH]\n       {AUDIT_USAGE}"
                );
                std::process::exit(0);
            }
            other => anyhow::bail!("Unknown option: {other}"),
        }
    }
    Ok(out)
}

fn default_data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("OUTPOST_DATA_DIR")
        && !d.trim().is_empty()
    {
        return PathBuf::from(d);
    }
    directories::BaseDirs::new()
        .map(|b| b.home_dir().join(".outpost"))
        .unwrap_or_else(|| PathBuf::from(".outpost"))
}

fn auto_detect_client_dir() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for candidate in [
            dir.join("client"),
            dir.join("../client"),
            dir.join("../dist/client"),
        ] {
            if candidate.join("index.html").is_file() {
                return Some(candidate);
            }
        }
    }
    let cwd_dist = PathBuf::from("dist/client");
    if cwd_dist.join("index.html").is_file() {
        return Some(cwd_dist);
    }
    None
}

fn main() -> anyhow::Result<()> {
    // An auditor only needs read access to the journal. Never load service
    // configuration, open the account store or start listeners in this mode.
    let mut args = std::env::args().skip(1).peekable();
    if args.next_if_eq("--read-audit").is_some() {
        return read_audit(args);
    }
    let _ = dotenvy::dotenv();
    let mut cli = parse_args(args)?;
    let data_dir = cli.data_dir.take().unwrap_or_else(default_data_dir);

    if cli.supervise_local && cli.create_user.is_some() {
        anyhow::bail!("--create-user requires gateway mode");
    }
    if cli.supervise_local {
        let port = cli
            .port
            .or_else(|| std::env::var("PORT").ok().and_then(|v| v.parse().ok()))
            .unwrap_or(6620);
        let code = run_supervise_local(SuperviseOptions {
            data_dir,
            port,
            machine_assets_dir: cli.machine_assets_dir,
            client_dir: cli.client_dir,
        })?;
        std::process::exit(code);
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async_main(cli, data_dir))
}

async fn async_main(cli: CliArgs, data_dir: PathBuf) -> anyhow::Result<()> {
    let mut env: HashMap<String, String> = std::env::vars().collect();

    let port: u16 = match cli.port {
        Some(p) => p,
        None => match env.get("PORT") {
            Some(raw) => raw
                .parse::<u16>()
                .map_err(|_| anyhow::anyhow!("PORT must be an integer between 0 and 65535"))?,
            None => 3000,
        },
    };

    let mode = cli
        .mode
        .or_else(|| env.get("OUTPOST_MODE").cloned())
        .unwrap_or_else(|| "local".to_owned());
    if mode != "local" && mode != "hosted" && mode != "gateway" {
        anyhow::bail!("OUTPOST_MODE must be local, hosted or gateway");
    }

    let client_dir = cli.client_dir.or_else(auto_detect_client_dir);
    let trust_proxy = TrustProxy::parse(env.get("OUTPOST_TRUST_PROXY").map(String::as_str))
        .map_err(|e| anyhow::anyhow!(e))?;
    let gateway_config = env.remove("OUTPOST_GATEWAY_CONFIG").map(PathBuf::from);
    if let Some(email) = cli.create_user {
        anyhow::ensure!(mode == "gateway", "--create-user requires gateway mode");
        let password =
            outpost_server::gateway::create_user(&data_dir.join("gateway"), &email).await?;
        println!("Temporary password (expires in 24 hours): {password}");
        return Ok(());
    }
    anyhow::ensure!(
        gateway_config.is_none() || mode == "gateway",
        "OUTPOST_GATEWAY_CONFIG requires gateway mode"
    );

    if mode == "gateway" {
        let config = gateway_config
            .ok_or_else(|| anyhow::anyhow!("Gateway requires OUTPOST_GATEWAY_CONFIG"))?;
        let origin = env
            .get("PUBLIC_APP_URL")
            .ok_or_else(|| anyhow::anyhow!("Gateway requires PUBLIC_APP_URL"))?;
        // The browser listener sits behind the operator's HTTPS ingress.
        // The WSS listener has its own address and terminates TLS itself.
        let host = cli.host.or_else(|| env.get("HOST").cloned());
        let host = loopback_host(host.as_deref(), "HOST").map_err(|e| anyhow::anyhow!(e))?;
        let gateway = outpost_server::gateway::Gateway::open(
            &config,
            data_dir.join("gateway"),
            origin,
            &env,
            trust_proxy,
            client_dir,
        )
        .await?;
        let listener = TcpListener::bind((host.as_str(), port)).await?;
        println!(
            "Outpost Gateway HTTP ingress listening at http://{}",
            listener.local_addr()?
        );
        return gateway.serve(listener, shutdown_signal()).await;
    }

    let built = client_dir.is_some() || cfg!(feature = "embed-client");

    let deployment = if mode == "hosted" {
        let public_url = env.get("PUBLIC_APP_URL").cloned().unwrap_or_else(|| {
            if built {
                format!("http://127.0.0.1:{port}")
            } else {
                "http://127.0.0.1:5173".into()
            }
        });
        Arc::new(Deployment::open_hosted(data_dir.clone(), &public_url, None, None, &env).await?)
    } else {
        let machine_origin = env.get("OUTPOST_MACHINE_ORIGIN").map(String::as_str);
        Arc::new(Deployment::open_local(data_dir.clone(), machine_origin, true, None)?)
    };

    let wsl = is_wsl();
    let mut wsl_keepalive = if wsl {
        Some(WslKeepalive::start(&data_dir, "server"))
    } else {
        None
    };

    let multiplex = env.get("OUTPOST_SSH_MULTIPLEX").map(String::as_str) != Some("0");

    let state = AppState::new(AppOptions {
        deployment: deployment.clone(),
        env: env.clone(),
        trust_proxy,
        multiplex,
        client_dir,
        start_initial_local_setup: true,
    })
    .await?;

    let host = if mode == "hosted" {
        cli.host.or_else(|| env.get("HOST").cloned()).unwrap_or_else(|| {
            if deployment.is_production() {
                "0.0.0.0".into()
            } else {
                "127.0.0.1".into()
            }
        })
    } else if let Some(h) = cli.host.or_else(|| env.get("HOST").cloned()) {
        loopback_host(Some(&h), "HOST").map_err(|e| anyhow::anyhow!(e))?
    } else if wsl {
        "0.0.0.0".into()
    } else {
        "127.0.0.1".into()
    };

    let addr: SocketAddr = format!("{host}:{port}").parse()?;
    let listener = TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    println!("Outpost {mode} mode listening at http://{bound}");

    let router = outpost_server::build_router(state.clone());
    let st_close = state.clone();
    let shutdown = async move {
        shutdown_signal().await;
        st_close.close().await;
    };

    let res = outpost_server::serve_with_nodelay(listener, router, shutdown).await;
    if let Some(ref mut ka) = wsl_keepalive {
        ka.stop();
    }
    res?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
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
}
