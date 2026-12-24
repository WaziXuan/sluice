//! stdio transport: read newline-delimited JSON-RPC from stdin, write responses to stdout.

use std::io::Write;

use serde_json::Value;

use crate::cli;
use crate::lang::say;
use crate::mcp::protocol::{PARSE_ERROR, rpc_error};
use crate::mcp::server::Server;

/// Reads newline-delimited messages from stdin and writes replies to stdout.
pub async fn serve_stdio() -> i32 {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<String>>(16);
    let reader = std::thread::Builder::new()
        .name("mcp-stdin".into())
        .spawn(move || read_messages(tx));
    if reader.is_err() {
        eprintln!(
            "{}",
            say!("无法启动 MCP 输入线程", "Cannot start reading MCP input")
        );
        return cli::EXIT_FAILURE;
    }
    let mut server = Server::new();
    let mut stdout = std::io::stdout().lock();
    while let Some(message) = rx.recv().await {
        let Some(line) = message else {
            // Oversized message: answer with a parse error and keep going.
            let response = rpc_error(
                Value::Null,
                PARSE_ERROR,
                "Parse error: message exceeds the size limit",
            );
            if write_response(&mut stdout, &response).is_err() {
                return cli::EXIT_FAILURE;
            }
            continue;
        };
        if line.trim().is_empty() {
            continue;
        }
        let Some(response) = server.handle_line(&line).await else {
            continue;
        };
        if write_response(&mut stdout, &response).is_err() {
            return cli::EXIT_FAILURE;
        }
    }
    cli::EXIT_OK
}

fn write_response(stdout: &mut impl Write, response: &Value) -> std::io::Result<()> {
    let text = serde_json::to_string(response).map_err(|e| std::io::Error::other(e.to_string()))?;
    stdout.write_all(text.as_bytes())?;
    stdout.write_all(b"\n")?;
    stdout.flush()
}

/// Lines longer than this are rejected without being buffered.
const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// Sends each complete line as `Some(line)`, an oversized line as `None`.
fn read_messages(tx: tokio::sync::mpsc::Sender<Option<String>>) {
    use std::io::BufRead;
    let stdin = std::io::stdin();
    let mut lock = stdin.lock();
    let mut pending: Vec<u8> = Vec::new();
    let mut over_limit = false;
    while let Ok(chunk) = lock.fill_buf() {
        if chunk.is_empty() {
            if !over_limit && !pending.is_empty() {
                let line = String::from_utf8_lossy(&pending).into_owned();
                let _ = tx.blocking_send(Some(line));
            }
            break;
        }
        let newline = chunk.iter().position(|&b| b == b'\n');
        let take = newline.map_or(chunk.len(), |i| i + 1);
        if !over_limit {
            if pending.len() + take > MAX_MESSAGE_BYTES {
                pending.clear();
                over_limit = true;
            } else {
                pending.extend_from_slice(&chunk[..take]);
            }
        }
        lock.consume(take);
        if newline.is_some() {
            if over_limit {
                if tx.blocking_send(None).is_err() {
                    return;
                }
            } else {
                while matches!(pending.last(), Some(b'\n' | b'\r')) {
                    pending.pop();
                }
                let line = String::from_utf8_lossy(&pending).into_owned();
                if tx.blocking_send(Some(line)).is_err() {
                    return;
                }
            }
            pending.clear();
            over_limit = false;
        }
    }
}
