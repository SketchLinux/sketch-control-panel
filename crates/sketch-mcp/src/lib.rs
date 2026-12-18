//! Stdio MCP server and coding-agent installer for `sketch-control-panel`.

pub mod install;
pub mod server;
pub mod tools;

use std::path::Path;

use rmcp::ServiceExt;
use sketch_core::ClientHarness;

pub use install::{Clients, InstallOptions, InstallReport, default_command, install};
pub use server::NcuMcp;
pub use sketch_core::SERVER_NAME;

/// Serves the `sketch-control-panel` MCP tools over standard input and output.
pub async fn serve_stdio(socket: Option<&Path>) -> anyhow::Result<()> {
    serve_stdio_for_harness(socket, ClientHarness::Generic).await
}

/// Serves the `sketch-control-panel` MCP tools specialized for `harness`.
pub async fn serve_stdio_for_harness(
    socket: Option<&Path>,
    harness: ClientHarness,
) -> anyhow::Result<()> {
    let running = NcuMcp::local_for_harness(socket, harness)
        .serve(rmcp::transport::stdio())
        .await?;
    running.waiting().await?;
    Ok(())
}
