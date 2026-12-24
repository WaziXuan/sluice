//! Running parsed `sluicectl` commands against the background daemon.

use std::ffi::OsString;
use std::time::Duration;

use serde::Serialize;
use serde_json::json;
use sluice_core::protocol::{Command, Reply};
use sluice_core::{Error, ErrorKind, NewTask, RequestSpec, TaskId, TaskState, TaskView};
use sluice_ipc::Client;

use crate::cli::parse::{AddOptions, Cli, ClientCommand, parse_args};
use crate::lang::say;
use crate::{backend, mcp, output};

pub const EXIT_OK: i32 = 0;
pub const EXIT_FAILURE: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_NOT_RUNNING: i32 = 3;
const WAIT_POLL: Duration = Duration::from_millis(250);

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
        Cli::Mcp => mcp::serve_stdio().await,
        Cli::Client(command) => run_client(command, parsed.json).await,
    }
}

fn report_usage_error(json: bool, message: &str) -> i32 {
    let error = Error::new(ErrorKind::InvalidInput, format!("无法解析参数：{message}"));
    if json {
        let _ = print_error_json(&error);
    } else {
        eprintln!("用法错误：{message}");
        eprintln!("用 sluicectl --help 查看用法。");
    }
    EXIT_USAGE
}

async fn run_client(command: ClientCommand, json: bool) -> i32 {
    let client = match backend::connect_with_autostart().await {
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
                "已暂停任务",
            )
            .await
        }
        ClientCommand::Resume(id) => {
            run_status_command(
                &client,
                Command::Resume { id: TaskId(id) },
                json,
                "已继续任务",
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
            run_status_command(&client, command, json, "已调整任务").await
        }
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

async fn run_list(client: &Client, json: bool) -> i32 {
    match client.request(Command::List).await {
        Ok(Reply::Tasks { tasks }) => {
            let tasks: Vec<TaskView> = tasks.into_iter().map(output::sanitize_task).collect();
            if json {
                finish_json(&tasks)
            } else if tasks.is_empty() {
                println!("没有任务");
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
            println!("已添加任务 #{}：{}", task.id, task.file_name);
            EXIT_OK
        };
    }
    let id = task.id;
    while !task.state.is_finished() {
        tokio::time::sleep(WAIT_POLL).await;
        match client.request(Command::Get { id }).await {
            Ok(Reply::Task { task: next }) => task = output::sanitize_task(*next),
            Ok(other) => {
                return report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE);
            }
            Err(error) => return report_error(json, &error, EXIT_FAILURE),
        }
    }
    let code = if matches!(task.state, TaskState::Done) {
        EXIT_OK
    } else {
        EXIT_FAILURE
    };
    if json {
        if finish_json(&task) != EXIT_OK {
            return EXIT_FAILURE;
        }
    } else {
        println!("{}", output::task_line(&task));
        if let TaskState::Failed { error } = &task.state {
            eprintln!("{}", output::user_message(error));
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
                    println!("已移除任务 #{id} 并删除文件");
                } else {
                    println!("已移除任务 #{id}");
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
    match client.request(Command::SetSettings { settings }).await {
        Ok(Reply::Ok) => {
            if json {
                finish_json(&json!({"speed_limit": bytes}))
            } else if bytes == 0 {
                println!("已关闭限速");
                EXIT_OK
            } else {
                println!("已设置限速 {}/s", output::format_bytes(bytes));
                EXIT_OK
            }
        }
        Ok(other) => report_error(json, &output::unexpected_reply(&other), EXIT_FAILURE),
        Err(error) => report_error(json, &error, EXIT_FAILURE),
    }
}

async fn run_quit(client: &Client, json: bool) -> i32 {
    match client.request(Command::Quit).await {
        Ok(Reply::Ok) => {
            if json {
                finish_json(&json!({"ok": true}))
            } else {
                println!("已请求后台退出");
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
            let error = Error::new(ErrorKind::Internal, "无法输出结果：序列化失败");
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
            eprintln!("{{\"error\":{{\"kind\":\"internal\",\"message\":\"无法输出错误\"}}}}");
        }
    } else {
        eprintln!("{}", output::user_message(error));
    }
    code
}

pub fn usage_text() -> &'static str {
    "sluicectl — Sluice 下载管理器的命令行

用法：
  sluicectl add <地址> [-d 目录] [-n 名字] [-c 连接数] [-l 限速]
                [--audio 音频地址 | --audio-only] [--paused | --wait] [--json]
  sluicectl list [--json]
  sluicectl show <编号> [--json]
  sluicectl pause <编号> [--json]
  sluicectl resume <编号> [--json]
  sluicectl rm <编号> [--delete-file] [--json]
  sluicectl limit <速度|off> [--json]
  sluicectl tune <编号> [-l 限速] [-c 连接数] [--json]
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
  --wait                  等任务结束后再退出
  --delete-file           移除任务时同时删除已下载的文件
  --json                  输出机器可读的 JSON
  -h, --help              显示这份帮助

limit 是所有任务合计的限速；tune 只改一个任务，下载途中也能改。
退出码：0 成功，1 失败，2 参数错误，3 后台没运行
速度写法：字节每秒，可带 K、M、G 后缀；off 表示不限速
"
}
