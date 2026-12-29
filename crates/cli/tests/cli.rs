//! sluicectl integration tests against a fake daemon on a private pipe.

mod common;

use common::*;
use serde_json::Value;
use sluice_core::protocol::Command;
use sluice_core::{CaptureMode, Settings, TaskState};
use std::process::Stdio;

fn temp_home() -> tempfile::TempDir {
    tempfile::TempDir::new().expect("temp dir")
}

fn parser(output: &Output) -> Value {
    serde_json::from_str(output.stdout.trim()).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}): {:?} stderr {:?}",
            output.stdout, output.stderr
        )
    })
}

#[tokio::test]
async fn list_show_pause_resume_and_human_output() {
    let home = temp_home();
    let pipe = unique_pipe_name("cli-core");
    let running = start_daemon(&pipe, Settings::default()).await;

    // Seed two tasks directly in the fake store.
    {
        let mut state = lock(&running.daemon.state);
        let a = task_view(
            1,
            TaskState::Running,
            "https://example.test/a.bin?token=secret",
        );
        let b = task_view(2, TaskState::Paused, "https://example.test/b.bin");
        state.tasks.insert(1, a);
        state.tasks.insert(2, b);
        state.next_id = 2;
    }

    let list = run_cli(&pipe, home.path(), &["list", "--json"]).await;
    assert_eq!(list.code, 0, "{}", list.stderr);
    let value = parser(&list);
    let tasks = value.as_array().expect("array");
    assert_eq!(tasks.len(), 2);
    for task in tasks {
        let url = task["url"].as_str().unwrap();
        assert!(!url.contains('?'), "query leaked: {url}");
        assert!(!list.stdout.contains("secret"));
    }

    let human = run_cli(&pipe, home.path(), &["list"]).await;
    assert_eq!(human.code, 0);
    assert!(human.stdout.contains("file.bin"));
    assert!(human.stdout.contains("https://example.test/a.bin"));
    assert!(!human.stdout.contains("secret"));

    let show = run_cli(&pipe, home.path(), &["show", "1", "--json"]).await;
    assert_eq!(show.code, 0);
    let value = parser(&show);
    assert_eq!(value["id"], 1);
    assert_eq!(value["url"], "https://example.test/a.bin");
    assert_eq!(value["state"], "running");
    assert!(!show.stdout.contains("secret"));

    let show_human = run_cli(&pipe, home.path(), &["show", "2"]).await;
    assert_eq!(show_human.code, 0);
    assert!(show_human.stdout.contains("任务 #2"));
    assert!(show_human.stdout.contains("已暂停"));

    let missing = run_cli(&pipe, home.path(), &["show", "99"]).await;
    assert_eq!(missing.code, 1);
    let missing_json = run_cli(&pipe, home.path(), &["show", "99", "--json"]).await;
    assert_eq!(missing_json.code, 1);
    let error: Value = serde_json::from_str(missing_json.stderr.trim()).expect("error on stderr");
    assert_eq!(error["error"]["kind"], "not_found");

    let pause = run_cli(&pipe, home.path(), &["pause", "1", "--json"]).await;
    assert_eq!(pause.code, 0);
    assert_eq!(parser(&pause)["state"], "paused");

    let resume = run_cli(&pipe, home.path(), &["resume", "1", "--json"]).await;
    assert_eq!(resume.code, 0);
    assert_eq!(parser(&resume)["state"], "running");

    let resume_human = run_cli(&pipe, home.path(), &["resume", "1"]).await;
    assert_eq!(resume_human.code, 0);
    assert!(resume_human.stdout.contains("已继续任务 #1"));

    // Failed work is a failure exit but still prints an error.
    let failed = run_cli(&pipe, home.path(), &["pause", "99"]).await;
    assert_eq!(failed.code, 1);
    assert!(!failed.stderr.is_empty());

    running.shutdown().await;
}

