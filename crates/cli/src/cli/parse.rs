//! Argument parsing for `sluicectl` (lexopt, no clap).

use std::ffi::OsString;
use std::path::PathBuf;

use lexopt::prelude::*;

use sluice_core::{RequestSpec, Sound};

use crate::output;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cli {
    Help,
    Mcp,
    Client(ClientCommand),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientCommand {
    Add(AddOptions),
    List,
    Show(u64),
    Pause(u64),
    Resume(u64),
    PauseAll,
    ResumeAll,
    /// Looks at a link without downloading it.
    Probe(String),
    /// Gives a task a new link for the same file.
    Relink {
        id: u64,
        url: String,
    },
    Remove {
        id: u64,
        delete_file: bool,
    },
    Limit(u64),
    /// Changes one task, also while it runs.
    Tune {
        id: u64,
        speed_limit: Option<u64>,
        connections: Option<u8>,
    },
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddOptions {
    pub url: String,
    pub sound: Option<Sound>,
    pub dir: Option<PathBuf>,
    pub name: Option<String>,
    pub connections: Option<u8>,
    pub speed_limit: Option<u64>,
    pub paused: bool,
    pub wait: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub json: bool,
    pub cli: Cli,
}

/// True when `url` is an `http://`, `https://` or `ftp://` address with a host and
/// no spaces or control characters.
pub fn is_download_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !["http", "https", "ftp"]
        .iter()
        .any(|known| scheme.eq_ignore_ascii_case(known))
    {
        return false;
    }
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    !rest[..host_end].is_empty() && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn value_of(parser: &mut lexopt::Parser) -> Result<OsString, String> {
    parser.value().map_err(|e| e.to_string())
}

fn text_of(value: OsString, what: &str) -> Result<String, String> {
    value
        .into_string()
        .map_err(|_| format!("{what}不是有效的 UTF-8"))
}

fn parse_id(text: &str) -> Result<u64, String> {
    if text.is_empty() || !text.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("任务编号必须是正整数：{text}"));
    }
    text.parse::<u64>()
        .map_err(|_| format!("任务编号超出范围：{text}"))
}

fn parse_connections(text: &str) -> Result<u8, String> {
    if text.is_empty() || !text.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("连接数必须是 1 到 32 的整数：{text}"));
    }
    let value: u64 = text
        .parse()
        .map_err(|_| format!("连接数超出范围：{text}"))?;
    if !(1..=32).contains(&value) {
        return Err(format!("连接数必须在 1 到 32 之间：{value}"));
    }
    Ok(value as u8)
}

/// Accepts a task number given as a string (MCP arguments may be strings).
pub fn parse_id_text(text: &str) -> Result<u64, String> {
    parse_id(text)
}

/// Bytes per second: plain digits, an optional K/M/G suffix (optionally `B`
/// and `/s`), or `off` for no limit.
pub fn parse_limit(text: &str) -> Result<u64, String> {
    let trimmed = text.trim();
    if trimmed.eq_ignore_ascii_case("off") {
        return Ok(0);
    }
    let lower = trimmed.to_ascii_lowercase();
    let body = lower.strip_suffix("/s").unwrap_or(&lower);
    let split = body
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(body.len());
    let (number, unit) = body.split_at(split);
    if number.is_empty() {
        return Err(format!("限速写法无效：{text}（例如 500k、2M 或 off）"));
    }
    let multiplier: u64 = match unit {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        _ => return Err(format!("限速单位无效：{text}（支持 K、M、G 或 off）")),
    };
    let value: f64 = number
        .parse()
        .map_err(|_| format!("限速数值无效：{text}"))?;
    if !value.is_finite() || value < 0.0 {
        return Err(format!("限速数值无效：{text}"));
    }
    let bytes = value * multiplier as f64;
    if !bytes.is_finite() || bytes > u64::MAX as f64 {
        return Err(format!("限速数值超出范围：{text}"));
    }
    Ok(bytes.round() as u64)
}

pub fn parse_args<I>(args: I) -> Result<Parsed, String>
where
    I: IntoIterator<Item = OsString>,
{
    let mut parser = lexopt::Parser::from_args(args);
    let mut json = false;
    let sub = loop {
        match parser.next().map_err(|e| e.to_string())? {
            None => return Err("缺少子命令".to_string()),
            Some(Long("json")) => json = true,
            Some(Long("help")) | Some(Short('h')) => {
                return Ok(Parsed {
                    json,
                    cli: Cli::Help,
                });
            }
            Some(Value(value)) => break text_of(value, "子命令")?,
            Some(Long(name)) => return Err(format!("未知的选项：--{name}")),
            Some(Short(flag)) => return Err(format!("未知的选项：-{flag}")),
        }
    };
    let cli = match sub.as_str() {
        "add" => parse_add(&mut parser, &mut json)?,
        "list" => parse_plain(&mut parser, &mut json, || Cli::Client(ClientCommand::List))?,
        "show" => parse_id_command(&mut parser, &mut json, "show", ClientCommand::Show)?,
        "pause" => parse_all_or_id(
            &mut parser,
            &mut json,
            "pause",
            ClientCommand::PauseAll,
            ClientCommand::Pause,
        )?,
        "resume" => parse_all_or_id(
            &mut parser,
            &mut json,
            "resume",
            ClientCommand::ResumeAll,
            ClientCommand::Resume,
        )?,
        "probe" => parse_probe(&mut parser, &mut json)?,
        "relink" => parse_relink(&mut parser, &mut json)?,
        "rm" => parse_remove(&mut parser, &mut json)?,
        "limit" => parse_limit_command(&mut parser, &mut json)?,
        "tune" => parse_tune(&mut parser, &mut json)?,
        "quit" => parse_plain(&mut parser, &mut json, || Cli::Client(ClientCommand::Quit))?,
        "mcp" => parse_plain(&mut parser, &mut json, || Cli::Mcp)?,
        other => return Err(format!("未知的子命令：{other}")),
    };
    Ok(Parsed { json, cli })
}

