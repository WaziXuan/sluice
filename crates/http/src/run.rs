//! Multi-connection run: plans the pieces, spawns a worker per connection, saves
//! checkpoints on a timer, and handles cancellation and the final rename.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use reqwest::header::HeaderValue;
use sluice_core::{CheckpointSink, Error, ErrorKind, Job, JobContext, Outcome, Result, TaskId};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::checkpoint::{Checkpoint, FORMAT_VERSION};
use crate::client::{backoff, retry_wait};
use crate::disk;
use crate::name::numbered_names;
use crate::pace::LOOK_EVERY;
use crate::plan::initial_pieces;
use crate::range::{ConnectionLimiter, Failure, Meta, WorkerCtx, attempt_range, sleep_or_cancel};
use crate::single::run_single;
use crate::source::{Mirror, Source, parse_url};
use crate::state::Shared;
use crate::writer::{FlushKind, WriterHandle, WriterThread};

/// Consecutive failures (without progress) a segment tolerates before giving up.
pub(crate) const MAX_RETRIES: u32 = 8;
/// How often a piece may move to a new connection because the old one went quiet.
const MAX_REPLACED: u32 = 3;
/// Checkpoint interval; also flushed when 16 MiB more have arrived.
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(2);
/// How long checkpoints may fail in a row. An older one is still right, it only costs
/// downloading more again after a crash.
const CHECKPOINT_PATIENCE: Duration = Duration::from_secs(60);
const CLAIM_TRIES: u32 = 4;
const CLAIM_WAIT: Duration = Duration::from_millis(250);

/// `mirror` is where the link led when it was probed.
pub(crate) async fn run(
    client: &reqwest::Client,
    job: Job,
    ctx: JobContext,
    mirror: Option<Mirror>,
) -> Result<Outcome> {
    let url = parse_url(&job.request.url)?;
    let source = Arc::new(Source::new(client, url, &job.request));
    let resumable = job.probe.resumable && job.probe.total.is_some_and(|total| total > 0);
    if resumable {
        if let Source::Http(http) = &*source {
            http.use_mirror(mirror);
        }
        run_resumable(source, job, ctx).await
    } else {
        run_single(&source, job, ctx).await
    }
}

#[cfg(windows)]
fn rename_no_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    let src_w: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: both pointers are valid NUL-terminated UTF-16 buffers alive for the call.
    // Flags = 0 means do not replace existing destination files.
    let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), 0) };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn part_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_os_string();
    name.push(".part");
    PathBuf::from(name)
}

pub(crate) fn remote_changed() -> Error {
    Error::new(
        ErrorKind::RemoteChanged,
        "无法继续下载：服务器上的文件已经变了，请重新开始下载",
    )
}

pub(crate) fn cancelled_error() -> Error {
    Error::new(ErrorKind::Cancelled, "下载已取消")
}

pub(crate) fn internal(message: &str) -> Error {
    Error::new(ErrorKind::Internal, message)
}

#[derive(Debug, PartialEq, Eq)]
enum CheckpointFit {
    /// Shape and identity match the probed file; its progress can be resumed.
    Matches,
    /// The remote file is not the one the checkpoint was written for.
    Changed,
    /// The checkpoint does not describe this download well enough to resume from.
    Unusable,
}