#[tokio::test]
async fn add_builds_the_new_task_and_supports_wait_and_json() {
    let home = temp_home();
    let dir = home.path().join("dl");
    let pipe = unique_pipe_name("cli-add");
    let running = start_daemon(&pipe, Settings::default()).await;

    let add = run_cli(
        &pipe,
        home.path(),
        &[
            "add",
            "https://example.test/file.bin?sig=hidden",
            "-d",
            dir.to_str().unwrap(),
            "-n",
            "custom.bin",
            "-c",
            "7",
            "--json",
        ],
    )
    .await;
    assert_eq!(add.code, 0, "{}", add.stderr);
    let value = parser(&add);
    assert_eq!(value["id"], 1);
    assert_eq!(value["url"], "https://example.test/file.bin");
    assert!(!add.stdout.contains("hidden"));

    // The command sent to the daemon carries the options.
    {
        let state = lock(&running.daemon.state);
        let sent = state
            .commands
            .iter()
            .find_map(|c| match c {
                Command::Add { task } => Some(task.clone()),
                _ => None,
            })
            .expect("add command");
        assert_eq!(sent.request.url, "https://example.test/file.bin?sig=hidden");
        assert_eq!(sent.dir.as_deref(), Some(dir.as_path()));
        assert_eq!(sent.file_name.as_deref(), Some("custom.bin"));
        assert_eq!(sent.connections, Some(7));
        assert!(sent.kind.is_none());
    }

    // Human output for a plain add.
    let human = run_cli(&pipe, home.path(), &["add", "http://example.test/x.bin"]).await;
    assert_eq!(human.code, 0);
    assert!(human.stdout.contains("已添加任务 #2"));

    // --wait polls until the fake task finishes; JSON is a task object.
    let waited = run_cli(
        &pipe,
        home.path(),
        &["add", "https://example.test/done.bin", "--wait", "--json"],
    )
    .await;
    assert_eq!(waited.code, 0, "{}", waited.stderr);
    let value = parser(&waited);
    assert_eq!(value["state"], "done");
    assert_eq!(value["id"], 3);

    // A task that ends in Failed makes --wait exit 1 and still prints the task.
    let failed = run_cli(
        &pipe,
        home.path(),
        &["add", "https://example.test/fail.bin", "--wait", "--json"],
    )
    .await;
    assert_eq!(failed.code, 1);
    let value = parser(&failed);
    assert_eq!(value["state"], "failed");
    assert_eq!(value["error"]["kind"], "network");

    let failed_human = run_cli(
        &pipe,
        home.path(),
        &["add", "https://example.test/fail.bin", "--wait"],
    )
    .await;
    assert_eq!(failed_human.code, 1);
    assert!(failed_human.stderr.contains("network broke"));

    running.shutdown().await;
}

#[tokio::test]
async fn remove_defaults_to_keeping_the_file() {
    let home = temp_home();
    let pipe = unique_pipe_name("cli-rm");
    let running = start_daemon(&pipe, Settings::default()).await;
    {
        let mut state = lock(&running.daemon.state);
        state
            .tasks
            .insert(1, task_view(1, TaskState::Done, "https://example.test/a"));
        state
            .tasks
            .insert(2, task_view(2, TaskState::Done, "https://example.test/b"));
        state.next_id = 2;
    }

    let keep = run_cli(&pipe, home.path(), &["rm", "1", "--json"]).await;
    assert_eq!(keep.code, 0, "{}", keep.stderr);
    let value = parser(&keep);
    assert_eq!(value["id"], 1);
    assert_eq!(value["removed"], true);
    assert_eq!(value["delete_file"], false);
    assert_eq!(
        lock(&running.daemon.state).last_remove_delete_file,
        Some(false)
    );

    let delete = run_cli(&pipe, home.path(), &["rm", "2", "--delete-file"]).await;
    assert_eq!(delete.code, 0);
    assert!(delete.stdout.contains("已移除任务 #2"));
    assert_eq!(
        lock(&running.daemon.state).last_remove_delete_file,
        Some(true)
    );
    assert!(lock(&running.daemon.state).tasks.is_empty());

    running.shutdown().await;
}