fn parse_add(parser: &mut lexopt::Parser, json: &mut bool) -> Result<Cli, String> {
    let mut url: Option<String> = None;
    let mut dir: Option<PathBuf> = None;
    let mut name: Option<String> = None;
    let mut sound: Option<Sound> = None;
    let mut connections: Option<u8> = None;
    let mut speed_limit: Option<u64> = None;
    let mut paused = false;
    let mut wait = false;
    while let Some(arg) = parser.next().map_err(|e| e.to_string())? {
        match arg {
            Long("json") => *json = true,
            Long("help") | Short('h') => return Ok(Cli::Help),
            Long("wait") => wait = true,
            Long("paused") => paused = true,
            Long(flag @ ("audio" | "audio-only")) => {
                let only = flag == "audio-only";
                if sound.is_some() {
                    return Err("--audio 和 --audio-only 只能用一个，也只能用一次".to_string());
                }
                sound = Some(if only {
                    Sound::Only
                } else {
                    let link = text_of(value_of(parser)?, "音频地址")?;
                    Sound::From(Box::new(RequestSpec::new(checked_address(link)?)))
                });
            }
            Long("limit") | Short('l') => {
                speed_limit = Some(parse_limit(&text_of(value_of(parser)?, "限速")?)?);
            }
            Long("dir") | Short('d') => {
                let value = value_of(parser)?;
                if value.is_empty() {
                    return Err("保存目录不能为空".to_string());
                }
                dir = Some(PathBuf::from(value));
            }
            Long("name") | Short('n') => {
                let value = text_of(value_of(parser)?, "名字")?;
                if value.is_empty() {
                    return Err("文件名不能为空".to_string());
                }
                name = Some(value);
            }
            Long("connections") | Short('c') => {
                let value = text_of(value_of(parser)?, "连接数")?;
                connections = Some(parse_connections(&value)?);
            }
            Long(flag) => return Err(format!("未知的选项：--{flag}")),
            Short(flag) => return Err(format!("未知的选项：-{flag}")),
            Value(value) => {
                if url.is_some() {
                    return Err("多余的参数".to_string());
                }
                url = Some(text_of(value, "地址")?);
            }
        }
    }
    if wait && paused {
        return Err("--wait 和 --paused 不能一起用".to_string());
    }
    let url = url.ok_or_else(|| "缺少下载地址".to_string())?;
    Ok(Cli::Client(ClientCommand::Add(AddOptions {
        url: checked_address(url)?,
        sound,
        dir,
        name,
        connections,
        speed_limit,
        paused,
        wait,
    })))
}

fn checked_address(url: String) -> Result<String, String> {
    if is_download_url(&url) {
        return Ok(url);
    }
    Err(format!(
        "下载地址必须是 http、https 或 ftp 的完整地址：{}",
        output::safe_url(&url)
    ))
}

fn parse_plain(
    parser: &mut lexopt::Parser,
    json: &mut bool,
    cli: impl FnOnce() -> Cli,
) -> Result<Cli, String> {
    while let Some(arg) = parser.next().map_err(|e| e.to_string())? {
        match arg {
            Long("json") => *json = true,
            Long("help") | Short('h') => return Ok(Cli::Help),
            Value(_) => return Err("多余的参数".to_string()),
            Long(name) => return Err(format!("未知的选项：--{name}")),
            Short(flag) => return Err(format!("未知的选项：-{flag}")),
        }
    }
    Ok(cli())
}

/// The values of a command that has no options of its own; `None` asks for the help.
fn values<const N: usize>(
    parser: &mut lexopt::Parser,
    json: &mut bool,
) -> Result<Option<[Option<String>; N]>, String> {
    let mut found = [const { None }; N];
    let mut count = 0;
    while let Some(arg) = parser.next().map_err(|e| e.to_string())? {
        match arg {
            Long("json") => *json = true,
            Long("help") | Short('h') => return Ok(None),
            Value(value) => {
                let Some(place) = found.get_mut(count) else {
                    return Err("多余的参数".to_string());
                };
                *place = Some(text_of(value, "参数")?);
                count += 1;
            }
            Long(flag) => return Err(format!("未知的选项：--{flag}")),
            Short(flag) => return Err(format!("未知的选项：-{flag}")),
        }
    }
    Ok(Some(found))
}

