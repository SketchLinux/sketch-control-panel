//! Stdio MCP server and coding-agent installer for `sketch-control-panel`.

pub mod install;
pub mod server;
pub mod tools;

use std::path::Path;

use rmcp::ServiceExt;

pub use install::{Clients, InstallOptions, InstallReport, default_command, install};
pub use server::NcuMcp;
pub use sketch_core::SERVER_NAME;

/// Serves the `sketch-control-panel` MCP tools over standard input and output.
pub async fn serve_stdio(socket: Option<&Path>) -> anyhow::Result<()> {
    let running = NcuMcp::local(socket)
        .serve(rmcp::transport::stdio())
        .await?;
    running.waiting().await?;
    Ok(())
}