#[tokio::test]
async fn limit_reads_and_updates_the_settings() {
    let home = temp_home();
    let pipe = unique_pipe_name("cli-limit");
    let running = start_daemon(&pipe, Settings::default()).await;

    let set = run_cli(&pipe, home.path(), &["limit", "2M", "--json"]).await;
    assert_eq!(set.code, 0, "{}", set.stderr);
    let value = parser(&set);
    assert_eq!(value["speed_limit"], 2 * 1024 * 1024);
    assert_eq!(
        lock(&running.daemon.state).settings.speed_limit,
        2 * 1024 * 1024
    );

    let off = run_cli(&pipe, home.path(), &["limit", "off"]).await;
    assert_eq!(off.code, 0);
    assert!(off.stdout.contains("已关闭限速"));
    assert_eq!(lock(&running.daemon.state).settings.speed_limit, 0);

    // Other settings survive the read-modify-write.
    let state = lock(&running.daemon.state);
    assert_eq!(state.settings.connections, Settings::default().connections);
    assert_eq!(state.settings.capture, Settings::default().capture);
}

#[tokio::test]
async fn quit_sends_the_quit_command() {
    let home = temp_home();
    let pipe = unique_pipe_name("cli-quit");
    let running = start_daemon(&pipe, Settings::default()).await;

    let quit = run_cli(&pipe, home.path(), &["quit", "--json"]).await;
    assert_eq!(quit.code, 0, "{}", quit.stderr);
    assert_eq!(parser(&quit)["ok"], true);
    assert!(lock(&running.daemon.state).quit_received);

    let human = run_cli(&pipe, home.path(), &["quit"]).await;
    assert_eq!(human.code, 0);
    assert!(human.stdout.contains("已请求后台退出"));
    running.shutdown().await;
}

#[tokio::test]
async fn no_daemon_gives_exit_code_3_and_still_honours_json() {
    let home = temp_home();
    let pipe = unique_pipe_name("cli-none");

    let plain = run_cli(&pipe, home.path(), &["list"]).await;
    assert_eq!(plain.code, 3, "{}", plain.stderr);
    assert!(plain.stdout.is_empty());
    assert!(plain.stderr.contains("后台"));

    let json = run_cli(&pipe, home.path(), &["list", "--json"]).await;
    assert_eq!(json.code, 3);
    assert!(json.stdout.is_empty());
    let error: Value = serde_json::from_str(json.stderr.trim()).expect("json error on stderr");
    assert_eq!(error["error"]["kind"], "not_found");

    // Every subcommand that needs the daemon returns 3 when it is absent.
    for args in [
        vec!["show", "1"],
        vec!["pause", "1"],
        vec!["resume", "1"],
        vec!["rm", "1"],
        vec!["limit", "off"],
        vec!["quit"],
        vec!["add", "https://example.test/a"],
    ] {
        let out = run_cli(&pipe, home.path(), &args).await;
        assert_eq!(out.code, 3, "{args:?} -> {:?}", out.stderr);
    }
}

