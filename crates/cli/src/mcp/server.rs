//! MCP request handling: lifecycle, tools/list, tools/call.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sluice_core::protocol::{Command, Reply};
use sluice_core::{
    Error, ErrorKind, NewTask, RequestSpec, Settings, Sound, TaskId, TaskState, TaskView,
};
use sluice_ipc::Client;

use crate::bulk::{self, Outcome};
use crate::cli::{self, is_download_url};
use crate::lang::{pick, say};
use crate::mcp::folder;
use crate::mcp::protocol::{
    DEFAULT_WAIT_SECS, INVALID_PARAMS, INVALID_REQUEST, Incoming, LATEST_PROTOCOL_VERSION,
    MAX_WAIT_SECS, METHOD_NOT_FOUND, NOT_INITIALIZED, SUPPORTED_PROTOCOL_VERSIONS, parse_incoming,
    rpc_error, rpc_result, tool_error, tool_text, tools,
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
            None => Err(Error::new(
                ErrorKind::Internal,
                pick("无法连接后台", "Cannot reach Sluice"),
            )),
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
                "instructions": "Manage Sluice downloads. After add_download, call wait_download until the state is done, failed or paused, instead of asking again and again with get_download. When a link has expired, replace_link goes on with a new one. tune_download changes the speed limit or the connections of a running task, set_speed_limit the limit of all together. remove_download only deletes the file when delete_file is true."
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
        let tools = tools();
        let known = tools.as_array().into_iter().flatten();
        let Some(tool) = known.into_iter().find(|tool| tool["name"] == name) else {
            return rpc_error(id.clone(), INVALID_PARAMS, format!("Unknown tool: {name}"));
        };
        let Some(given) = arguments.as_object() else {
            return rpc_result(
                id.clone(),
                tool_error(pick(
                    "无法执行工具：arguments 必须是对象",
                    "Cannot run the tool: arguments must be an object",
                )),
            );
        };
        // A misspelled argument that is only ignored would do something else than asked.
        let allowed = tool["inputSchema"]["properties"].as_object();
        let allowed: Vec<&str> = allowed.into_iter().flatten().map(|(k, _)| &**k).collect();
        if let Some(wrong) = given.keys().find(|key| !allowed.contains(&key.as_str())) {
            let message = if allowed.is_empty() {
                say!(
                    "无法执行工具：不认识参数 {wrong}，这个工具没有参数",
                    "Cannot run the tool: unknown argument {wrong}; this tool takes none"
                )
            } else {
                let allowed = allowed.join(", ");
                say!(
                    "无法执行工具：不认识参数 {wrong}，可用的参数：{allowed}",
                    "Cannot run the tool: unknown argument {wrong}; it takes {allowed}"
                )
            };
            return rpc_result(id.clone(), tool_error(message));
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
                let url = string_arg(arguments, "url")?.ok_or(pick(
                    "无法添加下载：缺少参数 url",
                    "Cannot add the download: the argument url is missing",
                ))?;
                if !is_download_url(url) {
                    return Err(say!(
                        "无法添加下载：下载地址必须是 http、https 或 ftp 的完整地址",
                        "Cannot add the download: url must be a full http, https or ftp address"
                    ));
                }
                let mut request = RequestSpec::new(url);
                let link = string_arg(arguments, "audio_url")?;
                let only = match arguments.get("audio_only") {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(flag)) => *flag,
                    Some(_) => {
                        return Err(say!(
                            "无法添加下载：audio_only 必须是 true 或 false",
                            "Cannot add the download: audio_only must be true or false"
                        ));
                    }
                };
                request.sound = match link {
                    Some(_) if only => {
                        return Err(say!(
                            "无法添加下载：audio_url 和 audio_only 只能用一个",
                            "Cannot add the download: use only one of audio_url and audio_only"
                        ));
                    }
                    Some(link) if !is_download_url(link) => {
                        return Err(say!(
                            "无法添加下载：audio_url 必须是 http、https 或 ftp 的完整地址",
                            "Cannot add the download: audio_url must be a full http, https or ftp address"
                        ));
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
                    Some(_) => {
                        return Err(say!(
                            "无法添加下载：paused 必须是 true 或 false",
                            "Cannot add the download: paused must be true or false"
                        ));
                    }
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
            "list_downloads" => to_json(&self.tasks().await?),
            "get_download" => {
                let id = task_id_arg(arguments, "id")?;
                let task = self.expect_task(Command::Get { id }).await?;
                to_json(&task)
            }
            "wait_download" => {
                let id = task_id_arg(arguments, "id")?;
                let secs = match arguments.get("timeout_secs") {
                    None | Some(Value::Null) => DEFAULT_WAIT_SECS,
                    Some(value) => value
                        .as_u64()
                        .filter(|secs| (1..=MAX_WAIT_SECS).contains(secs))
                        .ok_or_else(|| {
                            say!("无法执行工具：timeout_secs 必须是 1 到 {MAX_WAIT_SECS} 的整数", "Cannot run the tool: timeout_secs must be a whole number from 1 to {MAX_WAIT_SECS}")
                        })?,
                };
                let deadline = Instant::now() + Duration::from_secs(secs);
                loop {
                    let task = self.expect_task(Command::Get { id }).await?;
                    let ended = task.state.is_finished() || task.state == TaskState::Paused;
                    if ended || Instant::now() >= deadline {
                        return to_json(&task);
                    }
                    tokio::time::sleep(cli::WAIT_POLL).await;
                }
            }
            "probe_link" => {
                let request = RequestSpec::new(link_arg(arguments)?);
                match self.request(Command::Probe { request }).await {
                    Ok(Reply::Probe { info }) => to_json(&info),
                    Ok(other) => Err(output::unexpected_reply(&other).message),
                    Err(error) => Err(output::user_message(&error)),
                }
            }
            "replace_link" => {
                let id = task_id_arg(arguments, "id")?;
                let request = RequestSpec::new(link_arg(arguments)?);
                let task = self.expect_task(Command::Relink { id, request }).await?;
                to_json(&task)
            }
            "pause_all_downloads" => self.change_all(bulk::to_pause).await,
            "resume_all_downloads" => self.change_all(bulk::to_resume).await,
            "set_speed_limit" => {
                let limit = speed_arg(arguments)?.ok_or(pick(
                    "无法设置限速：缺少参数 speed_limit",
                    "Cannot set the speed limit: the argument speed_limit is missing",
                ))?;
                let mut settings = self.settings().await?;
                settings.speed_limit = limit;
                match self
                    .request(Command::SetSettings {
                        settings,
                        only: Some(vec!["speed_limit".into()]),
                    })
                    .await
                {
                    Ok(Reply::Ok) => to_json(&json!({"speed_limit": limit})),
                    Ok(other) => Err(output::unexpected_reply(&other).message),
                    Err(error) => Err(output::user_message(&error)),
                }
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
                if speed_limit.is_none() && connections.is_none() {
                    return Err(say!(
                        "无法调整任务：需要参数 speed_limit 或 connections",
                        "Cannot change the task: speed_limit or connections is needed"
                    ));
                }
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
                    Some(_) => {
                        return Err(say!(
                            "无法移除任务：delete_file 必须是 true 或 false",
                            "Cannot remove the task: delete_file must be true or false"
                        ));
                    }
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
            other => Err(say!("未知工具：{other}", "Unknown tool: {other}")),
        }
    }

    async fn tasks(&mut self) -> Result<Vec<TaskView>, String> {
        match self.request(Command::List).await {
            Ok(Reply::Tasks { tasks }) => {
                Ok(tasks.into_iter().map(output::sanitize_task).collect())
            }
            Ok(other) => Err(output::unexpected_reply(&other).message),
            Err(error) => Err(output::user_message(&error)),
        }
    }

    async fn change_all(
        &mut self,
        pick: fn(&[TaskView]) -> Vec<(TaskId, Command)>,
    ) -> Result<String, String> {
        let mut outcome = Outcome::default();
        for (id, command) in pick(&self.tasks().await?) {
            match self.request(command).await {
                // Without the service the rest would fail in the same way.
                Err(error) if error.kind == ErrorKind::Io => {
                    return Err(output::user_message(&error));
                }
                reply => outcome.note(id, matches!(reply, Ok(Reply::Task { .. }))),
            }
        }
        to_json(&outcome)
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
    serde_json::to_string(value)
        .map_err(|_| say!("无法输出结果：序列化失败", "Cannot print the result"))
}

fn string_arg<'a>(arguments: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(say!(
            "无法执行工具：{key} 必须是字符串",
            "Cannot run the tool: {key} must be text"
        )),
    }
}

