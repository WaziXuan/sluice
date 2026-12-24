//! Single-connection sequential download for files that cannot be resumed or whose
//! size is unknown. A disconnect restarts the body from byte zero.

use std::{path::Path, sync::Arc};

use sluice_core::{Error, ErrorKind, Job, JobContext, Outcome, Result};

use crate::checkpoint::{Checkpoint, FORMAT_VERSION};
use crate::client::{backoff, retry_after, status_error};
use crate::disk;
use crate::probe::parse_content_range;
use crate::range::{Failure, classify_write_error, sleep_or_cancel};
use crate::run::{
    MAX_RETRIES, cancelled_error, internal, part_path, place_finished, remote_changed,
};
use crate::source::{Body, HttpSource, Source, login_page};
use crate::state::Shared;
use crate::writer::{FlushKind, WriterThread};

/// Single connection, sequential writes. Used when ranges are unavailable or the
/// size is unknown; a disconnect restarts from the beginning.
pub(crate) async fn run_single(source: &Source, job: Job, ctx: JobContext) -> Result<Outcome> {
    let total_hint = job.probe.total;
    let part = part_path(&job.target);
    let parent = job
        .target
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    disk::ensure_space(&parent, total_hint.unwrap_or(0))?;

    let had_checkpoint = job.checkpoint.is_some();
    let file = tokio::task::spawn_blocking({
        let parent = parent.clone();
        let part = part.clone();
        move || -> Result<std::fs::File> {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(&parent)?;
            }
            let mut opts = std::fs::OpenOptions::new();
            opts.read(true).write(true);
            if had_checkpoint {
                opts.create(true).truncate(true);
            } else {
                opts.create_new(true);
            }
            let file = opts.open(&part)?;
            Ok(file)
        }
    })
    .await
    .map_err(|_| internal("无法准备下载文件"))??;

    // Record ownership right after creating `.part` so a retry/resume after a
    // failure knows this task owns the file.
    if !had_checkpoint {
        let marker = serde_json::json!({
            "version": FORMAT_VERSION,
            "owned": true,
            "total": total_hint,
        });
        let sink = Arc::clone(&ctx.checkpoints);
        let id = job.id;
        let saved = tokio::task::spawn_blocking(move || sink.save(id, marker))
            .await
            .map_err(|_| internal("无法保存下载状态"))?;
        if let Err(err) = saved {
            let _ = std::fs::remove_file(&part);
            return Err(err);
        }
    }

    let shared = Arc::new(Shared::new(Vec::new(), total_hint, ctx.progress.clone()));
    let mut writer = WriterThread::spawn(file, Arc::clone(&shared))?;
    let handle = writer.handle();

    let mut failures = 0u32;
    let result = loop {
        if ctx.cancel.is_cancelled() {
            break Err(cancelled_error());
        }
        if let Err(error) = handle.truncate(0).await {
            break Err(error);
        }
        let expect = TargetExpect {
            total: total_hint,
            content_type: job.probe.content_type.as_deref(),
            target: &job.target,
        };
        let attempt = single_attempt(source, &shared, &handle, expect, &ctx).await;
        match attempt {
            Ok(Attempt::Complete { bytes }) => break Ok(bytes),
            Ok(Attempt::Interrupted) => {
                // A single-connection download restarts from zero, so bytes from an
                // interrupted attempt are not progress towards the same attempt.
                failures += 1;
                if failures > MAX_RETRIES {
                    break Err(Error::new(
                        ErrorKind::Network,
                        "无法下载：连接多次中断，请检查网络后重试",
                    ));
                }
                if sleep_or_cancel(backoff(failures.saturating_sub(1)), &ctx.cancel).await {
                    break Err(cancelled_error());
                }
            }
            Err(Failure::Cancelled) => break Err(cancelled_error()),
            Err(Failure::Fatal(error) | Failure::Refused(error)) => break Err(error),
            Err(Failure::Retry {
                err, retry_after, ..
            }) => {
                failures += 1;
                if failures > MAX_RETRIES {
                    break Err(err);
                }
                let wait = retry_after.unwrap_or_else(|| backoff(failures.saturating_sub(1)));
                if sleep_or_cancel(wait, &ctx.cancel).await {
                    break Err(cancelled_error());
                }
            }
        }
    };

    match result {
        Ok(bytes) => {
            if let Some(hint) = total_hint
                && bytes != hint
            {
                writer.shutdown().await;
                return Err(remote_changed());
            }
            handle.flush(FlushKind::SyncAll).await?;
            writer.shutdown().await;
            let final_path = place_finished(&part, &job.target)?;
            Ok(Outcome {
                path: final_path,
                bytes,
            })
        }
        Err(error) => {
            if error.kind == ErrorKind::Cancelled && handle.flush(FlushKind::SyncData).await.is_ok()
            {
                let checkpoint = Checkpoint {
                    version: FORMAT_VERSION,
                    etag: job.probe.etag.clone(),
                    last_modified: job.probe.last_modified.clone(),
                    total: total_hint,
                    segments: Vec::new(),
                };
                let _ = ctx.checkpoints.save(job.id, checkpoint.to_value());
            }
            writer.shutdown().await;
            Err(error)
        }
    }
}

