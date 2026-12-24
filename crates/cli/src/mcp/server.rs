//! MCP request handling: lifecycle, tools/list, tools/call.

use serde_json::{Value, json};
use sluice_core::protocol::{Command, Reply};
use sluice_core::{Error, ErrorKind, NewTask, RequestSpec, Settings, Sound, TaskId, TaskView};
use sluice_ipc::Client;

use crate::cli::{self, is_download_url};
use crate::mcp::folder;
use crate::mcp::protocol::{
    INVALID_PARAMS, INVALID_REQUEST, Incoming, LATEST_PROTOCOL_VERSION, METHOD_NOT_FOUND,
    NOT_INITIALIZED, SUPPORTED_PROTOCOL_VERSIONS, parse_incoming, rpc_error, rpc_result,
    tool_error, tool_text, tools,
};
use crate::{backend, output};

pub struct Server {
    /// Set by a valid `initialize`; cleared by another `initialize`.
    initialized: bool,
    /// Set by `notifications/initialized` after `initialized`; cleared by `initialize`.
    ready: bool,
    client: Option<Client>,
    /// Test-only pipe override: connects directly without autostarting a daemon.
    #[cfg(test)]
    test_pipe: Option<String>,
}

impl Default for Server {
    fn default() -> Self {
        Self::new()
    }
}

impl Server {
    pub fn new() -> Self {
        Self {
            initialized: false,
            ready: false,
            client: None,
            #[cfg(test)]
            test_pipe: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_pipe(pipe: String) -> Self {
        Self {
            initialized: false,
            ready: false,
            client: None,
            test_pipe: Some(pipe),
        }
    }

    async fn connect(&mut self) -> Result<&Client, Error> {
        if self.client.is_none() {
            #[cfg(test)]
            let client = if let Some(pipe) = &self.test_pipe {
                Client::connect(pipe).await?
            } else {
                backend::connect_with_autostart().await?
            };
            #[cfg(not(test))]
            let client = backend::connect_with_autostart().await?;
            self.client = Some(client);
        }
        match self.client.as_ref() {
            Some(client) => Ok(client),
            None => Err(Error::new(ErrorKind::Internal, "无法连接后台")),
        }
    }

    /// Sends a command. Read-only commands are retried once on a fresh
    /// connection when the old one died; mutating ones are not, so an `Add`
    /// can never be sent twice.
    async fn request(&mut self, command: Command) -> Result<Reply, Error> {
        let retryable = matches!(
            command,
            Command::List | Command::Get { .. } | Command::GetSettings
        );
        let first = self.connect().await?.request(command.clone()).await;
        match first {
            Ok(reply) => Ok(reply),
            Err(error) if retryable && error.kind == ErrorKind::Io => {
                self.client = None;
                let client = self.connect().await?;
                client.request(command).await
            }
            Err(error) => {
                if error.kind == ErrorKind::Io {
                    self.client = None;
                }
                Err(error)
            }
        }
    }

    /// Handles one input line; returns the response, if any.
    pub async fn handle_line(&mut self, line: &str) -> Option<Value> {
        let incoming = match parse_incoming(line) {
            Ok(incoming) => incoming,
            Err(error) => return Some(error),
        };
        if let Some(message) = incoming.invalid {
            return incoming
                .id
                .map(|id| rpc_error(id, INVALID_REQUEST, message));
        }
        let Incoming {
            id, method, params, ..
        } = incoming;
        let method = method?;
        // Notifications never get a response.
        let Some(id) = id else {
            if method == "notifications/initialized" && self.initialized {
                self.ready = true;
            }
            return None;
        };
        Some(self.handle_request(&id, &method, params).await)
    }

    async fn handle_request(&mut self, id: &Value, method: &str, params: Value) -> Value {
        match method {
            "initialize" => self.initialize(id, &params),
            "ping" => rpc_result(id.clone(), json!({})),
            "tools/list" => match self.require_ready(id) {
                Some(error) => error,
                None => rpc_result(id.clone(), json!({"tools": tools()})),
            },
            "tools/call" => match self.require_ready(id) {
                Some(error) => error,
                None => self.call_tool(id, &params).await,
            },
            other => rpc_error(
                id.clone(),
                METHOD_NOT_FOUND,
                format!("Method not found: {other}"),
            ),
        }
    }

    fn require_ready(&self, id: &Value) -> Option<Value> {
        if self.ready {
            None
        } else {
            Some(rpc_error(
                id.clone(),
                NOT_INITIALIZED,
                "Server not initialized: send initialize and notifications/initialized first",
            ))
        }
    }

    fn initialize(&mut self, id: &Value, params: &Value) -> Value {
        if !params.is_object() {
            return rpc_error(
                id.clone(),
                INVALID_PARAMS,
                "Invalid params: expected an initialize request object",
            );
        }
        let requested = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or("");
        let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
            requested
        } else {
            LATEST_PROTOCOL_VERSION
        };
        self.initialized = true;
        self.ready = false;
        rpc_result(
            id.clone(),
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {
                    "name": "sluice",
                    "title": "Sluice",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "instructions": "Manage Sluice downloads: add_download, list_downloads, get_download, pause_download, resume_download, tune_download, remove_download. tune_download changes the speed limit or the connections of a running task. remove_download only deletes the file when delete_file is true."
            }),
        )
    }

