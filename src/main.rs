//! `gozcu` giriş noktası.

use anyhow::Result;
use clap::Parser;
use tracing_subscriber::EnvFilter;

use gozcu::cli::{Cli, calistir_cli};

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("gozcu=info,warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    calistir_cli(cli).await
}
