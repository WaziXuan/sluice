//! Runs a plugin on a link in a process of its own and does its requests for it,
//! after checking each against the approved sites.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, LOCATION};
use reqwest::{Client, Method};
use serde::Deserialize;
use serde_json::{Value, json};
use sluice_core::{Error, ErrorKind, RequestSpec, Resolved, ResolvedFile, Result};
use sluice_http::clean_file_name;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use url::Url;

use crate::child::Start;
use crate::manifest::{Manifest, Package, bad, plain_text};
use crate::pattern;

/// The argument that turns the service's program into a plugin process.
pub const CHILD_FLAG: &str = "--run-plugin";
const TIME: Duration = Duration::from_secs(60);
const MAX_LINE: usize = 24 * 1024 * 1024;
const MAX_BODY: usize = 16 * 1024 * 1024;
const MAX_REQUESTS: usize = 500;
const AT_ONCE: usize = 6;
const MAX_HOPS: usize = 10;
pub const MAX_STORAGE: usize = 1024 * 1024;
const MAX_FILES: usize = 5000;
/// All links and headers of one answer together; it has to fit into one message.
const MAX_ANSWER: usize = 2 * 1024 * 1024;

pub struct Run {
    pub result: Result<Option<Resolved>>,
    /// The plugin's storage, when it changed something.
    pub storage: Option<BTreeMap<String, String>>,
    /// Sites it was kept from.
    pub refused: BTreeSet<String>,
    pub log: Vec<String>,
}

/// What a run may use.
pub struct Job<'a> {
    pub program: &'a Path,
    pub client: &'a Client,
    pub package: &'a Package,
    pub manifest: &'a Manifest,
    pub sites: &'a [String],
    pub settings: BTreeMap<String, Value>,
    pub storage: BTreeMap<String, String>,
    pub url: &'a str,
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Said {
    Fetch(Ask),
    Log {
        level: String,
        message: String,
    },
    Store {
        key: String,
        value: Option<String>,
    },
    Done {
        res: Value,
    },
    Failed {
        told: bool,
        message: String,
        detail: String,
    },
}

#[derive(Deserialize)]
struct Ask {
    id: u64,
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    redirect: String,
    body: Option<String>,
}

