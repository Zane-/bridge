//! Bridge single static binary entrypoint (`bridge`).

#![forbid(unsafe_code)]

use std::io;
use std::process::ExitCode;

use bridge_server::cli::{Cli, run};
use clap::Parser;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    // Always log to stderr so stdout remains clean for `mcp-stdio` JSON-RPC and CLI output.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(
            "bridge=info,bridge_server=info,bridge_mcp=info,bridge_connectors=info,tower_http=info",
        )
    });
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .init();

    let cli = Cli::parse();
    match run(cli).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("Error: {err:?}");
            ExitCode::FAILURE
        }
    }
}
