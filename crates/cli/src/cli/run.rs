//! Running parsed `sluicectl` commands against the background daemon.

use std::ffi::OsString;
use std::time::Duration;

use serde::Serialize;
use serde_json::json;
use sluice_core::protocol::{Command, Reply};
use sluice_core::{Error, ErrorKind, NewTask, RequestSpec, TaskId, TaskState, TaskView};
use sluice_ipc::Client;

use crate::bulk::{self, Outcome};
use crate::cli::parse::{AddOptions, Cli, ClientCommand, parse_args};
use crate::lang::{chinese, pick, say};
use crate::{backend, mcp, output};

pub const EXIT_OK: i32 = 0;
pub const EXIT_FAILURE: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_NOT_RUNNING: i32 = 3;
/// `add --wait` ended because the task was paused.
pub const EXIT_PAUSED: i32 = 4;
pub(crate) const WAIT_POLL: Duration = Duration::from_millis(250);

pub async fn run(args: Vec<OsString>) -> i32 {
    let wants_json = args.iter().any(|a| a == "--json");
    let parsed = match parse_args(args) {
        Ok(parsed) => parsed,
        Err(message) => return report_usage_error(wants_json, &message),
    };
    match parsed.cli {
        Cli::Help => {
            print!("{}", usage_text());
            EXIT_OK
        }
        Cli::Version => {
            let version = env!("CARGO_PKG_VERSION");
            if parsed.json {
                finish_json(&json!({"version": version}))
            } else {
                println!("sluicectl {version}");
                EXIT_OK
            }
        }
        Cli::Mcp => mcp::serve_stdio().await,
        Cli::Client(command) => run_client(command, parsed.json).await,
    }
}

fn report_usage_error(json: bool, message: &str) -> i32 {
    let error = Error::new(
        ErrorKind::InvalidInput,
        say!(
            "无法解析参数：{message}",
            "Cannot read the arguments: {message}"
        ),
    );
    if json {
        let _ = print_error_json(&error);
    } else {
        eprintln!("{}", say!("用法错误：{message}", "Wrong usage: {message}"));
        eprintln!(
            "{}",
            say!(
                "用 sluicectl --help 查看用法。",
                "Run sluicectl --help to see how it is used."
            )
        );
    }
    EXIT_USAGE
}

async fn run_client(command: ClientCommand, json: bool) -> i32 {
    // Starting the program only to end it again would be of no use.
    let connected = if command == ClientCommand::Quit {
        backend::connect_direct().await
    } else {
        backend::connect_with_autostart().await
    };
    let client = match connected {
        Ok(client) => client,
        Err(error) => {
            let code = if error.kind == ErrorKind::NotFound {
                EXIT_NOT_RUNNING
            } else {
                EXIT_FAILURE
            };
            return report_error(json, &error, code);
        }
    };
    match command {
        ClientCommand::Add(options) => run_add(&client, options, json).await,
        ClientCommand::List => run_list(&client, json).await,
        ClientCommand::Show(id) => show_task(&client, TaskId(id), json, output::task_detail).await,
        ClientCommand::Pause(id) => {
            run_status_command(
                &client,
                Command::Pause { id: TaskId(id) },
                json,
                pick("已暂停任务", "Paused task"),
            )
            .await
        }
        ClientCommand::Resume(id) => {
            run_status_command(
                &client,
                Command::Resume { id: TaskId(id) },
                json,
                pick("已继续任务", "Resumed task"),
            )
            .await
        }
        ClientCommand::PauseAll => {
            run_all(&client, bulk::to_pause, json, pick("已暂停", "Paused")).await
        }
        ClientCommand::ResumeAll => {
            run_all(&client, bulk::to_resume, json, pick("已继续", "Resumed")).await
        }
        ClientCommand::Probe(url) => run_probe(&client, &url, json).await,
        ClientCommand::Relink { id, url } => {
            let command = Command::Relink {
                id: TaskId(id),
                request: RequestSpec::new(url),
            };
            run_status_command(
                &client,
                command,
                json,
                pick(
                    "已更换链接，继续下载任务",
                    "Replaced the link; going on with task",
                ),
            )
            .await
        }
        ClientCommand::Remove { id, delete_file } => {
            run_remove(&client, id, delete_file, json).await
        }
        ClientCommand::Limit(bytes) => run_limit(&client, bytes, json).await,
        ClientCommand::Tune {
            id,
            speed_limit,
            connections,
        } => {
            let command = Command::Tune {
                id: TaskId(id),
                speed_limit,
                connections,
            };
            run_status_command(&client, command, json, pick("已调整任务", "Changed task")).await
        }
        ClientCommand::SettingsExport(path) => run_settings_export(&client, &path, json).await,
        ClientCommand::SettingsImport(path) => run_settings_import(&client, &path, json).await,
        ClientCommand::ExtensionStatus => run_extension(&client, false, json).await,
        ClientCommand::ExtensionUnpack => run_extension(&client, true, json).await,
        ClientCommand::Quit => run_quit(&client, json).await,
    }
}