/// Compares a saved checkpoint with what the probe observed. Present but different
/// validators (size, ETag, Last-Modified) mean the file changed; a missing validator
/// on either side cannot prove identity and makes the checkpoint unusable.
fn checkpoint_fit(
    checkpoint: &Checkpoint,
    total: u64,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> CheckpointFit {
    if checkpoint.segments.is_empty() {
        // It only says that `.part` is ours; there is nothing to mix.
        return CheckpointFit::Unusable;
    }
    match checkpoint.total {
        Some(saved) if saved != total => return CheckpointFit::Changed,
        Some(_) => {}
        None => return CheckpointFit::Unusable,
    }
    for (saved, current) in [
        (checkpoint.etag.as_deref(), etag),
        (checkpoint.last_modified.as_deref(), last_modified),
    ] {
        match (saved, current) {
            (Some(saved), Some(current)) if saved != current => return CheckpointFit::Changed,
            (Some(_), None) | (None, Some(_)) => return CheckpointFit::Unusable,
            _ => {}
        }
    }
    CheckpointFit::Matches
}

/// Whether `.part` can be continued. False means that it is gone or was cut short, so
/// that the download starts over. When it only cannot be reached now, as with a drive
/// that is not connected yet, that is an error and the saved progress stays.
fn part_is_there(part: &Path, parent: &Path, total: u64, has_progress: bool) -> Result<bool> {
    let missing = match std::fs::metadata(part) {
        // Extending a truncated file with zeros while keeping old `done` offsets
        // would corrupt the output file.
        Ok(meta) => return Ok(meta.len() == total),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    if !has_progress || (missing && (parent.as_os_str().is_empty() || parent.is_dir())) {
        return Ok(false);
    }
    Err(Error::new(
        ErrorKind::Io,
        format!(
            "无法打开下载文件夹 {}：请确认磁盘已连接，文件夹还在",
            parent.display()
        ),
    ))
}

/// Records that `.part` belongs to this task. Another program may hold the task file
/// for a moment, so it tries for a second before giving up.
pub(crate) async fn claim_part(ctx: &JobContext, id: TaskId, total: Option<u64>) -> Result<()> {
    let marker = serde_json::json!({
        "version": FORMAT_VERSION,
        "owned": true,
        "total": total,
    });
    let mut tries = 0;
    loop {
        let (sink, marker) = (Arc::clone(&ctx.checkpoints), marker.clone());
        let saved = tokio::task::spawn_blocking(move || sink.save(id, marker))
            .await
            .map_err(|_| internal("无法保存下载状态"))?;
        match saved {
            Err(e) if e.kind == ErrorKind::Io && tries < CLAIM_TRIES => tries += 1,
            saved => return saved,
        }
        if sleep_or_cancel(CLAIM_WAIT, &ctx.cancel).await {
            return Err(cancelled_error());
        }
    }
}

async fn run_resumable(source: Arc<Source>, job: Job, mut ctx: JobContext) -> Result<Outcome> {
    let total = job
        .probe
        .total
        .ok_or_else(|| internal("无法下载：缺少文件大小"))?;
    let part = part_path(&job.target);
    let parent = job
        .target
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();

    // Validate an existing checkpoint against what the probe just saw. A mismatch
    // means the remote file changed; never splice two files together. A checkpoint
    // whose shape we cannot trust is ignored and the download starts over.
    let resumed = match job.checkpoint.as_ref().and_then(Checkpoint::from_value) {
        Some(checkpoint) => match checkpoint_fit(
            &checkpoint,
            total,
            job.probe.etag.as_deref(),
            job.probe.last_modified.as_deref(),
        ) {
            CheckpointFit::Matches => match checkpoint.pieces(total) {
                Some(pieces) => {
                    let has_progress = pieces.iter().any(|p| p.done > 0);
                    let (part, parent) = (part.clone(), parent.clone());
                    let there = tokio::task::spawn_blocking(move || {
                        part_is_there(&part, &parent, total, has_progress)
                    })
                    .await
                    .map_err(|_| internal("无法准备下载文件"))??;
                    there.then_some(pieces)
                }
                None => None,
            },
            CheckpointFit::Changed => return Err(remote_changed()),
            CheckpointFit::Unusable => None,
        },
        None => None,
    };

    let connections = job.connections.clamp(1, 32);
    let was_resumed = resumed.is_some();
    let pieces = match resumed {
        Some(pieces) => pieces,
        None => initial_pieces(total, connections),
    };
    let done_before: u64 = pieces.iter().map(|p| p.done).sum();
    disk::ensure_space(&parent, total.saturating_sub(done_before))?;

    let had_checkpoint = job.checkpoint.is_some();
    let is_fresh_part = !was_resumed && !had_checkpoint;
    if !was_resumed && had_checkpoint {
        // Replace stale/unusable checkpoint with an ownership-only marker BEFORE
        // resizing `.part`. Propagate failure so we never extend `.part` with
        // zeros under a live stale checkpoint, while preserving ownership across
        // crashes.
        claim_part(&ctx, job.id, Some(total)).await?;
    }

    let in_pieces = pieces.len() > 1;
    let file = tokio::task::spawn_blocking({
        let parent = parent.clone();
        let part = part.clone();
        move || -> Result<std::fs::File> {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(&parent)?;
            }
            let mut opts = std::fs::OpenOptions::new();
            opts.read(true).write(true);
            if is_fresh_part {
                // Atomically claim a new `.part` so we never overwrite a foreign file
                // created between name selection and engine start.
                opts.create_new(true);
            } else {
                opts.create(true).truncate(false);
            }
            let file = opts.open(&part)?;
            if in_pieces {
                crate::disk::set_sparse(&file, true);
            }
            if file.metadata()?.len() != total
                && let Err(err) = file.set_len(total)
            {
                drop(file);
                if is_fresh_part {
                    let _ = std::fs::remove_file(&part);
                }
                return Err(err.into());
            }
            Ok(file)
        }
    })
    .await
    .map_err(|_| internal("无法准备下载文件"))??;

    // Record ownership right after creating a fresh `.part` so retries after a
    // crash before the first periodic checkpoint can reuse our own file.
    // Propagate failure and remove the file we just created so we never leave
    // an unowned `.part` behind.
    if is_fresh_part && let Err(err) = claim_part(&ctx, job.id, Some(total)).await {
        let _ = std::fs::remove_file(&part);
        return Err(err);
    }

    let shared = Arc::new(Shared::new(pieces, Some(total), ctx.progress.clone()));
    let mut worker_count = shared.piece_count().min(connections as usize).max(1);
    let limit = Arc::new(ConnectionLimiter::new(connections as usize));
    // If-Range never matches a weak ETag (RFC 9110 13.1.5): the server would send the
    // whole file. The ETag of each answer is compared instead.
    let weak_etag = job.probe.etag.clone().filter(|etag| etag.starts_with("W/"));
    let meta = Meta {
        total,
        if_range: job
            .probe
            .etag
            .as_deref()
            .or(job.probe.last_modified.as_deref())
            .filter(|_| weak_etag.is_none())
            .and_then(|value| HeaderValue::from_str(value).ok()),
        weak_etag,
        content_type: job.probe.content_type.clone(),
        target: job.target.clone(),
    };
    let worker_ctx = WorkerCtx {
        cancel: CancellationToken::new(),
        limiter: Arc::clone(&ctx.limiter),
    };
    let mut writer = WriterThread::spawn(file, Arc::clone(&shared))?;
    let handle = writer.handle();

    let mut workers = JoinSet::new();
    let add_worker = {
        let shared = Arc::clone(&shared);
        let handle = handle.clone();
        let limit = Arc::clone(&limit);
        let worker_ctx = worker_ctx.clone();
        move |workers: &mut JoinSet<Result<()>>| {
            workers.spawn(worker(
                Arc::clone(&source),
                Arc::clone(&shared),
                handle.clone(),
                Arc::clone(&limit),
                meta.clone(),
                worker_ctx.clone(),
            ));
        }
    };
    for _ in 0..worker_count {
        add_worker(&mut workers);
    }
    let mut connections_open = true;

    let speeds = async {
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            shared.look_at_speeds();
        }
    };
    tokio::pin!(speeds);

    let mut error: Option<Error> = None;
    let mut stopping = false;
    let mut unsaved_since: Option<Instant> = None;
    loop {
        if workers.is_empty() {
            break;
        }
        tokio::select! {
            biased;
            _ = ctx.cancel.cancelled(), if !stopping => {
                stopping = true;
                worker_ctx.cancel.cancel();
                error = Some(cancelled_error());
            }
            changed = ctx.connections.changed(), if !stopping && connections_open => {
                connections_open = changed.is_ok();
                let wanted = usize::from((*ctx.connections.borrow_and_update()).clamp(1, 32));
                limit.set(wanted);
                // Spare workers just wait for a slot; new ones split the largest piece.
                while worker_count < wanted {
                    worker_count += 1;
                    add_worker(&mut workers);
                }
            }
            // Re-armed after every save, so a checkpoint lands every 2 s even when a
            // slow connection delivered nothing in that window; a fast connection
            // also triggers one every 16 MiB.
            _ = shared.wait_checkpoint(CHECKPOINT_INTERVAL), if !stopping => {
                limit.recover(shared.done_total());
                let saved = save_checkpoint(
                    &handle, &shared, job.id, &ctx.checkpoints,
                    job.probe.etag.clone(), job.probe.last_modified.clone(), Some(total),
                ).await;
                let failed = match saved {
                    Ok(Ok(())) => {
                        unsaved_since = None;
                        None
                    }
                    Ok(Err(e)) => {
                        let since = *unsaved_since.get_or_insert_with(Instant::now);
                        (since.elapsed() >= CHECKPOINT_PATIENCE).then_some(e)
                    }
                    Err(e) => Some(e),
                };
                if let Some(e) = failed {
                    stopping = true;
                    worker_ctx.cancel.cancel();
                    error = Some(e);
                }
            }
            // Never ends; lives as long as the loop.
            () = &mut speeds => {}
            joined = workers.join_next(), if !workers.is_empty() => {
                match joined {
                    Some(Ok(Ok(()))) => {}
                    Some(Ok(Err(e))) => {
                        if error.is_none() {
                            error = Some(e);
                        }
                        if !stopping {
                            stopping = true;
                            worker_ctx.cancel.cancel();
                        }
                    }
                    Some(Err(join_error)) => {
                        if error.is_none() {
                            error = Some(if join_error.is_panic() {
                                internal("无法下载：下载任务意外终止")
                            } else {
                                cancelled_error()
                            });
                        }
                        if !stopping {
                            stopping = true;
                            worker_ctx.cancel.cancel();
                        }
                    }
                    None => {}
                }
            }
            else => break,
        }
    }
    // Draining the join set keeps tasks from lingering after the loop.
    while let Some(joined) = workers.join_next().await {
        if let Ok(Err(e)) = joined
            && error.is_none()
        {
            error = Some(e);
        }
    }

    if let Some(error) = error {
        if error.kind == ErrorKind::Cancelled {
            // Stop within the 2 s budget: flush what was written, save the checkpoint.
            if let Ok(segments) = handle.flush(FlushKind::SyncData).await {
                shared.reset_checkpoint_counter();
                let checkpoint = Checkpoint {
                    version: FORMAT_VERSION,
                    etag: job.probe.etag.clone(),
                    last_modified: job.probe.last_modified.clone(),
                    total: Some(total),
                    segments,
                };
                let sink = Arc::clone(&ctx.checkpoints);
                let id = job.id;
                let value = checkpoint.to_value();
                let _ = tokio::task::spawn_blocking(move || sink.save(id, value)).await;
            }
        }
        writer.shutdown().await;
        return Err(error);
    }

    if !shared.all_finished() || shared.done_total() != total {
        writer.shutdown().await;
        return Err(internal("无法下载：分段没有全部完成"));
    }
    handle.flush(FlushKind::SyncAll).await?;
    writer.shutdown().await;
    let final_path = place_finished(&part, &job.target)?;
    Ok(Outcome {
        path: final_path,
        bytes: total,
    })
}

