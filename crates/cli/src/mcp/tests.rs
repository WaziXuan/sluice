use crate::mcp::Server;
use crate::mcp::protocol::*;
use serde_json::{Value, json};

fn init_request(id: u64) -> String {
    json!({
            "jsonrpc": "2.0", "id": id, "method": "initialize",
            "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}
        })
        .to_string()
}

const INITIALIZED: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;

async fn ready_server() -> Server {
    let mut server = Server::new();
    let response = server.handle_line(&init_request(1)).await.unwrap();
    assert_eq!(response["result"]["protocolVersion"], "2025-11-25");
    assert!(server.handle_line(INITIALIZED).await.is_none());
    server
}

#[tokio::test]
async fn initialize_echoes_supported_version_and_capabilities() {
    let mut server = Server::new();
    let response = server.handle_line(&init_request(1)).await.unwrap();
    assert_eq!(response["jsonrpc"], "2.0");
    assert_eq!(response["id"], 1);
    assert_eq!(response["result"]["protocolVersion"], "2025-11-25");
    assert!(response["result"]["capabilities"]["tools"].is_object());
    assert_eq!(response["result"]["serverInfo"]["name"], "sluice");
    assert_eq!(
        response["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );

    let other = server
        .handle_line(
            &json!({
                "jsonrpc": "2.0", "id": "a", "method": "initialize",
                "params": {"protocolVersion": "2024-11-05", "capabilities": {}}
            })
            .to_string(),
        )
        .await
        .unwrap();
    assert_eq!(other["id"], "a");
    assert_eq!(other["result"]["protocolVersion"], "2024-11-05");

    let unknown = server
        .handle_line(
            &json!({
                "jsonrpc": "2.0", "id": 2, "method": "initialize",
                "params": {"protocolVersion": "1999-01-01", "capabilities": {}}
            })
            .to_string(),
        )
        .await
        .unwrap();
    assert_eq!(
        unknown["result"]["protocolVersion"],
        LATEST_PROTOCOL_VERSION
    );

    let bad = server
        .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"initialize"}"#)
        .await
        .unwrap();
    assert_eq!(bad["error"]["code"], INVALID_PARAMS);
}

#[tokio::test]
async fn initialized_notification_produces_no_output_and_unlocks_tools() {
    let mut server = Server::new();
    assert!(server.handle_line(INITIALIZED).await.is_none());
    server.handle_line(&init_request(1)).await.unwrap();
    // A new initialize resets readiness: the spec wants another initialized.
    let blocked = server
        .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
        .await
        .unwrap();
    assert_eq!(blocked["error"]["code"], NOT_INITIALIZED);
    server.handle_line(INITIALIZED).await;
    let listed = server
        .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#)
        .await
        .unwrap();
    let tools = listed["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "add_download",
            "list_downloads",
            "get_download",
            "wait_download",
            "probe_link",
            "pause_download",
            "resume_download",
            "pause_all_downloads",
            "resume_all_downloads",
            "tune_download",
            "set_speed_limit",
            "replace_link",
            "remove_download"
        ]
    );
    for tool in tools {
        assert!(tool["description"].is_string());
        assert_eq!(tool["inputSchema"]["type"], "object");
    }
}

#[tokio::test]
async fn requests_before_initialize_are_rejected_and_ping_works() {
    let mut server = Server::new();
    let listed = server
        .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
        .await
        .unwrap();
    assert_eq!(listed["error"]["code"], NOT_INITIALIZED);
    let called = server
        .handle_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_downloads"}}"#,
        )
        .await
        .unwrap();
    assert_eq!(called["error"]["code"], NOT_INITIALIZED);
    let ping = server
        .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#)
        .await
        .unwrap();
    assert_eq!(ping["result"], json!({}));
}

#[tokio::test]
async fn protocol_errors_have_jsonrpc_codes() {
    let mut server = ready_server().await;
    let parse = server.handle_line("{not json").await.unwrap();
    assert_eq!(parse["error"]["code"], PARSE_ERROR);
    assert_eq!(parse["id"], Value::Null);

    let invalid = server
        .handle_line(r#"{"jsonrpc":"1.0","id":3,"method":"ping"}"#)
        .await
        .unwrap();
    assert_eq!(invalid["error"]["code"], INVALID_REQUEST);
    assert_eq!(invalid["id"], 3);

    let array = server.handle_line("[1,2]").await.unwrap();
    assert_eq!(array["error"]["code"], INVALID_REQUEST);

    let missing = server
        .handle_line(r#"{"jsonrpc":"2.0","id":4,"method":"nope"}"#)
        .await
        .unwrap();
    assert_eq!(missing["error"]["code"], METHOD_NOT_FOUND);

    let unknown_tool = server
            .handle_line(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"quit","arguments":{}}}"#)
            .await
            .unwrap();
    assert_eq!(unknown_tool["error"]["code"], INVALID_PARAMS);

    let bad_url = server
            .handle_line(r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"add_download","arguments":{"url":"gopher://x/y"}}}"#)
            .await
            .unwrap();
    assert_eq!(bad_url["result"]["isError"], true);
    let text = bad_url["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("http"), "{text}");

    let bad_connections = server
            .handle_line(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"add_download","arguments":{"url":"https://a.test/x","connections":99}}}"#)
            .await
            .unwrap();
    assert_eq!(bad_connections["result"]["isError"], true);

    let bad_id = server
            .handle_line(r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"get_download","arguments":{"id":"abc"}}}"#)
            .await
            .unwrap();
    assert_eq!(bad_id["result"]["isError"], true);

    let bad_delete = server
            .handle_line(r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"remove_download","arguments":{"id":1,"delete_file":"yes"}}}"#)
            .await
            .unwrap();
    assert_eq!(bad_delete["result"]["isError"], true);
}

#[tokio::test]
async fn tool_calls_report_errors_when_no_daemon_is_running() {
    // Point directly at a pipe that does not exist and never autostart a real daemon.
    let mut server = Server::new_with_pipe(format!(
        "\\\\.\\pipe\\sluice-mcp-unit-missing-{}",
        std::process::id()
    ));
    server.handle_line(&init_request(1)).await.unwrap();
    server
        .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .await;
    let response = server
            .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_downloads","arguments":{}}}"#)
            .await
            .unwrap();
    assert_eq!(response["result"]["isError"], true);
    assert!(response["result"]["content"][0]["text"].is_string());
}

#[test]
fn tools_schema_remove_defaults_to_keeping_the_file() {
    let list = tools();
    let remove = list
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "remove_download")
        .unwrap();
    assert_eq!(
        remove["inputSchema"]["properties"]["delete_file"]["default"],
        false
    );
    assert_eq!(remove["inputSchema"]["required"], json!(["id"]));
}

#[test]
fn notification_with_unknown_name_is_ignored() {
    let mut server = Server::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let out = runtime
        .block_on(server.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#));
    assert!(out.is_none());
}
