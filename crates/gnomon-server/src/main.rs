//! The `gnomon` command.
//!
//! ```text
//! gnomon serve [--config <file>] [--no-api] [--no-mcp] [--no-worker]
//! gnomon mcp [--config <file>]
//! ```
//!
//! `gnomon mcp` serves MCP over standard input and output, for a client on
//! the same machine, as the caller whose JWT is in `GNOMON_MCP_TOKEN`
//! (ADR-0019). It runs no worker and listens on no port.
//!
//! The configuration is a TOML file with `GNOMON_*` variables laid over it,
//! or the variables alone when no file is named (`gnomon::config`). The
//! database's connection string is in `GNOMON_DATABASE_URL`, never in the
//! file or on the command line, because it holds a password. Logs go to
//! standard error, filtered by `RUST_LOG` (default `info`).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use gnomon::config::{Config, DATABASE_URL_VARIABLE, MCP_TOKEN_VARIABLE, process_env};
use gnomon_server::{App, Components, StartError, serve, serve_stdio};

#[derive(Parser)]
#[command(
    name = "gnomon",
    version,
    about = "A bi-temporal knowledge graph in plain Postgres"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Runs the HTTP API, MCP and the queue worker in one process.
    Serve(ServeArgs),
    /// Serves MCP over standard input and output, as the caller whose JWT is
    /// in GNOMON_MCP_TOKEN.
    Mcp(McpArgs),
}

#[derive(clap::Args)]
struct McpArgs {
    /// The configuration file, in TOML.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
}

#[derive(clap::Args)]
struct ServeArgs {
    /// The configuration file, in TOML.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Does not serve the HTTP API.
    #[arg(long)]
    no_api: bool,
    /// Does not serve MCP.
    #[arg(long)]
    no_mcp: bool,
    /// Does not run the queue worker.
    #[arg(long)]
    no_worker: bool,
}

fn main() -> ExitCode {
    // ADR-0021: aws-lc-rs is the one crypto provider. The library never
    // installs a process default, so the binary does, before any client or
    // verifier is built. Each call fails only if a default is already set,
    // which nothing has done this early.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let _ = jsonwebtoken::crypto::aws_lc::DEFAULT_PROVIDER.install_default();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("gnomon: the runtime cannot start: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = match cli.command {
        Command::Serve(args) => runtime.block_on(run_serve(args)),
        Command::Mcp(args) => runtime.block_on(run_mcp(args)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("gnomon: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The configuration in `file`, or in the environment alone, and the state
/// it describes.
async fn load(file: Option<&PathBuf>) -> Result<(Config, Arc<App>), StartError> {
    let config = match file {
        Some(path) => Config::from_file(path)?,
        None => Config::from_value(serde_json::json!({}), process_env()?)?,
    };
    let url = std::env::var(DATABASE_URL_VARIABLE).map_err(|_| StartError::NoDatabase)?;
    let app = Arc::new(App::from_config(&config, &url, |name| std::env::var(name).ok()).await?);
    Ok((config, app))
}

/// `gnomon mcp`: the token comes from the environment, as the MCP
/// specification has a stdio server take its credentials.
async fn run_mcp(args: McpArgs) -> Result<(), StartError> {
    let token = std::env::var(MCP_TOKEN_VARIABLE).map_err(|_| StartError::NoToken)?;
    let (_, app) = load(args.config.as_ref()).await?;
    serve_stdio(app, token).await
}

async fn run_serve(args: ServeArgs) -> Result<(), StartError> {
    let (config, app) = load(args.config.as_ref()).await?;
    let components = Components {
        api: !args.no_api,
        mcp: !args.no_mcp,
        worker: !args.no_worker,
    };
    let address = config.server.listen;
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|source| StartError::Listen { address, source })?;
    let bound = listener
        .local_addr()
        .map_err(|source| StartError::Listen { address, source })?;
    // Readiness waits for each issuer's keys, so fetch them now and not on
    // the first token.
    let warming = app.clone();
    tokio::spawn(async move { warming.verifier().warm().await });
    tracing::info!(
        api = components.api,
        mcp = components.mcp,
        worker = components.worker,
        "listening on http://{bound}"
    );
    serve(listener, app, components, shutdown())
        .await
        .map_err(|source| StartError::Listen { address, source })?;
    tracing::info!("stopped");
    Ok(())
}

/// Resolves on SIGTERM or Ctrl-C.
async fn shutdown() {
    #[cfg(unix)]
    {
        let mut term =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(term) => term,
                Err(_) => {
                    let _ = tokio::signal::ctrl_c().await;
                    return;
                }
            };
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