#[tokio::test]
async fn usage_errors_exit_2_and_print_json_when_asked() {
    let home = temp_home();
    let pipe = unique_pipe_name("cli-usage");

    let plain = run_cli(&pipe, home.path(), &["bogus"]).await;
    assert_eq!(plain.code, 2);
    assert!(plain.stderr.contains("用法错误"));
    assert!(plain.stdout.is_empty());

    let json = run_cli(&pipe, home.path(), &["--json", "bogus"]).await;
    assert_eq!(json.code, 2);
    assert!(json.stdout.is_empty());
    let error: Value = serde_json::from_str(json.stderr.trim()).expect("json error on stderr");
    assert_eq!(error["error"]["kind"], "invalid_input");

    let missing_arg = run_cli(&pipe, home.path(), &["show"]).await;
    assert_eq!(missing_arg.code, 2);
    let bad_url = run_cli(&pipe, home.path(), &["add", "gopher://example.test/a"]).await;
    assert_eq!(bad_url.code, 2);
    assert!(!bad_url.stderr.contains("token"));

    let help = run_cli(&pipe, home.path(), &["--help"]).await;
    assert_eq!(help.code, 0);
    assert!(help.stdout.contains("sluicectl"));
    assert!(help.stdout.contains("退出码"));
}

#[tokio::test]
async fn capture_mode_passes_through_hello_but_is_not_needed_for_commands() {
    // The fake daemon's capture setting does not affect CLI commands; just
    // check that a daemon with a customized setting works end to end.
    let home = temp_home();
    let pipe = unique_pipe_name("cli-capture");
    let settings = Settings {
        capture: CaptureMode::Off,
        ..Settings::default()
    };
    let running = start_daemon(&pipe, settings).await;
    {
        let mut state = lock(&running.daemon.state);
        state
            .tasks
            .insert(1, task_view(1, TaskState::Done, "https://example.test/a"));
    }
    let out = run_cli(&pipe, home.path(), &["list", "--json"]).await;
    assert_eq!(out.code, 0);
    assert_eq!(parser(&out).as_array().unwrap().len(), 1);
    running.shutdown().await;
}

/// Copies the `sluicectl` binary into `dir` under `name`, so it can stand in
/// for `sluice.exe` (with `--background` it fails argument parsing and exits).
fn copy_self_as(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let target = dir.join(name);
    std::fs::copy(env!("CARGO_BIN_EXE_sluicectl"), &target).expect("copy binary");
    target
}

#[tokio::test]
async fn autostart_starts_only_a_sibling_daemon_and_waits_up_to_five_seconds() {
    let home = temp_home();
    let pipe = unique_pipe_name("cli-autostart");
    let bin = home.path().join("bin");
    let elsewhere = home.path().join("elsewhere");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    let cli = copy_self_as(&bin, "sluicectl.exe");
    // A `sluice.exe` exists elsewhere, reachable through PATH: it must be ignored.
    copy_self_as(&elsewhere, "sluice.exe");
    let path = format!(
        "{};{}",
        elsewhere.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let start = std::time::Instant::now();
    let output = tokio::process::Command::new(&cli)
        .args(["list", "--json"])
        .env("SLUICE_PIPE", &pipe)
        .env("SLUICE_HOME", home.path())
        .env("PATH", &path)
        .env_remove("SLUICE_NO_AUTOSTART")
        .stdin(Stdio::null())
        .output()
        .await
        .expect("run relocated sluicectl");
    let elapsed = start.elapsed();
    assert_eq!(
        output.status.code(),
        Some(3),
        "no sibling daemon, and PATH is not searched"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "PATH sluice.exe must not be started (took {elapsed:?})"
    );

    // Now put a sibling `sluice.exe` next to the CLI. It is actually sluicectl,
    // so it exits at once when given `--background`: the CLI must wait the full
    // 5 s for the pipe, then report exit code 3.
    copy_self_as(&bin, "sluice.exe");
    let start = std::time::Instant::now();
    let output = tokio::process::Command::new(&cli)
        .args(["list"])
        .env("SLUICE_PIPE", &pipe)
        .env("SLUICE_HOME", home.path())
        .env("PATH", &path)
        .env_remove("SLUICE_NO_AUTOSTART")
        .stdin(Stdio::null())
        .output()
        .await
        .expect("run relocated sluicectl with sibling");
    let elapsed = start.elapsed();
    assert_eq!(output.status.code(), Some(3));
    assert!(
        elapsed >= std::time::Duration::from_millis(4800)
            && elapsed < std::time::Duration::from_secs(15),
        "should have waited about 5 s for the sibling daemon (took {elapsed:?})"
    );

    // With SLUICE_NO_AUTOSTART set, the sibling is never started and it returns at once.
    let start = std::time::Instant::now();
    let output = tokio::process::Command::new(&cli)
        .args(["list"])
        .env("SLUICE_PIPE", &pipe)
        .env("SLUICE_HOME", home.path())
        .env("SLUICE_NO_AUTOSTART", "1")
        .env("SLUICE_LANG", "zh")
        .stdin(Stdio::null())
        .output()
        .await
        .expect("run relocated sluicectl with autostart disabled");
    let elapsed = start.elapsed();
    assert_eq!(output.status.code(), Some(3));
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "SLUICE_NO_AUTOSTART should skip the wait (took {elapsed:?})"
    );
}