/// True when a server replies with an HTML page (e.g. a login wall) for a task
/// whose probe reported a non-HTML file type or whose target has a non-HTML extension.
pub(crate) fn unexpected_html_for_target(
    expected_content_type: Option<&str>,
    target: Option<&Path>,
    response_headers: &reqwest::header::HeaderMap,
) -> bool {
    let Some(actual) = response_headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let actual = actual
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if actual != "text/html" && actual != "application/xhtml+xml" {
        return false;
    }
    if let Some(expected) = expected_content_type {
        let expected = expected
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !expected.is_empty() && expected != "text/html" && expected != "application/xhtml+xml" {
            return true;
        }
    }
    if let Some(ext) = target
        .and_then(Path::extension)
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
    {
        return matches!(
            ext.as_str(),
            "zip"
                | "rar"
                | "7z"
                | "tar"
                | "gz"
                | "bz2"
                | "xz"
                | "exe"
                | "msi"
                | "iso"
                | "dmg"
                | "apk"
                | "pdf"
                | "doc"
                | "docx"
                | "xls"
                | "xlsx"
                | "ppt"
                | "pptx"
                | "csv"
                | "json"
                | "xml"
                | "mp4"
                | "mkv"
                | "avi"
                | "mov"
                | "webm"
                | "flv"
                | "ts"
                | "m4s"
                | "mp3"
                | "flac"
                | "wav"
                | "m4a"
                | "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "gif"
                | "dll"
                | "pdb"
                | "wasm"
                | "bin"
        );
    }
    false
}

struct TargetExpect<'a> {
    total: Option<u64>,
    content_type: Option<&'a str>,
    target: &'a Path,
}

/// Outcome of one single-connection attempt before it ended.
enum Attempt {
    Complete { bytes: u64 },
    Interrupted,
}

/// Opens the whole file over HTTP; also returns its length when the server says so.
async fn open_whole(
    http: &HttpSource,
    expect: &TargetExpect<'_>,
) -> std::result::Result<(Body, Option<u64>), Failure> {
    // Without ranges nothing shows whether an address used before still gives the file.
    let (response, _) = http.ask_link(None, None).await?;
    let status = response.status().as_u16();
    let headers = response.headers();
    match status {
        200..=299 => {}
        429 | 500..=599 => {
            return Err(Failure::Retry {
                err: status_error(status),
                reduce: false,
                retry_after: retry_after(headers),
            });
        }
        other => return Err(Failure::Fatal(status_error(other))),
    }
    if unexpected_html_for_target(expect.content_type, Some(expect.target), headers) {
        return Err(Failure::Fatal(login_page()));
    }
    // A partial answer we never asked for is not safe to treat as the file.
    if let Some(value) = headers
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
    {
        let valid = match (parse_content_range(value), expect.total) {
            (Some(range), Some(hint)) => {
                range.start == 0 && range.total == Some(hint) && range.end + 1 == hint
            }
            (Some(range), None) => range.start == 0 && range.total == Some(range.end + 1),
            _ => false,
        };
        if !valid {
            return Err(Failure::Fatal(remote_changed()));
        }
    }
    let length = response.content_length();
    if let (Some(hint), Some(length)) = (expect.total, length)
        && hint != length
    {
        return Err(Failure::Fatal(remote_changed()));
    }
    Ok((Body::Http(response), length))
}

async fn single_attempt(
    source: &Source,
    shared: &Shared,
    writer: &crate::writer::WriterHandle,
    expect: TargetExpect<'_>,
    ctx: &JobContext,
) -> std::result::Result<Attempt, Failure> {
    let total_hint = expect.total;
    let open = async {
        match source {
            Source::Http(http) => open_whole(http, &expect).await,
            Source::Ftp(url) => Ok((
                Body::Ftp(Box::new(crate::ftp::open(url, 0).await?)),
                total_hint,
            )),
        }
    };
    let (mut body, length) = tokio::select! {
        biased;
        _ = ctx.cancel.cancelled() => return Err(Failure::Cancelled),
        opened = open => opened?,
    };
    let total = length.or(total_hint);

    let mut written = 0u64;
    let mut since_publish = 0u64;
    loop {
        if ctx.cancel.is_cancelled() {
            return Err(Failure::Cancelled);
        }
        let chunk = tokio::select! {
            biased;
            _ = ctx.cancel.cancelled() => return Err(Failure::Cancelled),
            chunk = body.chunk() => chunk?,
        };
        match chunk {
            Some(bytes) => {
                if bytes.is_empty() {
                    continue;
                }
                if let Some(total) = total
                    && written.saturating_add(bytes.len() as u64) > total
                {
                    return Err(Failure::Fatal(remote_changed()));
                }
                let len = bytes.len() as u64;
                tokio::select! {
                    biased;
                    _ = ctx.cancel.cancelled() => return Err(Failure::Cancelled),
                    _ = ctx.limiter.acquire(len) => {}
                }
                writer
                    .write(None, written, bytes, &ctx.cancel)
                    .await
                    .map_err(classify_write_error)?;
                written += len;
                since_publish += len;
                if since_publish >= 64 * 1024 {
                    shared.publish_single(written, total);
                    since_publish = 0;
                }
            }
            None => {
                shared.publish_single(written, total);
                if let Some(total) = total
                    && written != total
                {
                    return Ok(Attempt::Interrupted);
                }
                return Ok(Attempt::Complete { bytes: written });
            }
        }
    }
}