/// The outer error means that the data itself could not be written.
async fn save_checkpoint(
    handle: &WriterHandle,
    shared: &Shared,
    id: TaskId,
    sink: &Arc<dyn CheckpointSink>,
    etag: Option<String>,
    last_modified: Option<String>,
    total: Option<u64>,
) -> Result<Result<()>> {
    let segments = handle.flush(FlushKind::SyncData).await?;
    shared.reset_checkpoint_counter();
    let checkpoint = Checkpoint {
        version: FORMAT_VERSION,
        etag,
        last_modified,
        total,
        segments,
    };
    let sink = Arc::clone(sink);
    let value = checkpoint.to_value();
    tokio::task::spawn_blocking(move || sink.save(id, value))
        .await
        .map_err(|_| internal("无法保存下载进度"))
}

async fn worker(
    source: Arc<Source>,
    shared: Arc<Shared>,
    writer: WriterHandle,
    limit: Arc<ConnectionLimiter>,
    meta: Meta,
    ctx: WorkerCtx,
) -> Result<()> {
    loop {
        if ctx.cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        let index = match shared.claim() {
            Some(index) => index,
            None => {
                if shared.all_finished() {
                    return Ok(());
                }
                if shared.split_largest().is_some() {
                    continue;
                }
                shared.wait_for_work(&ctx.cancel).await?;
                continue;
            }
        };
        let result = run_piece(&source, &shared, &writer, &limit, &meta, &ctx, index).await;
        if let Err(error) = result {
            shared.release(index);
            return Err(error);
        }
    }
}

