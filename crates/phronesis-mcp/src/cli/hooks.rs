//! Server and context-hook entry points.

use phronesis_mcp::server;
use rmcp::{ServiceExt, transport::stdio};

/// Run the MCP stdio server.
pub(super) async fn handle_serve() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive(tracing::Level::INFO.into()),
        )
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    let server = server::EpistemeMcp::new();
    // Hydrate from .phronesis/rules.json (silent no-op when missing).
    // Combined with the autosave-on-mutation behavior, this means the
    // session's view stays in sync with what the hook enforces.
    server.autoload().await;
    let service = server.serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}

/// Emit the SessionStart context payload.
pub(super) async fn handle_session_context() -> anyhow::Result<()> {
    let root = phronesis_mcp::security::project_root();
    // Ungoverned: nothing to inject, and stamping the session id would create
    // a stray `<cwd>/.phronesis/journey/` (see `security::is_governed`).
    if !phronesis_mcp::security::is_governed(&root) {
        return Ok(());
    }
    let out = phronesis_mcp::context::run_session_context_configured(
        &root,
        phronesis_mcp::context::DEFAULT_MAX_BYTES,
    )
    .await;
    if !out.is_empty() {
        println!("{}", out);
    }
    Ok(())
}

/// Emit the per-prompt context payload.
pub(super) async fn handle_interaction_context(last: usize) -> anyhow::Result<()> {
    let root = phronesis_mcp::security::project_root();
    if !phronesis_mcp::security::is_governed(&root) {
        return Ok(());
    }
    let out = phronesis_mcp::context::run_interaction_context_configured(
        &root,
        last,
        phronesis_mcp::context::DEFAULT_MAX_BYTES,
    )
    .await;
    if !out.is_empty() {
        println!("{}", out);
    }
    Ok(())
}