async fn show_task(client: &Client, id: TaskId, json: bool, human: fn(&TaskView) -> String) -> i32 {
    match client.request(Command::Get { id }).await {
        Ok(Reply::Task { task }) => {
            let task = output::sanitize_task(*task);
            if json {
                finish_json(&task)
            } else {
                println!("{}", human(&task));
                EXIT_OK
            }
        }
        Ok(other) => report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => report_error(json, &error, EXIT_FAILURE),
    }
}

async fn run_status_command(client: &Client, command: Command, json: bool, verb: &str) -> i32 {
    match client.request(command).await {
        Ok(Reply::Task { task }) => {
            let task = output::sanitize_task(*task);
            if json {
                finish_json(&task)
            } else {
                println!("{verb} #{}", task.id);
                EXIT_OK
            }
        }
        Ok(other) => report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => report_error(json, &error, EXIT_FAILURE),
    }
}

async fn run_all(
    client: &Client,
    pick: fn(&[TaskView]) -> Vec<(TaskId, Command)>,
    json: bool,
    verb: &str,
) -> i32 {
    let tasks = match client.request(Command::List).await {
        Ok(Reply::Tasks { tasks }) => tasks,
        Ok(other) => return report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => return report_error(json, &error, EXIT_FAILURE),
    };
    let mut outcome = Outcome::default();
    for (id, command) in pick(&tasks) {
        match client.request(command).await {
            // Without the service the rest would fail in the same way.
            Err(error) if error.kind == ErrorKind::Io => {
                return report_error(json, &error, EXIT_FAILURE);
            }
            reply => outcome.note(id, matches!(reply, Ok(Reply::Task { .. }))),
        }
    }
    let (changed, failed) = (outcome.changed.len(), outcome.failed.len());
    if json {
        if finish_json(&outcome) != EXIT_OK {
            return EXIT_FAILURE;
        }
    } else {
        println!("{}", say!("{verb} {changed} 个任务", "{verb}: {changed}"));
        if failed > 0 {
            eprintln!(
                "{}",
                say!("{failed} 个任务没有改变", "Not changed: {failed}")
            );
        }
    }
    if failed == 0 { EXIT_OK } else { EXIT_FAILURE }
}

async fn run_probe(client: &Client, url: &str, json: bool) -> i32 {
    let request = RequestSpec::new(url);
    match client.request(Command::Probe { request }).await {
        Ok(Reply::Probe { info }) => {
            if json {
                finish_json(&info)
            } else {
                println!("{}", output::probe_detail(&info));
                EXIT_OK
            }
        }
        Ok(other) => report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => report_error(json, &error, EXIT_FAILURE),
    }
}

async fn run_list(client: &Client, json: bool) -> i32 {
    match client.request(Command::List).await {
        Ok(Reply::Tasks { tasks }) => {
            let tasks: Vec<TaskView> = tasks.into_iter().map(output::sanitize_task).collect();
            if json {
                finish_json(&tasks)
            } else if tasks.is_empty() {
                println!("{}", say!("没有任务", "No tasks"));
                EXIT_OK
            } else {
                for task in &tasks {
                    println!("{}", output::task_line(task));
                }
                EXIT_OK
            }
        }
        Ok(other) => report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => report_error(json, &error, EXIT_FAILURE),
    }
}