#[tokio::test]
async fn a_relative_folder_means_the_folder_of_the_caller() {
    let home = temp_home();
    let elsewhere = home.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let pipe = unique_pipe_name("cli-relative");
    let running = start_daemon(&pipe, Settings::default()).await;

    for (given, expected) in [
        (".", elsewhere.clone()),
        ("sub", elsewhere.join("sub")),
        ("..\\other", home.path().join("other")),
    ] {
        let output = sluicectl(
            &pipe,
            home.path(),
            &["add", "https://example.test/a.bin", "-d", given],
        )
        .current_dir(&elsewhere)
        .output()
        .await
        .unwrap();
        assert!(output.status.success());
        let sent = lock(&running.daemon.state)
            .commands
            .iter()
            .rev()
            .find_map(|c| match c {
                Command::Add { task } => task.dir.clone(),
                _ => None,
            });
        assert_eq!(sent, Some(expected), "{given}");
    }
    running.shutdown().await;
}

/// Five tasks: running, queued, paused, failed and done.
fn five_tasks(state: &mut FakeState) {
    let broke = sluice_core::Error::new(sluice_core::ErrorKind::Network, "broke");
    for (id, task) in [
        (1, TaskState::Running),
        (2, TaskState::Queued),
        (3, TaskState::Paused),
        (4, TaskState::Failed { error: broke }),
        (5, TaskState::Done),
    ] {
        let view = task_view(id, task, "https://example.test/a?token=secret");
        state.tasks.insert(id, view);
    }
    state.next_id = 5;
}

#[tokio::test]
async fn pause_and_resume_take_all() {
    let home = temp_home();
    let pipe = unique_pipe_name("cli-all");
    let running = start_daemon(&pipe, Settings::default()).await;
    five_tasks(&mut lock(&running.daemon.state));

    let paused = run_cli(&pipe, home.path(), &["pause", "all", "--json"]).await;
    assert_eq!(paused.code, 0, "{}", paused.stderr);
    // The waiting one first, or it would start in the place of the running one.
    assert_eq!(
        parser(&paused),
        serde_json::json!({"changed": [2, 1], "failed": []})
    );
    assert_eq!(lock(&running.daemon.state).tasks[&5].state, TaskState::Done);

    let resumed = run_cli(&pipe, home.path(), &["resume", "all"]).await;
    assert_eq!(resumed.code, 0, "{}", resumed.stderr);
    assert!(
        resumed.stdout.contains("已继续 4 个任务"),
        "{}",
        resumed.stdout
    );
    let none = run_cli(&pipe, home.path(), &["resume", "all"]).await;
    assert_eq!(none.code, 0);
    assert!(none.stdout.contains("已继续 0 个任务"));
    running.shutdown().await;
}