/// One line without its end, or `None` at the end of the input.
async fn line(from: &mut (impl AsyncBufRead + Unpin), buf: &mut Vec<u8>) -> std::io::Result<bool> {
    loop {
        let part = from.fill_buf().await?;
        if part.is_empty() {
            return Ok(false);
        }
        let end = part.iter().position(|b| *b == b'\n');
        let take = end.unwrap_or(part.len());
        if buf.len() + take > MAX_LINE {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        buf.extend_from_slice(&part[..take]);
        from.consume(take + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(true);
        }
    }
}

pub async fn resolve(job: Job<'_>) -> Run {
    let mut run = Run {
        result: Ok(None),
        storage: None,
        refused: BTreeSet::new(),
        log: Vec::new(),
    };
    run.result = match tokio::time::timeout(TIME, drive(&job, &mut run)).await {
        Ok(result) => result,
        Err(_) => Err(Error::new(ErrorKind::Timeout, "插件用时过长，已停止")),
    };
    run
}

async fn drive(job: &Job<'_>, run: &mut Run) -> Result<Option<Resolved>> {
    let broken = || Error::new(ErrorKind::Internal, "插件意外结束");
    let mut command = tokio::process::Command::new(job.program);
    command
        .arg(CHILD_FLAG)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = command
        .spawn()
        .map_err(|_| Error::new(ErrorKind::Internal, "无法启动插件"))?;
    let mut input = child.stdin.take().ok_or_else(broken)?;
    let mut output = BufReader::new(child.stdout.take().ok_or_else(broken)?);

    let m = job.manifest;
    let mut settings: BTreeMap<&str, Value> = m
        .settings
        .iter()
        .map(|s| (s.name.as_str(), s.value.clone()))
        .collect();
    for (name, value) in &job.settings {
        if let Some(slot) = settings.get_mut(name.as_str()) {
            *slot = value.clone();
        }
    }
    let mut entries: Vec<&str> = m.entries(job.url).collect();
    let mut seen = BTreeSet::new();
    entries.retain(|e| seen.insert(*e));
    let start = Start {
        scripts: entries
            .iter()
            .filter_map(|e| Some((e.to_string(), job.package.scripts.get(*e)?.clone())))
            .collect(),
        world: json!({
            "info": {"identity": m.id(), "name": m.name, "author": m.author, "title": m.title,
                "version": m.version},
            "settings": settings, "storage": job.storage,
        })
        .to_string(),
        request: json!({"url": job.url, "rawUrl": job.url, "labels": {}, "extra": null})
            .to_string(),
    };
    let first = serde_json::to_string(&start).map_err(|_| broken())?;
    let sent = input.write_all(format!("{first}\n").as_bytes()).await;
    sent.map_err(|_| broken())?;

    let mut storage = job.storage.clone();
    let mut asked = 0;
    let mut queue = std::collections::VecDeque::new();
    let mut flying = FuturesUnordered::new();
    let mut buf = Vec::new();
    loop {
        while flying.len() < AT_ONCE
            && let Some(ask) = queue.pop_front()
        {
            flying.push(answer(job, ask));
        }
        tokio::select! {
            got = line(&mut output, &mut buf) => {
                if !got.map_err(|_| broken())? {
                    return Err(broken());
                }
                let said = serde_json::from_slice(&buf).map_err(|_| broken())?;
                buf.clear();
                match said {
                    Said::Fetch(ask) => {
                        asked += 1;
                        if asked > MAX_REQUESTS {
                            return Err(bad("插件发出的请求过多，已停止"));
                        }
                        queue.push_back(ask);
                    }
                    Said::Log { level, message } => {
                        if run.log.len() < 1000 {
                            run.log.push(format!("{level}: {message}"));
                        }
                    }
                    Said::Store { key, value } => {
                        match value {
                            Some(value) => _ = storage.insert(key, value),
                            None => _ = storage.remove(&key),
                        }
                        let size: usize = storage.iter().map(|(k, v)| k.len() + v.len()).sum();
                        if size > MAX_STORAGE {
                            return Err(bad("插件保存的数据过多，已停止"));
                        }
                        run.storage = Some(storage.clone());
                    }
                    Said::Done { res } => return found(job, &res),
                    Said::Failed { told, message, detail } => {
                        run.log.push(format!("error: {detail}"));
                        // Only what the plugin meant for the user; other errors can quote
                        // addresses with a sign-in.
                        let shown: String = message
                            .chars()
                            .filter(|c| !c.is_control())
                            .take(300)
                            .collect();
                        return Err(if told && !shown.trim().is_empty() {
                            bad(&shown)
                        } else {
                            Error::new(ErrorKind::Internal, "插件没能解析这个链接")
                        });
                    }
                }
            }
            Some((reply, refused)) = flying.next(), if !flying.is_empty() => {
                run.refused.extend(refused);
                let sent = input.write_all(format!("{reply}\n").as_bytes()).await;
                sent.map_err(|_| broken())?;
            }
        }
    }
}

async fn answer(job: &Job<'_>, ask: Ask) -> (Value, Option<String>) {
    let id = ask.id;
    match fetch(job, ask).await {
        Ok(mut reply) => {
            reply["id"] = json!(id);
            (reply, None)
        }
        Err(Stopped::Refused(site)) => (
            json!({"id": id, "error": format!("{site} is not approved for this plugin")}),
            Some(site),
        ),
        Err(Stopped::Failed(why)) => (json!({"id": id, "error": why}), None),
    }
}

enum Stopped {
    Refused(String),
    Failed(&'static str),
}

/// Never sent: they are the client's own, or would let a script pose as another site.
const CLIENT_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "te",
    "upgrade",
    "expect",
    "accept-encoding",
    "proxy-connection",
    "proxy-authorization",
    "trailer",
];
async fn fetch(job: &Job<'_>, ask: Ask) -> std::result::Result<Value, Stopped> {
    use Stopped::Failed;
    let mut url = Url::parse(&ask.url).map_err(|_| Failed("invalid address"))?;
    let mut method = match ask.method.as_str() {
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS" => {
            Method::from_bytes(ask.method.as_bytes()).map_err(|_| Failed("invalid method"))?
        }
        _ => return Err(Failed("invalid method")),
    };
    let mut headers = HeaderMap::new();
    for (name, value) in &ask.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) && !CLIENT_HEADERS.contains(&name.as_str())
        {
            headers.append(name, value);
        }
    }
    let mut body = match &ask.body {
        Some(b) => Some(STANDARD.decode(b).map_err(|_| Failed("invalid body"))?),
        None => None,
    };
    let mut redirected = false;
    for _ in 0..=MAX_HOPS {
        if !pattern::allowed(job.sites, &url) {
            let site = url.host_str().unwrap_or(url.scheme()).to_string();
            return Err(Stopped::Refused(site));
        }
        let mut request = job.client.request(method.clone(), url.clone());
        // Replaces the client's own User-Agent, where the script sets one.
        request = request.headers(headers.clone());
        if let Some(body) = &body {
            request = request.body(body.clone());
        }
        let response = request.send().await.map_err(|e| {
            if sluice_http::led_home(&e) {
                // The user can still approve this one name.
                return Stopped::Refused(url.host_str().unwrap_or_default().to_string());
            }
            Failed(if e.is_timeout() {
                "the request timed out"
            } else {
                "the request failed"
            })
        })?;
        let status = response.status();
        let next = response
            .headers()
            .get(LOCATION)
            .filter(|_| matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308))
            .and_then(|l| url.join(std::str::from_utf8(l.as_bytes()).ok()?).ok());
        if let Some(next) = next.filter(|_| ask.redirect != "manual") {
            if ask.redirect == "error" {
                return Err(Failed("the request was redirected"));
            }
            if url.scheme() == "https" && next.scheme() != "https" {
                return Err(Failed("redirected to an address without encryption"));
            }
            if next.origin() != url.origin() {
                let private: Vec<HeaderName> = headers
                    .keys()
                    .filter(|name| !sluice_core::headers::travels(name.as_str()))
                    .cloned()
                    .collect();
                for name in private {
                    headers.remove(name);
                }
            }
            let code = status.as_u16();
            if (code == 303 && method != Method::HEAD)
                || (matches!(code, 301 | 302) && method == Method::POST)
            {
                (method, body) = (Method::GET, None);
                headers.remove("content-type");
            }
            (url, redirected) = (next, true);
            continue;
        }
        let shown: Vec<(String, String)> = response
            .headers()
            .iter()
            .map(|(k, v)| (k.to_string(), String::from_utf8_lossy(v.as_bytes()).into()))
            .collect();
        let mut data = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(part) = stream.next().await {
            let part = part.map_err(|_| Failed("the answer broke off"))?;
            if data.len() + part.len() > MAX_BODY {
                return Err(Failed("the answer is too large"));
            }
            data.extend_from_slice(&part);
        }
        return Ok(json!({
            "status": status.as_u16(), "statusText": status.canonical_reason().unwrap_or(""),
            "headers": shown, "url": url.as_str(), "redirected": redirected,
            "body": STANDARD.encode(&data),
        }));
    }
    Err(Failed("redirected too often"))
}