async fn run_add(client: &Client, options: AddOptions, json: bool) -> i32 {
    // The service has a working folder of its own, so `.` would mean another place there.
    let dir = match options.dir.as_deref().map(std::path::absolute).transpose() {
        Ok(dir) => dir,
        Err(_) => {
            let message = say!("无法使用这个保存目录", "Cannot use this folder");
            let error = Error::new(ErrorKind::InvalidInput, message);
            return report_error(json, &error, EXIT_USAGE);
        }
    };
    let mut request = RequestSpec::new(options.url.clone());
    request.sound = options.sound.clone();
    let task = NewTask {
        request,
        kind: None,
        dir,
        file_name: options.name.clone(),
        connections: options.connections,
        variant: None,
        speed_limit: options.speed_limit,
        paused: options.paused,
    };
    let mut task = match client.request(Command::Add { task }).await {
        Ok(Reply::Task { task }) => output::sanitize_task(*task),
        Ok(other) => return report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => return report_error(json, &error, EXIT_FAILURE),
    };
    if !options.wait {
        return if json {
            finish_json(&task)
        } else {
            // The name can be unknown until the server has answered.
            let name = Some(&task.file_name).filter(|name| !name.is_empty());
            let (id, name) = (task.id, name.unwrap_or(&task.url));
            println!(
                "{}",
                say!("已添加任务 #{id}：{name}", "Added task #{id}: {name}")
            );
            EXIT_OK
        };
    }
    let id = task.id;
    // A paused task goes on only when somebody resumes it, so there is no end to wait for.
    while !task.state.is_finished() && task.state != TaskState::Paused {
        tokio::time::sleep(WAIT_POLL).await;
        match client.request(Command::Get { id }).await {
            Ok(Reply::Task { task: next }) => task = output::sanitize_task(*next),
            Ok(other) => {
                return report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE);
            }
            Err(error) => return report_error(json, &error, EXIT_FAILURE),
        }
    }
    let code = match task.state {
        TaskState::Done => EXIT_OK,
        TaskState::Paused => EXIT_PAUSED,
        _ => EXIT_FAILURE,
    };
    if json {
        if finish_json(&task) != EXIT_OK {
            return EXIT_FAILURE;
        }
    } else {
        println!("{}", output::task_line(&task));
        match &task.state {
            TaskState::Failed { error } => eprintln!("{}", output::user_message(error)),
            TaskState::Paused => eprintln!(
                "{}",
                say!(
                    "任务已暂停，不再等待。用 sluicectl resume {id} 继续",
                    "The task was paused, so this stopped waiting. Go on with: sluicectl resume {id}"
                )
            ),
            _ => {}
        }
    }
    code
}

async fn run_remove(client: &Client, id: u64, delete_file: bool, json: bool) -> i32 {
    match client
        .request(Command::Remove {
            id: TaskId(id),
            delete_file,
        })
        .await
    {
        Ok(Reply::Ok) => {
            if json {
                finish_json(&json!({"id": id, "removed": true, "delete_file": delete_file}))
            } else {
                if delete_file {
                    println!(
                        "{}",
                        say!(
                            "已移除任务 #{id} 并删除文件",
                            "Removed task #{id} and deleted its file"
                        )
                    );
                } else {
                    println!("{}", say!("已移除任务 #{id}", "Removed task #{id}"));
                }
                EXIT_OK
            }
        }
        Ok(other) => report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => report_error(json, &error, EXIT_FAILURE),
    }
}

async fn run_limit(client: &Client, bytes: u64, json: bool) -> i32 {
    let mut settings = match client.request(Command::GetSettings).await {
        Ok(Reply::Settings { settings }) => settings,
        Ok(other) => return report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => return report_error(json, &error, EXIT_FAILURE),
    };
    settings.speed_limit = bytes;
    match client
        .request(Command::SetSettings {
            settings,
            only: Some(vec!["speed_limit".into()]),
        })
        .await
    {
        Ok(Reply::Ok) => {
            if json {
                finish_json(&json!({"speed_limit": bytes}))
            } else if bytes == 0 {
                println!("{}", say!("已关闭限速", "The speed limit is off"));
                EXIT_OK
            } else {
                let speed = output::format_bytes(bytes);
                println!(
                    "{}",
                    say!("已设置限速 {speed}/s", "The speed limit is {speed}/s")
                );
                EXIT_OK
            }
        }
        Ok(other) => report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => report_error(json, &error, EXIT_FAILURE),
    }
}

async fn run_settings_export(client: &Client, path: &std::path::Path, json: bool) -> i32 {
    let settings = match client.request(Command::GetSettings).await {
        Ok(Reply::Settings { settings }) => settings,
        Ok(other) => return report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => return report_error(json, &error, EXIT_FAILURE),
    };
    let (payload, note) = match sluice_core::portable::export_json(&settings) {
        Ok(exported) => exported,
        Err(error) => return report_error(json, &error, EXIT_FAILURE),
    };
    if let Err(err) = std::fs::write(path, payload.as_bytes()) {
        let error = Error::new(
            ErrorKind::Io,
            say!(
                "无法写入设置文件：{err}",
                "Cannot write the settings file: {err}"
            ),
        );
        return report_error(json, &error, EXIT_FAILURE);
    }
    let shown = path.display().to_string();
    if json {
        finish_json(&json!({
            "path": shown,
            "stripped_proxy_auth": note.stripped_proxy_auth,
        }))
    } else if note.stripped_proxy_auth {
        println!(
            "{}",
            say!(
                "已导出设置到 {shown}（已移除代理账号密码）",
                "Exported settings to {shown} (proxy sign-in removed)"
            )
        );
        EXIT_OK
    } else {
        println!(
            "{}",
            say!("已导出设置到 {shown}", "Exported settings to {shown}")
        );
        EXIT_OK
    }
}

