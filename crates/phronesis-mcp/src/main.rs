//! `phr-mcp` CLI entry point. The command line lives in [`cli`].

mod cli;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    cli::run().await
}