fn folders(path: &str) -> String {
    let parts: Vec<String> = path
        .split(['/', '\\'])
        .filter(|p| !matches!(p.trim(), "" | "." | ".."))
        .map(clean_file_name)
        .take(16)
        .collect();
    parts.join("/")
}

/// Reads `ctx.res`. It comes from the script, so every part is checked.
fn found(job: &Job<'_>, res: &Value) -> Result<Option<Resolved>> {
    if res.is_null() {
        return Ok(None);
    }
    let files = res["files"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if files.is_empty() {
        return Err(bad("插件没有找到可以下载的文件"));
    }
    if files.len() > MAX_FILES {
        return Err(bad("插件给出的文件过多"));
    }
    let mut size = 0;
    let mut out = Vec::new();
    for file in files {
        let request = request(job, &file["req"])?;
        size += request.url.len()
            + request.post.as_ref().map_or(0, |p| p.len() * 4)
            + request
                .headers
                .iter()
                .map(|(k, v)| k.len() + v.len() + 8)
                .sum::<usize>();
        let raw = plain_text(&file["name"]);
        let name = if raw.trim().is_empty() {
            let last = Url::parse(&request.url).ok();
            let last = last.as_ref().and_then(|u| u.path_segments()?.next_back());
            clean_file_name(last.unwrap_or_default())
        } else {
            // A name with folders in it keeps them.
            clean_file_name(raw.rsplit(['/', '\\']).next().unwrap_or(&raw))
        };
        let in_name = raw.rsplit_once(['/', '\\']).map_or("", |(dir, _)| dir);
        let path = folders(&format!("{}/{in_name}", plain_text(&file["path"])));
        size += name.len() + path.len() + 64;
        let bytes = match &file["size"] {
            Value::String(s) => s.trim().parse().ok(),
            v => v
                .as_u64()
                .or_else(|| v.as_f64().filter(|f| *f >= 1.0).map(|f| f as u64)),
        };
        out.push(ResolvedFile {
            name,
            path,
            size: bytes.filter(|n| *n > 0),
            request,
        });
    }
    if size > MAX_ANSWER {
        return Err(bad("插件给出的内容过多"));
    }
    let name = plain_text(&res["name"]);
    let m = job.manifest;
    Ok(Some(Resolved {
        plugin: if m.title.is_empty() {
            &m.name
        } else {
            &m.title
        }
        .clone(),
        name: if name.trim().is_empty() {
            String::new()
        } else {
            clean_file_name(&name)
        },
        files: out,
    }))
}

fn request(job: &Job<'_>, req: &Value) -> Result<RequestSpec> {
    let url = req["url"].as_str().unwrap_or(job.url).trim();
    let parsed = Url::parse(url).ok();
    let ok = parsed.is_some_and(|u| matches!(u.scheme(), "http" | "https" | "ftp"));
    if !ok || url.len() > 16 * 1024 {
        return Err(bad("插件给出的下载地址 Sluice 不支持"));
    }
    let mut spec = RequestSpec::new(url);
    let extra = &req["extra"];
    for (name, value) in extra["header"].as_object().into_iter().flatten() {
        let value = plain_text(value);
        let fits = HeaderName::from_bytes(name.as_bytes()).is_ok()
            && HeaderValue::from_str(&value).is_ok();
        if fits {
            spec.headers.push((name.clone(), value));
        }
    }
    let method = extra["method"].as_str().unwrap_or("GET");
    match method.to_ascii_uppercase().as_str() {
        "GET" | "" => {}
        "POST" => spec.post = Some(plain_text(&extra["body"]).into_bytes()),
        _ => return Err(bad("插件给出的下载方式 Sluice 不支持")),
    }
    Ok(spec)
}
