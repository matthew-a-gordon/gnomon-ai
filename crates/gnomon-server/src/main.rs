//! The `gnomon` command.
//!
//! ```text
//! gnomon serve [--config <file>] [--no-api] [--no-mcp] [--no-worker]
//! gnomon mcp [--config <file>]
//! gnomon token mint-worker [--config <file>] --tenant <uuid> --scope <scope>
//!     [--issuer <iss>] [--expires-in <seconds>]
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
//!
//! `token mint-worker` prints a worker token on standard output and nothing
//! else (ADR-0018). It signs with the worker issuer's private key, PEM in
//! `GNOMON_WORKER_SIGNING_KEY`, which the server itself never reads.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use clap::{Parser, Subcommand};
use gnomon::auth::{
    DEFAULT_WORKER_TOKEN_SECONDS, IssuerConfig, WorkerSigningKey, mint_worker_token,
};
use gnomon::config::{
    Config, DATABASE_URL_VARIABLE, MCP_TOKEN_VARIABLE, WORKER_SIGNING_KEY_VARIABLE, process_env,
};
use gnomon::{Scope, TenantId};
use gnomon_server::{App, Components, StartError, serve, serve_stdio};

/// What `gnomon --version` prints after the name: the release, and the
/// range of `gnomon.schema_version` it runs against (#69), so an operator
/// can check a database's migrations before deploying it.
static VERSION: LazyLock<String> = LazyLock::new(|| {
    let range = &gnomon::migrations::ACCEPTED_SCHEMA_VERSIONS;
    format!(
        "{} (gnomon.schema_version {} to {})",
        gnomon::VERSION,
        range.start(),
        range.end()
    )
});

#[derive(Parser)]
#[command(
    name = "gnomon",
    version = VERSION.as_str(),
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
    /// Makes tokens.
    #[command(subcommand)]
    Token(TokenCommand),
}

#[derive(Subcommand)]
enum TokenCommand {
    /// Prints a worker token for a Tenant and a Scope, for the queue routes.
    /// The worker issuer's private key, as PEM, is read from
    /// GNOMON_WORKER_SIGNING_KEY.
    MintWorker(MintWorkerArgs),
}

#[derive(clap::Args)]
struct MintWorkerArgs {
    /// The configuration file, in TOML, with the worker issuer's entry.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// The Tenant the token is for, a UUID.
    #[arg(long, value_name = "UUID")]
    tenant: uuid::Uuid,
    /// The Scope the token's worker works in.
    #[arg(long, value_name = "SCOPE")]
    scope: String,
    /// The `iss` of the worker issuer, when the configuration has more than
    /// one.
    #[arg(long, value_name = "ISS")]
    issuer: Option<String>,
    /// How long the token is valid, in seconds, at most 3600.
    #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_WORKER_TOKEN_SECONDS)]
    expires_in: u64,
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
    let result: Result<(), Box<dyn Error>> = match cli.command {
        Command::Serve(args) => runtime.block_on(run_serve(args)).map_err(Into::into),
        Command::Mcp(args) => runtime.block_on(run_mcp(args)).map_err(Into::into),
        Command::Token(TokenCommand::MintWorker(args)) => mint_worker(args),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("gnomon: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The file at `path` with the overlay laid over it, or the overlay alone.
fn load_config(path: Option<&Path>) -> Result<Config, gnomon::config::ConfigError> {
    match path {
        Some(path) => Config::from_file(path),
        None => Config::from_value(serde_json::json!({}), process_env()?),
    }
}

/// Prints a worker token. The error names no part of the key.
fn mint_worker(args: MintWorkerArgs) -> Result<(), Box<dyn Error>> {
    let config = load_config(args.config.as_deref())?;
    let issuer = worker_issuer(&config.issuers, args.issuer.as_deref())?;
    let pem = std::env::var(WORKER_SIGNING_KEY_VARIABLE).map_err(|_| {
        format!("set {WORKER_SIGNING_KEY_VARIABLE} to the worker issuer's private key, as PEM")
    })?;
    let key = WorkerSigningKey::from_pem(&pem)?;
    let token = mint_worker_token(
        issuer,
        &key,
        TenantId(args.tenant),
        &Scope::new(args.scope),
        Duration::from_secs(args.expires_in),
    )?;
    println!("{token}");
    Ok(())
}

/// The worker issuer of the configuration: the one whose `iss` is `named`,
/// or the only one.
fn worker_issuer<'a>(
    issuers: &'a [IssuerConfig],
    named: Option<&str>,
) -> Result<&'a IssuerConfig, String> {
    let mut workers = issuers.iter().filter(|i| i.worker);
    match named {
        Some(iss) => workers
            .find(|i| i.iss == iss)
            .ok_or_else(|| "the configuration has no worker issuer with that `iss`".to_owned()),
        None => match (workers.next(), workers.next()) {
            (Some(only), None) => Ok(only),
            (None, _) => Err(
                "the configuration has no worker issuer: add an [[issuers]] entry with \
                 `worker = true`"
                    .to_owned(),
            ),
            (Some(_), Some(_)) => Err(
                "the configuration has more than one worker issuer: name one with --issuer"
                    .to_owned(),
            ),
        },
    }
}

/// The configuration in `file`, or in the environment alone, and the state
/// it describes.
async fn load(file: Option<&Path>) -> Result<(Config, Arc<App>), StartError> {
    let config = load_config(file)?;
    let url = std::env::var(DATABASE_URL_VARIABLE).map_err(|_| StartError::NoDatabase)?;
    let app = Arc::new(App::from_config(&config, &url, |name| std::env::var(name).ok()).await?);
    Ok((config, app))
}

/// `gnomon mcp`: the token comes from the environment, as the MCP
/// specification has a stdio server take its credentials.
async fn run_mcp(args: McpArgs) -> Result<(), StartError> {
    let token = std::env::var(MCP_TOKEN_VARIABLE).map_err(|_| StartError::NoToken)?;
    let (_, app) = load(args.config.as_deref()).await?;
    serve_stdio(app, token).await
}

async fn run_serve(args: ServeArgs) -> Result<(), StartError> {
    let (config, app) = load(args.config.as_deref()).await?;
    app.check().await?;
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