fn link_arg(arguments: &Value) -> Result<&str, String> {
    match string_arg(arguments, "url")? {
        Some(url) if is_download_url(url) => Ok(url),
        Some(_) => Err(say!(
            "无法执行工具：url 必须是 http、https 或 ftp 的完整地址",
            "Cannot run the tool: url must be a full http, https or ftp address"
        )),
        None => Err(say!(
            "无法执行工具：缺少参数 url",
            "Cannot run the tool: the argument url is missing"
        )),
    }
}

fn task_id_arg(arguments: &Value, key: &str) -> Result<TaskId, String> {
    match arguments.get(key) {
        Some(Value::Number(n)) => n.as_u64().filter(|v| *v >= 1).map(TaskId).ok_or_else(|| {
            say!(
                "无法执行工具：{key} 必须是正整数",
                "Cannot run the tool: {key} must be a positive whole number"
            )
        }),
        Some(Value::String(text)) => cli::parse_id_text(text).map(TaskId).map_err(|_| {
            say!(
                "无法执行工具：{key} 必须是正整数",
                "Cannot run the tool: {key} must be a positive whole number"
            )
        }),
        _ => Err(say!(
            "无法执行工具：缺少参数 {key}",
            "Cannot run the tool: the argument {key} is missing"
        )),
    }
}

/// `speed_limit` in bytes per second, as a number or as text such as `500k` or `off`.
fn speed_arg(arguments: &Value) -> Result<Option<u64>, String> {
    match arguments.get("speed_limit") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => cli::parse_limit(text).map(Some),
        Some(value) => value.as_u64().map(Some).ok_or_else(|| {
            say!(
                "无法执行工具：speed_limit 必须是字节每秒或 500k 这样的写法",
                "Cannot run the tool: speed_limit must be bytes per second or text such as 500k"
            )
        }),
    }
}

fn connections_arg(value: &Value) -> Result<u8, String> {
    let number = value.as_u64().ok_or_else(|| {
        say!(
            "无法执行工具：connections 必须是 1 到 32 的整数",
            "Cannot run the tool: connections must be a whole number from 1 to 32"
        )
    })?;
    if !(1..=32).contains(&number) {
        return Err(say!(
            "无法执行工具：connections 必须在 1 到 32 之间",
            "Cannot run the tool: connections must be from 1 to 32"
        ));
    }
    Ok(number as u8)
}
