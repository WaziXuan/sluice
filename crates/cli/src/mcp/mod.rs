//! `sluicectl mcp`: a minimal MCP server over stdio (JSON-RPC 2.0, one message per line).
//! stdout carries protocol messages only; diagnostics go to stderr.

mod folder;
mod protocol;
mod server;
mod stdio;

#[cfg(test)]
mod tests;

pub use protocol::{
    LATEST_PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS, rpc_error, rpc_result, tool_error,
    tool_text, tools,
};
pub use server::Server;
pub use stdio::serve_stdio;