async fn run_settings_import(client: &Client, path: &std::path::Path, json: bool) -> i32 {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) => {
            let error = Error::new(
                ErrorKind::Io,
                say!(
                    "无法读取设置文件：{err}",
                    "Cannot read the settings file: {err}"
                ),
            );
            return report_error(json, &error, EXIT_FAILURE);
        }
    };
    let (settings, note) = match sluice_core::portable::import_json(&raw) {
        Ok(imported) => imported,
        Err(error) => return report_error(json, &error, EXIT_FAILURE),
    };
    match client
        .request(Command::SetSettings {
            settings,
            only: None,
        })
        .await
    {
        Ok(Reply::Ok | Reply::Settings { .. }) => {
            let shown = path.display().to_string();
            if json {
                finish_json(&json!({
                    "path": shown,
                    "reset_missing_dir": note.reset_missing_dir,
                    "clamped_values": note.clamped_values,
                }))
            } else {
                let mut extras = Vec::new();
                if note.reset_missing_dir {
                    extras.push(pick(
                        "原下载盘符不存在，已重置为本机默认目录",
                        "download folder reset to this PC's default",
                    ));
                }
                if note.clamped_values {
                    extras.push(pick("部分数值已按范围调整", "some values were adjusted"));
                }
                if extras.is_empty() {
                    println!(
                        "{}",
                        say!("已从 {shown} 导入设置", "Imported settings from {shown}")
                    );
                } else {
                    let detail = extras.join(pick("；", "; "));
                    println!(
                        "{}",
                        say!(
                            "已从 {shown} 导入设置（{detail}）",
                            "Imported settings from {shown} ({detail})"
                        )
                    );
                }
                EXIT_OK
            }
        }
        Ok(other) => report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => report_error(json, &error, EXIT_FAILURE),
    }
}

async fn run_extension(client: &Client, unpack: bool, json: bool) -> i32 {
    let cmd = if unpack {
        Command::UnpackExtension
    } else {
        Command::Surroundings
    };
    let found = match client.request(cmd).await {
        Ok(Reply::Surroundings { found }) => found,
        Ok(other) => return report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => return report_error(json, &error, EXIT_FAILURE),
    };
    let app_version = env!("CARGO_PKG_VERSION");
    let path = found
        .extension_dir
        .as_ref()
        .map(|p| p.display().to_string());
    if json {
        return finish_json(&json!({
            "unpacked": found.extension_version.is_some(),
            "version": found.extension_version,
            "app_version": app_version,
            "connected": found.extension,
            "path": path,
        }));
    }
    let shown_path = path.as_deref().unwrap_or("-");
    if unpack {
        let ver = found.extension_version.as_deref().unwrap_or(app_version);
        println!(
            "{}",
            say!(
                "已解压浏览器扩展 v{ver}：{shown_path}",
                "Unpacked browser extension v{ver}: {shown_path}"
            )
        );
    } else {
        let conn = if found.extension {
            pick("已连接过", "connected")
        } else {
            pick("尚未连接", "not connected yet")
        };
        match found.extension_version.as_deref() {
            Some(ver) => println!(
                "{}",
                say!(
                    "浏览器扩展 v{ver}（{conn}）：{shown_path}",
                    "Browser extension v{ver} ({conn}): {shown_path}"
                )
            ),
            None => println!(
                "{}",
                say!(
                    "浏览器扩展尚未解压（{conn}），目标目录：{shown_path}",
                    "Browser extension not unpacked ({conn}), target folder: {shown_path}"
                )
            ),
        }
    }
    EXIT_OK
}

async fn run_quit(client: &Client, json: bool) -> i32 {
    match client.request(Command::Quit).await {
        Ok(Reply::Ok) => {
            if json {
                finish_json(&json!({"ok": true}))
            } else {
                println!("{}", say!("已请求后台退出", "Asked Sluice to quit"));
                EXIT_OK
            }
        }
        Ok(other) => report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => report_error(json, &error, EXIT_FAILURE),
    }
}