    async fn call_tool(&mut self, id: &Value, params: &Value) -> Value {
        let Some(params) = params.as_object() else {
            return rpc_error(
                id.clone(),
                INVALID_PARAMS,
                "Invalid params: expected { name, arguments }",
            );
        };
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return rpc_error(
                id.clone(),
                INVALID_PARAMS,
                "Invalid params: missing tool name",
            );
        };
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let known = [
            "add_download",
            "list_downloads",
            "get_download",
            "pause_download",
            "resume_download",
            "tune_download",
            "remove_download",
        ];
        if !known.contains(&name) {
            return rpc_error(id.clone(), INVALID_PARAMS, format!("Unknown tool: {name}"));
        }
        if !arguments.is_object() {
            return rpc_result(id.clone(), tool_error("无法执行工具：arguments 必须是对象"));
        }
        let result = match self.run_tool(name, &arguments).await {
            Ok(text) => tool_text(text),
            Err(message) => tool_error(message),
        };
        rpc_result(id.clone(), result)
    }

    async fn run_tool(&mut self, name: &str, arguments: &Value) -> Result<String, String> {
        match name {
            "add_download" => {
                let url = string_arg(arguments, "url")?.ok_or("无法添加下载：缺少参数 url")?;
                if !is_download_url(url) {
                    return Err("无法添加下载：下载地址必须是 http、https 或 ftp 的完整地址".into());
                }
                let mut request = RequestSpec::new(url);
                let link = string_arg(arguments, "audio_url")?;
                let only = match arguments.get("audio_only") {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(flag)) => *flag,
                    Some(_) => return Err("无法添加下载：audio_only 必须是 true 或 false".into()),
                };
                request.sound = match link {
                    Some(_) if only => {
                        return Err("无法添加下载：audio_url 和 audio_only 只能用一个".into());
                    }
                    Some(link) if !is_download_url(link) => {
                        return Err(
                            "无法添加下载：audio_url 必须是 http、https 或 ftp 的完整地址".into(),
                        );
                    }
                    Some(link) => Some(Sound::From(Box::new(RequestSpec::new(link)))),
                    None => only.then_some(Sound::Only),
                };
                let dir = match string_arg(arguments, "dir")?.filter(|dir| !dir.is_empty()) {
                    Some(dir) => Some(folder::checked(dir, &self.settings().await?.download_dir)?),
                    None => None,
                };
                let file_name = string_arg(arguments, "name")?.map(str::to_string);
                let connections = match arguments.get("connections") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(connections_arg(value)?),
                };
                let paused = match arguments.get("paused") {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(flag)) => *flag,
                    Some(_) => return Err("无法添加下载：paused 必须是 true 或 false".into()),
                };
                let task = NewTask {
                    request,
                    kind: None,
                    dir,
                    file_name,
                    connections,
                    variant: None,
                    speed_limit: speed_arg(arguments)?,
                    paused,
                };
                let task = self.expect_task(Command::Add { task }).await?;
                to_json(&task)
            }
            "list_downloads" => match self.request(Command::List).await {
                Ok(Reply::Tasks { tasks }) => {
                    let tasks: Vec<TaskView> =
                        tasks.into_iter().map(output::sanitize_task).collect();
                    to_json(&tasks)
                }
                Ok(other) => Err(output::unexpected_reply(&other).message),
                Err(error) => Err(output::user_message(&error)),
            },
            "get_download" => {
                let id = task_id_arg(arguments, "id")?;
                let task = self.expect_task(Command::Get { id }).await?;
                to_json(&task)
            }
            "pause_download" => {
                let id = task_id_arg(arguments, "id")?;
                let task = self.expect_task(Command::Pause { id }).await?;
                to_json(&task)
            }
            "resume_download" => {
                let id = task_id_arg(arguments, "id")?;
                let task = self.expect_task(Command::Resume { id }).await?;
                to_json(&task)
            }
            "tune_download" => {
                let id = task_id_arg(arguments, "id")?;
                let connections = match arguments.get("connections") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(connections_arg(value)?),
                };
                let speed_limit = speed_arg(arguments)?;
                let task = self
                    .expect_task(Command::Tune {
                        id,
                        speed_limit,
                        connections,
                    })
                    .await?;
                to_json(&task)
            }
            "remove_download" => {
                let id = task_id_arg(arguments, "id")?;
                let delete_file = match arguments.get("delete_file") {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(flag)) => *flag,
                    Some(_) => return Err("无法移除任务：delete_file 必须是 true 或 false".into()),
                };
                match self.request(Command::Remove { id, delete_file }).await {
                    Ok(Reply::Ok) => to_json(&json!({
                        "id": id.0,
                        "removed": true,
                        "delete_file": delete_file,
                    })),
                    Ok(other) => Err(output::unexpected_reply(&other).message),
                    Err(error) => Err(output::user_message(&error)),
                }
            }
            other => Err(format!("未知工具：{other}")),
        }
    }

    async fn settings(&mut self) -> Result<Settings, String> {
        match self.request(Command::GetSettings).await {
            Ok(Reply::Settings { settings }) => Ok(settings),
            Ok(other) => Err(output::unexpected_reply(&other).message),
            Err(error) => Err(output::user_message(&error)),
        }
    }

    async fn expect_task(&mut self, command: Command) -> Result<TaskView, String> {
        match self.request(command).await {
            Ok(Reply::Task { task }) => Ok(output::sanitize_task(*task)),
            Ok(other) => Err(output::unexpected_reply(&other).message),
            Err(error) => Err(output::user_message(&error)),
        }
    }
}