async fn run_piece(
    source: &Source,
    shared: &Shared,
    writer: &WriterHandle,
    limit: &ConnectionLimiter,
    meta: &Meta,
    ctx: &WorkerCtx,
    index: usize,
) -> Result<()> {
    let mut failures = 0u32;
    let mut refusals = 0u32;
    let first_slot = shared.next_range(index).map_or(0, |(pos, _)| pos);
    let mut last_slot = first_slot;
    loop {
        if ctx.cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        let Some((pos, end)) = shared.next_range(index) else {
            return Ok(());
        };
        if pos >= end {
            return Ok(());
        }
        // After a few tries the server is simply slow: wait for the full timeout then.
        let replaceable = failures < MAX_REPLACED;
        let outcome = attempt_range(
            source,
            shared,
            writer,
            limit,
            meta,
            ctx,
            index,
            pos,
            end,
            replaceable,
        )
        .await;
        let now_slot = shared
            .next_range(index)
            .map_or(shared.end(index), |(next, _)| next);
        let progressed = now_slot > last_slot;
        last_slot = now_slot;

        match outcome {
            Ok(()) => {
                if shared.next_range(index).is_none() {
                    return Ok(());
                }
                if progressed {
                    failures = 0;
                } else {
                    failures += 1;
                }
                if failures > MAX_RETRIES {
                    return Err(Error::new(
                        ErrorKind::Network,
                        "无法下载：连接多次中断，请检查网络后重试",
                    ));
                }
                if sleep_or_cancel(backoff(failures.saturating_sub(1)), &ctx.cancel).await {
                    return Err(cancelled_error());
                }
            }
            Err(Failure::Cancelled) => return Err(cancelled_error()),
            Err(Failure::Fatal(error)) => return Err(error),
            Err(Failure::Refused(error)) => {
                if limit.refused() {
                    return Err(error);
                }
                refusals = if progressed { 0 } else { refusals + 1 };
                if sleep_or_cancel(backoff(refusals), &ctx.cancel).await {
                    return Err(cancelled_error());
                }
            }
            Err(Failure::Retry {
                err,
                reduce,
                retry_after,
            }) => {
                // 429/503/refused connections shrink the pool instead of counting
                // against the per-segment retry budget.
                let adapted = reduce && limit.shrink();
                if progressed {
                    failures = 0;
                } else if !adapted {
                    failures += 1;
                }
                if failures > MAX_RETRIES {
                    return Err(err);
                }
                let wait = retry_wait(retry_after, failures.saturating_sub(1));
                if sleep_or_cancel(wait, &ctx.cancel).await {
                    return Err(cancelled_error());
                }
            }
        }
    }
}