fn parse_id_command(
    parser: &mut lexopt::Parser,
    json: &mut bool,
    name: &str,
    make: impl FnOnce(u64) -> ClientCommand,
) -> Result<Cli, String> {
    let Some([id]) = values(parser, json)? else {
        return Ok(Cli::Help);
    };
    let id = id.ok_or_else(|| format!("{name} 需要一个任务编号"))?;
    Ok(Cli::Client(make(parse_id(&id)?)))
}

fn parse_all_or_id(
    parser: &mut lexopt::Parser,
    json: &mut bool,
    name: &str,
    all: ClientCommand,
    one: impl FnOnce(u64) -> ClientCommand,
) -> Result<Cli, String> {
    let Some([which]) = values(parser, json)? else {
        return Ok(Cli::Help);
    };
    let which = which.ok_or_else(|| format!("{name} 需要一个任务编号或 all"))?;
    Ok(Cli::Client(if which == "all" {
        all
    } else {
        one(parse_id(&which)?)
    }))
}

fn parse_probe(parser: &mut lexopt::Parser, json: &mut bool) -> Result<Cli, String> {
    let Some([url]) = values(parser, json)? else {
        return Ok(Cli::Help);
    };
    let url = url.ok_or_else(|| "缺少下载地址".to_string())?;
    Ok(Cli::Client(ClientCommand::Probe(checked_address(url)?)))
}

fn parse_relink(parser: &mut lexopt::Parser, json: &mut bool) -> Result<Cli, String> {
    let Some([id, url]) = values(parser, json)? else {
        return Ok(Cli::Help);
    };
    let (Some(id), Some(url)) = (id, url) else {
        return Err("relink 需要一个任务编号和新的下载地址".to_string());
    };
    Ok(Cli::Client(ClientCommand::Relink {
        id: parse_id(&id)?,
        url: checked_address(url)?,
    }))
}

fn parse_remove(parser: &mut lexopt::Parser, json: &mut bool) -> Result<Cli, String> {
    let mut id: Option<u64> = None;
    let mut delete_file = false;
    while let Some(arg) = parser.next().map_err(|e| e.to_string())? {
        match arg {
            Long("json") => *json = true,
            Long("help") | Short('h') => return Ok(Cli::Help),
            Long("delete-file") => delete_file = true,
            Value(value) => {
                if id.is_some() {
                    return Err("多余的参数".to_string());
                }
                let text = text_of(value, "任务编号")?;
                id = Some(parse_id(&text)?);
            }
            Long(flag) => return Err(format!("未知的选项：--{flag}")),
            Short(flag) => return Err(format!("未知的选项：-{flag}")),
        }
    }
    let id = id.ok_or_else(|| "rm 需要一个任务编号".to_string())?;
    Ok(Cli::Client(ClientCommand::Remove { id, delete_file }))
}

fn parse_limit_command(parser: &mut lexopt::Parser, json: &mut bool) -> Result<Cli, String> {
    let mut limit: Option<u64> = None;
    while let Some(arg) = parser.next().map_err(|e| e.to_string())? {
        match arg {
            Long("json") => *json = true,
            Long("help") | Short('h') => return Ok(Cli::Help),
            Value(value) => {
                if limit.is_some() {
                    return Err("多余的参数".to_string());
                }
                let text = text_of(value, "限速")?;
                limit = Some(parse_limit(&text)?);
            }
            Long(flag) => return Err(format!("未知的选项：--{flag}")),
            Short(flag) => return Err(format!("未知的选项：-{flag}")),
        }
    }
    let limit = limit.ok_or_else(|| "limit 需要一个速度值或 off".to_string())?;
    Ok(Cli::Client(ClientCommand::Limit(limit)))
}

fn parse_tune(parser: &mut lexopt::Parser, json: &mut bool) -> Result<Cli, String> {
    let mut id: Option<u64> = None;
    let mut speed_limit: Option<u64> = None;
    let mut connections: Option<u8> = None;
    while let Some(arg) = parser.next().map_err(|e| e.to_string())? {
        match arg {
            Long("json") => *json = true,
            Long("help") | Short('h') => return Ok(Cli::Help),
            Long("limit") | Short('l') => {
                speed_limit = Some(parse_limit(&text_of(value_of(parser)?, "限速")?)?);
            }
            Long("connections") | Short('c') => {
                connections = Some(parse_connections(&text_of(value_of(parser)?, "连接数")?)?);
            }
            Value(value) => {
                if id.is_some() {
                    return Err("多余的参数".to_string());
                }
                id = Some(parse_id(&text_of(value, "任务编号")?)?);
            }
            Long(flag) => return Err(format!("未知的选项：--{flag}")),
            Short(flag) => return Err(format!("未知的选项：-{flag}")),
        }
    }
    let id = id.ok_or_else(|| "tune 需要一个任务编号".to_string())?;
    if speed_limit.is_none() && connections.is_none() {
        return Err("tune 需要 --limit 或 --connections".to_string());
    }
    Ok(Cli::Client(ClientCommand::Tune {
        id,
        speed_limit,
        connections,
    }))
}