fn finish_json<T: Serialize>(value: &T) -> i32 {
    match serde_json::to_string(value) {
        Ok(text) => {
            println!("{text}");
            EXIT_OK
        }
        Err(_) => {
            let error = Error::new(
                ErrorKind::Internal,
                pick("无法输出结果：序列化失败", "Cannot print the result"),
            );
            report_error(true, &error, EXIT_FAILURE)
        }
    }
}

fn print_error_json(error: &Error) -> Result<(), serde_json::Error> {
    let line = serde_json::to_string(&json!({"error": error}))?;
    eprintln!("{line}");
    Ok(())
}

fn report_error(json: bool, error: &Error, code: i32) -> i32 {
    if json {
        if print_error_json(error).is_err() {
            eprintln!(
                "{{\"error\":{{\"kind\":\"internal\",\"message\":\"Cannot print the error\"}}}}"
            );
        }
    } else {
        eprintln!("{}", output::user_message(error));
    }
    code
}

pub fn usage_text() -> &'static str {
    if chinese() { USAGE_ZH } else { USAGE_EN }
}

const USAGE_ZH: &str = "sluicectl — Sluice 下载管理器的命令行

用法：
  sluicectl add <地址> [-d 目录] [-n 名字] [-c 连接数] [-l 限速]
                [--audio 音频地址 | --audio-only] [--paused | --wait] [--json]
  sluicectl list [--json]
  sluicectl show <编号> [--json]
  sluicectl pause <编号|all> [--json]
  sluicectl resume <编号|all> [--json]
  sluicectl probe <地址> [--json]
  sluicectl relink <编号> <新地址> [--json]
  sluicectl rm <编号> [--delete-file] [--json]
  sluicectl limit <速度|off> [--json]
  sluicectl tune <编号> [-l 限速] [-c 连接数] [--json]
  sluicectl settings export <文件> [--json]
  sluicectl settings import <文件> [--json]
  sluicectl extension [unpack] [--json]
  sluicectl quit [--json]
  sluicectl mcp

选项：
  -d, --dir <目录>        保存目录
  -n, --name <名字>       保存的文件名
  -c, --connections <数>  连接数（1 到 32）
  -l, --limit <速度>      这个任务自己的限速
  --audio <地址>          把这个链接里的声音合并进视频
  --audio-only            只保留声音
  --paused                只加入列表，先不开始
  --wait                  等任务结束或暂停后再退出
  --delete-file           移除任务时同时删除已下载的文件
  --json                  输出机器可读的 JSON
  -h, --help              显示这份帮助
  -V, --version           显示版本

probe 只查看链接指向的文件，不下载；relink 给暂停或失败的任务换一个新链接。
limit 是所有任务合计的限速；tune 只改一个任务，下载途中也能改。
退出码：0 成功，1 失败，2 参数错误，3 后台没运行，4 --wait 时任务被暂停
速度写法：字节每秒，可带 K、M、G 后缀；off 表示不限速
";

const USAGE_EN: &str = "sluicectl - the command line of the Sluice download manager

Usage:
  sluicectl add <address> [-d folder] [-n name] [-c connections] [-l limit]
                [--audio address | --audio-only] [--paused | --wait] [--json]
  sluicectl list [--json]
  sluicectl show <number> [--json]
  sluicectl pause <number|all> [--json]
  sluicectl resume <number|all> [--json]
  sluicectl probe <address> [--json]
  sluicectl relink <number> <new address> [--json]
  sluicectl rm <number> [--delete-file] [--json]
  sluicectl limit <speed|off> [--json]
  sluicectl tune <number> [-l limit] [-c connections] [--json]
  sluicectl settings export <file> [--json]
  sluicectl settings import <file> [--json]
  sluicectl extension [unpack] [--json]
  sluicectl quit [--json]
  sluicectl mcp

Options:
  -d, --dir <folder>      folder to save in
  -n, --name <name>       file name to save as
  -c, --connections <n>   number of connections (1 to 32)
  -l, --limit <speed>     speed limit for this task alone
  --audio <address>       merge the sound of this link into the video
  --audio-only            keep only the sound
  --paused                add to the list without starting
  --wait                  return when the task has ended or was paused
  --delete-file           also delete the downloaded file
  --json                  print JSON for programs
  -h, --help              show this help
  -V, --version           show the version

probe only looks at the file behind a link; relink gives a paused or failed task a new link.
limit is for all tasks together; tune changes one task, also while it downloads.
Exit codes: 0 done, 1 failed, 2 wrong arguments, 3 Sluice is not running, 4 paused during --wait
Speeds are bytes per second, with K, M or G if you like; off means no limit.
";