/// Moves the finished `.part` to the target name without ever replacing an existing
/// file: if the target exists, `name (2).ext` is used instead.
pub(crate) fn place_finished(part: &Path, target: &Path) -> Result<PathBuf> {
    // The service tries again and logs it: some drives have no place for the mark.
    let _ = sluice_core::motw::mark(part);
    let dir = target.parent().map(Path::to_path_buf).unwrap_or_default();
    let base = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("download");
    let part_name = part.file_name().and_then(|name| name.to_str());
    for candidate_name in numbered_names(base) {
        if Some(candidate_name.as_str()) == part_name {
            continue;
        }
        let candidate = if dir.as_os_str().is_empty() {
            PathBuf::from(&candidate_name)
        } else {
            dir.join(&candidate_name)
        };
        match std::fs::hard_link(part, &candidate) {
            Ok(()) => {
                let _ = std::fs::remove_file(part);
                return Ok(candidate);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                // Cross-volume or no hard-link support: refuse to overwrite on Windows
                // by attempting non-replacing rename (`MoveFileExW` without REPLACE_EXISTING).
                #[cfg(windows)]
                {
                    match rename_no_replace(part, &candidate) {
                        Ok(()) => return Ok(candidate),
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                        Err(error) => return Err(error.into()),
                    }
                }
                #[cfg(not(windows))]
                {
                    if candidate.exists() {
                        continue;
                    }
                    match std::fs::rename(part, &candidate) {
                        Ok(()) => return Ok(candidate),
                        Err(error) => return Err(error.into()),
                    }
                }
            }
        }
    }
    Err(internal("无法保存文件：找不到可用的文件名"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ownership_marker_never_means_the_file_changed() {
        let marker = serde_json::json!({"version": FORMAT_VERSION, "owned": true, "total": 10});
        let marker = Checkpoint::from_value(&marker).expect("parses");
        for total in [10, 11] {
            assert_eq!(
                checkpoint_fit(&marker, total, Some("\"v2\""), None),
                CheckpointFit::Unusable
            );
        }
    }
}
