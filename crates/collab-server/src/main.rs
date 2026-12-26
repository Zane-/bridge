//! Collab single static binary entrypoint (`collab`).

#![forbid(unsafe_code)]

use std::io;

use anyhow::Result;
use clap::Parser;
use collab_server::cli::{Cli, run};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    // Always log to stderr so stdout remains clean for `mcp-stdio` JSON-RPC and CLI output.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(
            "collab=info,collab_server=info,collab_mcp=info,collab_bridges=info,tower_http=info",
        )
    });
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .init();

    let cli = Cli::parse();
    run(cli).await
}
