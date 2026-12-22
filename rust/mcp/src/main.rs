//! CLI entrypoint for the standalone `rubylight-mcp` server.
//!
//! Runs over `stdio` by default. Supports:
//! - `--manifest <path>`: optional JSON run manifest scoping `dev_process`
//!   ownership verification and endpoint discovery.
//! - `--doctor`: probes Nightjar Desktop and Rubylight Host bridges (or strictly
//!   the `--manifest` endpoints when `--manifest` is supplied, verifying
//!   `bridge_info` identity), prints a JSON diagnostic report, and exits `0`
//!   when healthy or `2` otherwise.
//! - `--http <127.0.0.1:port>`: hardened loopback-only Streamable HTTP
//!   requiring a CSPRNG Bearer token, exact loopback `Host` header, loopback-only
//!   `Origin`, and a 2 MiB request body cap.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use rmcp::ServiceExt;
use rubylight_mcp::{
    HttpServerConfig, IpcTargetMode, McpIpcClient, ProcessManager, RubylightMcpServer, RunManifest,
    build_http_router_with_process_manager, evaluate_doctor_probes, generate_bearer_token,
    validate_loopback_addr, validate_socket_override,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[derive(Clone, Copy, Debug, ValueEnum)]
enum TargetArg {
    Auto,
    Nightjar,
    Host,
}

impl From<TargetArg> for IpcTargetMode {
    fn from(arg: TargetArg) -> Self {
        match arg {
            TargetArg::Auto => Self::Auto,
            TargetArg::Nightjar => Self::Nightjar,
            TargetArg::Host => Self::Host,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "rubylight-mcp",
    version,
    about = "Standalone dual-mode MCP server for Rubylight Host and Nightjar Desktop"
)]
struct Cli {
    /// Enable Profile B diagnostic tools (`dev_*`). Disabled by default.
    #[arg(long)]
    dev: bool,

    /// Which localhost bridge to target.
    #[arg(long, value_enum, default_value_t = TargetArg::Auto)]
    target: TargetArg,

    /// Explicit Unix domain socket or Windows named-pipe path override.
    #[arg(long, alias = "pipe")]
    socket: Option<PathBuf>,

    /// Optional JSON run manifest identifying owned test processes and IPC endpoints.
    #[arg(long)]
    manifest: Option<PathBuf>,

    /// Probe reachable bridges, print a JSON diagnostic report, and exit (0 if reachable, 2 if none).
    #[arg(long)]
    doctor: bool,

    /// Emit JSON output for `--doctor` (enabled by default; accepted for CLI compatibility).
    #[arg(long)]
    json: bool,

    /// Optional loopback-only Streamable HTTP bind address (e.g. 127.0.0.1:8787).
    #[arg(long)]
    http: Option<String>,

    /// Explicit Bearer token for `--http` mode.
    #[arg(long, conflicts_with = "token_file")]
    token: Option<String>,

    /// Path to a file containing the Bearer token for `--http` mode.
    #[arg(long, conflicts_with = "token")]
    token_file: Option<PathBuf>,
}

fn load_bearer_token(cli: &Cli) -> Result<String> {
    if let Some(tok) = &cli.token {
        let trimmed = tok.trim();
        if trimmed.is_empty() {
            bail!("--token must not be empty");
        }
        return Ok(trimmed.to_owned());
    }
    if let Some(path) = &cli.token_file {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read --token-file {}", path.display()))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            bail!("--token-file {} is empty", path.display());
        }
        return Ok(trimmed.to_owned());
    }
    let generated = generate_bearer_token().map_err(anyhow::Error::msg)?;
    // Print once to stderr so stdout remains unpolluted.
    eprintln!("rubylight-mcp HTTP bearer token: {generated}");
    Ok(generated)
}

#[tokio::main]
async fn main() -> Result<()> {
    // Log strictly to stderr so stdio JSON-RPC frames on stdout are never corrupted.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let manifest = match &cli.manifest {
        Some(path) => Some(RunManifest::load(path).map_err(anyhow::Error::msg)?),
        None => None,
    };

    let target: IpcTargetMode = cli.target.into();
    validate_socket_override(target, cli.socket.as_deref(), manifest.as_ref())
        .map_err(anyhow::Error::msg)?;

    let ipc = Arc::new(McpIpcClient::new_with_manifest(
        target,
        cli.socket.clone(),
        manifest.as_ref(),
    ));

    if cli.doctor {
        let probes = ipc.probe_candidates().await;
        let eval = evaluate_doctor_probes(probes, manifest.as_ref());
        let report = json!({
            "version": env!("CARGO_PKG_VERSION"),
            "dev_enabled": cli.dev,
            "manifest": manifest,
            "ok": eval.ok,
            "reachable_count": eval.reachable_count,
            "verified_count": eval.verified_count,
            "expected_count": eval.expected_count,
            "error": eval.error,
            "endpoints": eval.endpoints,
        });
        println!("{}", serde_json::to_string_pretty(&report)?);
        if !eval.ok {
            std::process::exit(2);
        }
        return Ok(());
    }

    let process_manager = Arc::new(ProcessManager::new(manifest));

    if let Some(http_arg) = &cli.http {
        let parsed: SocketAddr = http_arg.parse().with_context(|| {
            format!("invalid --http socket address '{http_arg}' (expected e.g. 127.0.0.1:8787)")
        })?;
        let bind_addr = validate_loopback_addr(parsed).map_err(anyhow::Error::msg)?;
        let bearer_token = load_bearer_token(&cli)?;

        let listener = tokio::net::TcpListener::bind(bind_addr)
            .await
            .with_context(|| format!("failed to bind --http listener on {bind_addr}"))?;
        let local_addr = listener.local_addr()?;

        let ct = CancellationToken::new();
        let router = build_http_router_with_process_manager(
            HttpServerConfig {
                port: local_addr.port(),
                bearer_token,
                dev_enabled: cli.dev,
                ipc,
                cancellation_token: ct.clone(),
            },
            process_manager,
        );

        eprintln!("rubylight-mcp listening on http://{local_addr}/mcp");

        let shutdown_ct = ct.clone();
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = tokio::signal::ctrl_c().await;
                shutdown_ct.cancel();
            })
            .await
            .context("HTTP server exited with error")?;
        return Ok(());
    }

    let server = RubylightMcpServer::new_with_process_manager(ipc, cli.dev, process_manager);
    let service = server
        .serve(rmcp::transport::io::stdio())
        .await
        .context("failed to initialize stdio MCP transport")?;
    service
        .waiting()
        .await
        .context("stdio MCP service failed")?;
    Ok(())
}