fn to_json<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|_| "无法输出结果：序列化失败".to_string())
}

fn string_arg<'a>(arguments: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(format!("无法执行工具：{key} 必须是字符串")),
    }
}

fn task_id_arg(arguments: &Value, key: &str) -> Result<TaskId, String> {
    match arguments.get(key) {
        Some(Value::Number(n)) => n
            .as_u64()
            .filter(|v| *v >= 1)
            .map(TaskId)
            .ok_or_else(|| format!("无法执行工具：{key} 必须是正整数")),
        Some(Value::String(text)) => cli::parse_id_text(text)
            .map(TaskId)
            .map_err(|_| format!("无法执行工具：{key} 必须是正整数")),
        _ => Err(format!("无法执行工具：缺少参数 {key}")),
    }
}

/// `speed_limit` in bytes per second, as a number or as text such as `500k` or `off`.
fn speed_arg(arguments: &Value) -> Result<Option<u64>, String> {
    match arguments.get("speed_limit") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => cli::parse_limit(text).map(Some),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| "无法执行工具：speed_limit 必须是字节每秒或 500k 这样的写法".into()),
    }
}

fn connections_arg(value: &Value) -> Result<u8, String> {
    let number = value
        .as_u64()
        .ok_or_else(|| "无法执行工具：connections 必须是 1 到 32 的整数".to_string())?;
    if !(1..=32).contains(&number) {
        return Err("无法执行工具：connections 必须在 1 到 32 之间".into());
    }
    Ok(number as u8)
}