#[tokio::test]
async fn probe_and_relink_use_the_service() {
    let home = temp_home();
    let pipe = unique_pipe_name("cli-relink");
    let running = start_daemon(&pipe, Settings::default()).await;
    five_tasks(&mut lock(&running.daemon.state));

    let link = "https://example.test/new?token=secret";
    let probe = run_cli(&pipe, home.path(), &["probe", link]).await;
    assert_eq!(probe.code, 0, "{}", probe.stderr);
    assert!(probe.stdout.contains("found.bin"), "{}", probe.stdout);
    assert!(probe.stdout.contains("2.0 KB"));
    let probe = run_cli(&pipe, home.path(), &["probe", link, "--json"]).await;
    assert_eq!(parser(&probe)["total"], 2048);
    assert_eq!(lock(&running.daemon.state).tasks.len(), 5);

    let relink = run_cli(&pipe, home.path(), &["relink", "4", link, "--json"]).await;
    assert_eq!(relink.code, 0, "{}", relink.stderr);
    assert_eq!(parser(&relink)["state"], "queued");
    assert!(!relink.stdout.contains("secret"));
    assert_eq!(lock(&running.daemon.state).tasks[&4].url, link);
    running.shutdown().await;
}

#[tokio::test]
async fn waiting_ends_when_the_task_is_paused() {
    let home = temp_home();
    let pipe = unique_pipe_name("cli-wait-paused");
    let running = start_daemon(&pipe, Settings::default()).await;
    let link = "https://example.test/stopped.bin";
    let out = run_cli(&pipe, home.path(), &["add", link, "--wait", "--json"]).await;
    assert_eq!(out.code, 4, "{}", out.stderr);
    assert_eq!(parser(&out)["state"], "paused");
    let out = run_cli(&pipe, home.path(), &["add", link, "--wait"]).await;
    assert_eq!(out.code, 4);
    assert!(out.stderr.contains("sluicectl resume 2"), "{}", out.stderr);
    running.shutdown().await;
}

#[tokio::test]
async fn quit_does_not_start_the_program() {
    let home = temp_home();
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let cli = copy_self_as(&bin, "sluicectl.exe");
    copy_self_as(&bin, "sluice.exe");
    let start = std::time::Instant::now();
    let output = tokio::process::Command::new(&cli)
        .arg("quit")
        .env("SLUICE_PIPE", unique_pipe_name("cli-quit-none"))
        .env("SLUICE_HOME", home.path())
        .env_remove("SLUICE_NO_AUTOSTART")
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    // Starting it would mean waiting five seconds for its pipe.
    assert!(start.elapsed() < std::time::Duration::from_secs(3));
}

#[tokio::test]
async fn everything_is_english_when_windows_is_not_chinese() {
    let home = temp_home();
    let pipe = unique_pipe_name("cli-english");
    let running = start_daemon(&pipe, Settings::default()).await;
    {
        let mut state = lock(&running.daemon.state);
        five_tasks(&mut state);
        let gone = sluice_core::Error::new(sluice_core::ErrorKind::Network, "无法连接：网络出错");
        state.tasks.get_mut(&4).unwrap().state = TaskState::Failed { error: gone };
    }
    let link = "https://example.test/a";
    for (args, code, expected) in [
        (vec!["--help"], 0, "Exit codes"),
        (vec!["list"], 0, "downloading"),
        (vec!["show", "1"], 0, "Can resume: yes"),
        (
            vec!["show", "4"],
            0,
            "Reason: Cannot connect: network error",
        ),
        (vec!["show", "99"], 1, "Cannot find the task"),
        (vec!["probe", link], 0, "Size: 2.0 KB"),
        (vec!["add", link], 0, "Added task #6"),
        (vec!["add", link, "--wait", "--paused"], 2, "together"),
        (vec!["tune", "1"], 2, "--connections"),
        (vec!["tune", "1", "-c", "33"], 2, "from 1 to 32"),
        (vec!["limit", "2M"], 0, "2.0 MB/s"),
        (vec!["limit", "off"], 0, "off"),
        (vec!["limit", "1x"], 2, "unit"),
        (vec!["relink", "4", link], 0, "Replaced"),
        (vec!["pause", "1"], 0, "Paused task #1"),
        (vec!["pause", "all"], 0, "Paused: "),
        (vec!["rm", "1"], 0, "Removed task #1"),
        (vec!["bogus"], 2, "Unknown command: bogus"),
        (vec![], 2, "command is missing"),
        (vec!["quit"], 0, "Asked"),
    ] {
        let out = sluicectl(&pipe, home.path(), &args)
            .env("SLUICE_LANG", "en")
            .output()
            .await
            .unwrap();
        let text = [out.stdout, out.stderr].concat();
        let text = String::from_utf8(text).unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {text}");
        assert!(text.contains(expected), "{args:?}: {text}");
        assert!(text.is_ascii(), "{args:?}: {text}");
    }
    running.shutdown().await;
    let out = sluicectl(&pipe, home.path(), &["list"])
        .env("SLUICE_LANG", "en")
        .output()
        .await
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("it is not running"));
}

#[tokio::test]
async fn the_version_needs_no_service() {
    let home = temp_home();
    let version = env!("CARGO_PKG_VERSION");
    for flag in ["--version", "-V"] {
        let out = run_cli("sluice-test-none", home.path(), &[flag]).await;
        assert_eq!(
            (out.code, out.stdout.trim()),
            (0, &*format!("sluicectl {version}"))
        );
    }
    let out = run_cli("sluice-test-none", home.path(), &["--json", "--version"]).await;
    assert_eq!(parser(&out)["version"], version);
}

#[tokio::test]
async fn settings_export_and_import_round_trip_and_strip_proxy_auth() {
    let home = temp_home();
    let file = home.path().join("settings.json");
    let file_str = file.to_str().unwrap();
    let pipe = unique_pipe_name("cli-settings");
    let mut rules = std::collections::BTreeMap::new();
    rules.insert(
        "cdn.example.test".to_string(),
        sluice_core::SiteCaptureRule::Direct,
    );
    let initial = Settings {
        connections: 12,
        max_active: 5,
        proxy: sluice_core::ProxySetting::Manual {
            url: "http://secretuser:secretpass@127.0.0.1:7890".into(),
        },
        capture_skip_ext: vec!["iso".into(), "zip".into()],
        capture_site_rules: Some(rules.clone()),
        language: "en".into(),
        ..Settings::default()
    };
    let running = start_daemon(&pipe, initial).await;

    // Export strips credentials and reports stripped_proxy_auth in JSON.
    let exp = run_cli(
        &pipe,
        home.path(),
        &["settings", "export", file_str, "--json"],
    )
    .await;
    assert_eq!(exp.code, 0, "{}", exp.stderr);
    let exp_val = parser(&exp);
    assert_eq!(exp_val["stripped_proxy_auth"], true);
    let exported_text = std::fs::read_to_string(&file).unwrap();
    assert!(!exported_text.contains("secretuser"));
    assert!(!exported_text.contains("secretpass"));
    assert!(exported_text.contains("cdn.example.test"));

    // Human export output mentions removed credentials.
    let exp_human = run_cli(&pipe, home.path(), &["settings", "export", file_str]).await;
    assert_eq!(exp_human.code, 0, "{}", exp_human.stderr);
    assert!(
        exp_human.stdout.contains("已移除代理账号密码"),
        "{}",
        exp_human.stdout
    );

    // Import updates daemon settings via SetSettings { only: None }.
    {
        let mut state = lock(&running.daemon.state);
        state.settings = Settings::default();
        state.commands.clear();
    }
    let imp = run_cli(
        &pipe,
        home.path(),
        &["settings", "import", file_str, "--json"],
    )
    .await;
    assert_eq!(imp.code, 0, "{}", imp.stderr);
    let imp_val = parser(&imp);
    assert_eq!(imp_val["reset_missing_dir"], false);
    assert_eq!(imp_val["clamped_values"], false);
    {
        let state = lock(&running.daemon.state);
        assert_eq!(state.settings.connections, 12);
        assert_eq!(state.settings.max_active, 5);
        assert_eq!(state.settings.capture_site_rules, Some(rules));
        assert!(
            state
                .commands
                .iter()
                .any(|c| matches!(c, Command::SetSettings { only: None, .. }))
        );
    }

    // Invalid file fails without overwriting daemon settings.
    let bad = home.path().join("bad.json");
    std::fs::write(&bad, r#"{"app":"other","format":1,"settings":{}}"#).unwrap();
    let bad_out = run_cli(
        &pipe,
        home.path(),
        &["settings", "import", bad.to_str().unwrap(), "--json"],
    )
    .await;
    assert_eq!(bad_out.code, 1);
    let err: Value = serde_json::from_str(bad_out.stderr.trim()).expect("json error");
    assert_eq!(err["error"]["kind"], "invalid_input");
    assert_eq!(lock(&running.daemon.state).settings.connections, 12);

    // Clamping note is reported on import.
    let clamped = home.path().join("clamped.json");
    std::fs::write(
        &clamped,
        r#"{"connections":99,"capture_skip_ext":[" .ISO ","iso"]}"#,
    )
    .unwrap();
    let clamped_out = run_cli(
        &pipe,
        home.path(),
        &["settings", "import", clamped.to_str().unwrap(), "--json"],
    )
    .await;
    assert_eq!(clamped_out.code, 0, "{}", clamped_out.stderr);
    assert_eq!(parser(&clamped_out)["clamped_values"], true);
    assert_eq!(lock(&running.daemon.state).settings.connections, 32);
    assert_eq!(
        lock(&running.daemon.state).settings.capture_skip_ext,
        vec!["iso"]
    );

    // English output check.
    let en = sluicectl(&pipe, home.path(), &["settings", "export", file_str])
        .env("SLUICE_LANG", "en")
        .output()
        .await
        .unwrap();
    assert_eq!(en.status.code(), Some(0));
    let en_text = String::from_utf8(en.stdout).unwrap();
    assert!(en_text.contains("Exported settings"), "{en_text}");
    assert!(en_text.is_ascii(), "{en_text}");

    running.shutdown().await;
}

#[tokio::test]
async fn extension_status_and_unpack_round_trip() {
    let home = temp_home();
    let pipe = unique_pipe_name("cli-ext");
    let running = start_daemon(&pipe, Settings::default()).await;
    {
        let mut state = lock(&running.daemon.state);
        state.surroundings.extension_dir =
            Some("C:/Users/test/AppData/Local/Sluice/extension".into());
        state.surroundings.extension_version = None;
        state.surroundings.extension = false;
    }

    let status = run_cli(&pipe, home.path(), &["extension", "--json"]).await;
    assert_eq!(status.code, 0, "{}", status.stderr);
    let val = parser(&status);
    assert_eq!(val["unpacked"], false);
    assert!(val["version"].is_null());
    assert_eq!(val["connected"], false);

    let unpacked = run_cli(&pipe, home.path(), &["extension", "unpack", "--json"]).await;
    assert_eq!(unpacked.code, 0, "{}", unpacked.stderr);
    let val = parser(&unpacked);
    assert_eq!(val["unpacked"], true);
    assert_eq!(val["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(val["path"], "C:/Users/test/AppData/Local/Sluice/extension");

    let en = sluicectl(&pipe, home.path(), &["extension", "unpack"])
        .env("SLUICE_LANG", "en")
        .output()
        .await
        .unwrap();
    assert_eq!(en.status.code(), Some(0));
    let en_text = String::from_utf8(en.stdout).unwrap();
    assert!(en_text.contains("Unpacked browser extension"), "{en_text}");
    assert!(en_text.is_ascii(), "{en_text}");

    running.shutdown().await;
}
