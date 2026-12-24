//! One range: takes a connection slot, opens the source at the right place and
//! streams the body into the writer thread.
//! Classifies failures as retry, fatal or cancelled.

use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use bytes::BytesMut;
use reqwest::header::HeaderValue;
use sluice_core::{Error, ErrorKind, RateLimiter, Regrow, Result};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::client::map_request_error;
use crate::run::cancelled_error;
use crate::source::Source;
use crate::state::Shared;
use crate::writer::WriterHandle;

/// Why one range attempt did not finish its range.
pub(crate) enum Failure {
    Cancelled,
    Fatal(Error),
    /// The server does not want this connection. Either it allows no more of them, or the
    /// link is no longer valid; only whether others still get data can tell.
    Refused(Error),
    Retry {
        err: Error,
        reduce: bool,
        retry_after: Option<Duration>,
    },
}

/// A connection that delivers nothing for this long is replaced, if other connections
/// have run out of work: one stuck piece must not hold up a finished file.
const STALL: Duration = Duration::from_secs(5);
const WRITE_BATCH: usize = 128 * 1024;
/// Far apart, small writes keep a hard disk busy with moving its head.
const MAX_WRITE_BATCH: usize = 1024 * 1024;
const MAX_BATCH_DELAY: Duration = Duration::from_millis(25);
/// So long may every connection be refused after some have worked: a server can count one
/// that has just ended for a moment longer.
const REFUSED_AFTER_WORK: Duration = Duration::from_secs(2);
/// The same while none has worked yet, but some are still waiting for an answer.
const REFUSED_AT_START: Duration = Duration::from_millis(500);

/// The connection budget for range requests; shrinks when the server pushes back, grows
/// again afterwards and follows the user's choice while the download runs.
pub(crate) struct ConnectionLimiter {
    allowed: std::sync::atomic::AtomicUsize,
    active: std::sync::atomic::AtomicUsize,
    notify: Notify,
    regrow: Regrow,
    work: Mutex<Work>,
}

/// Which connections get data.
#[derive(Default)]
struct Work {
    delivering: usize,
    worked: bool,
    /// Since when all connections are refused.
    refused: Option<tokio::time::Instant>,
}

impl ConnectionLimiter {
    pub(crate) fn new(allowed: usize) -> Self {
        Self {
            allowed: std::sync::atomic::AtomicUsize::new(allowed.max(1)),
            active: std::sync::atomic::AtomicUsize::new(0),
            notify: Notify::new(),
            regrow: Regrow::new(allowed.max(1)),
            work: Mutex::default(),
        }
    }

    fn work(&self) -> MutexGuard<'_, Work> {
        self.work.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The server accepted a connection, which delivers until the result is dropped.
    fn delivering(&self) -> Delivering<'_> {
        let mut work = self.work();
        work.delivering += 1;
        work.worked = true;
        work.refused = None;
        Delivering(self)
    }

    /// The server refused a connection. `true` when that is final: nobody else gets data.
    /// Otherwise the others go on, and this one waits until there is room.
    pub(crate) fn refused(&self) -> bool {
        use std::sync::atomic::Ordering;
        let (delivering, last) = {
            let mut work = self.work();
            if work.delivering > 0 {
                (work.delivering, false)
            } else {
                let since = *work.refused.get_or_insert_with(tokio::time::Instant::now);
                let patience = match work.worked {
                    true => REFUSED_AFTER_WORK,
                    false if self.active.load(Ordering::Acquire) > 0 => REFUSED_AT_START,
                    false => Duration::ZERO,
                };
                (0, since.elapsed() >= patience)
            }
        };
        self.shrink_to(delivering);
        last
    }

    /// The user changed the number of connections.
    pub(crate) fn set(&self, allowed: usize) {
        self.regrow.want(allowed.max(1));
        self.allowed
            .store(allowed.max(1), std::sync::atomic::Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Allows more connections again when data has been arriving for a while.
    pub(crate) fn recover(&self, done: u64) {
        use std::sync::atomic::Ordering;
        let now = self.allowed.load(Ordering::Acquire);
        if let Some(more) = self.regrow.next(now, done)
            && self
                .allowed
                .compare_exchange(now, more, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            self.notify.notify_waiters();
        }
    }

    /// Lowers the allowed parallelism by one, never below one. Returns `true` when
    /// the limit actually changed, so a server pushing back adapts the pool instead
    /// of failing the task.
    pub(crate) fn shrink(&self) -> bool {
        self.shrink_to(1)
    }

    fn shrink_to(&self, least: usize) -> bool {
        use std::sync::atomic::Ordering;
        self.regrow.refused();
        let mut current = self.allowed.load(Ordering::Acquire);
        loop {
            if current <= least.max(1) {
                return false;
            }
            let next = current - 1;
            match self.allowed.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.notify.notify_waiters();
                    return true;
                }
                Err(actual) => current = actual,
            }
        }
    }

    pub(crate) async fn acquire(&self, cancel: &CancellationToken) -> Result<ConnectionPermit<'_>> {
        use std::sync::atomic::Ordering;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let active = self.active.load(Ordering::Acquire);
            let allowed = self.allowed.load(Ordering::Acquire);
            if active < allowed {
                if self
                    .active
                    .compare_exchange(active, active + 1, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    return Ok(ConnectionPermit {
                        limiter: self,
                        held: true,
                    });
                }
                continue;
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(cancelled_error()),
                _ = &mut notified => {}
            }
        }
    }
}

struct Delivering<'a>(&'a ConnectionLimiter);

impl Drop for Delivering<'_> {
    fn drop(&mut self) {
        self.0.work().delivering -= 1;
    }
}

pub(crate) struct ConnectionPermit<'a> {
    limiter: &'a ConnectionLimiter,
    held: bool,
}

impl ConnectionPermit<'_> {
    /// Gives the slot up when more connections run than are now allowed.
    fn give_up_if_too_many(&mut self) -> bool {
        use std::sync::atomic::Ordering;
        let allowed = self.limiter.allowed.load(Ordering::Acquire);
        let gave_up = self
            .limiter
            .active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active > allowed).then_some(active.saturating_sub(1))
            })
            .is_ok();
        self.held = !gave_up;
        gave_up
    }
}

impl Drop for ConnectionPermit<'_> {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        if self.held {
            self.limiter.active.fetch_sub(1, Ordering::AcqRel);
            self.limiter.notify.notify_waiters();
        }
    }
}

#[derive(Clone)]
pub(crate) struct Meta {
    pub(crate) total: u64,
    pub(crate) if_range: Option<HeaderValue>,
    pub(crate) weak_etag: Option<String>,
    pub(crate) content_type: Option<String>,
    pub(crate) target: std::path::PathBuf,
}

#[derive(Clone)]
pub(crate) struct WorkerCtx {
    pub(crate) cancel: CancellationToken,
    pub(crate) limiter: Arc<RateLimiter>,
}

/// Waits for `work`, unless it is cancelled or stuck while others are idle.
async fn patiently<T>(
    work: impl Future<Output = std::result::Result<T, Failure>>,
    shared: &Shared,
    ctx: &WorkerCtx,
    replaceable: bool,
) -> std::result::Result<T, Failure> {
    tokio::pin!(work);
    loop {
        tokio::select! {
            biased;
            _ = ctx.cancel.cancelled() => return Err(Failure::Cancelled),
            result = &mut work => return result,
            _ = tokio::time::sleep(STALL), if replaceable => {
                if shared.idle_workers() > 0 {
                    return Err(Failure::Retry {
                        err: Error::new(ErrorKind::Timeout, "无法下载：等待服务器响应超时"),
                        reduce: false,
                        retry_after: None,
                    });
                }
            }
        }
    }
}

/// Fetches `start_pos..end` of piece `index`. `Ok` can also mean "stopped early":
/// the caller looks at what is left.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn attempt_range(
    source: &Source,
    shared: &Shared,
    writer: &WriterHandle,
    limit: &ConnectionLimiter,
    meta: &Meta,
    ctx: &WorkerCtx,
    index: usize,
    start_pos: u64,
    end: u64,
    replaceable: bool,
) -> std::result::Result<(), Failure> {
    let mut permit = limit.acquire(&ctx.cancel).await.map_err(|e| match e.kind {
        ErrorKind::Cancelled => Failure::Cancelled,
        _ => Failure::Fatal(e),
    })?;
    let mut body = patiently(
        source.open_range(start_pos, end, meta),
        shared,
        ctx,
        replaceable,
    )
    .await?;
    let _delivering = limit.delivering();
    let measured = shared.measure(index);
    let mut pos = start_pos;
    let mut pending = BytesMut::new();
    loop {
        let current_end = shared.end(index);
        if pos >= current_end || permit.give_up_if_too_many() || measured.too_slow() {
            return Ok(());
        }
        // A writer acknowledgement also updates the segment map and progress
        // watch. Amortize that handoff across small HTTP/TLS reads. Keep the
        // original per-read rate limit and commit partial data before retrying.
        let batch = batch_size(current_end - pos);
        let mut ended = None;
        let deadline = tokio::time::Instant::now() + MAX_BATCH_DELAY;
        let piece_bytes = loop {
            let next = if pending.is_empty() {
                patiently(body.chunk(), shared, ctx, replaceable).await
            } else {
                tokio::select! {
                    biased;
                    _ = ctx.cancel.cancelled() => return Err(Failure::Cancelled),
                    _ = tokio::time::sleep_until(deadline) => break pending.split().freeze(),
                    result = body.chunk() => result,
                }
            };
            let bytes = match next {
                Ok(Some(bytes)) if bytes.is_empty() => continue,
                Ok(Some(bytes)) => bytes,
                other => {
                    let result = other.map(|_| ());
                    if pending.is_empty() {
                        return result;
                    }
                    ended = Some(result);
                    break pending.split().freeze();
                }
            };
            let remaining = current_end - pos - pending.len() as u64;
            let take = (bytes.len() as u64).min(remaining) as usize;
            tokio::select! {
                biased;
                _ = ctx.cancel.cancelled() => return Err(Failure::Cancelled),
                _ = ctx.limiter.acquire(take as u64) => {}
            }
            let last = take as u64 == remaining;
            if pending.is_empty() && (take >= batch || last) {
                break bytes.slice(..take);
            }
            if pending.is_empty() {
                pending.reserve(WRITE_BATCH);
            }
            pending.extend_from_slice(&bytes[..take]);
            if pending.len() >= batch || last {
                break pending.split().freeze();
            }
        };
        // A split can shorten the piece while a response is in flight.
        let mut piece_bytes = piece_bytes;
        piece_bytes.truncate(shared.end(index).saturating_sub(pos) as usize);
        let len = piece_bytes.len() as u64;
        writer
            .write(Some(index), pos, piece_bytes, &ctx.cancel)
            .await
            .map_err(classify_write_error)?;
        pos += len;
        if let Some(result) = ended {
            return result;
        }
    }
}

pub(crate) fn classify_send_error(err: &reqwest::Error) -> Failure {
    let mapped = map_request_error(err);
    if err.is_connect() {
        return Failure::Retry {
            err: mapped,
            reduce: true,
            retry_after: None,
        };
    }
    if mapped.retryable() {
        return Failure::Retry {
            err: mapped,
            reduce: false,
            retry_after: None,
        };
    }
    Failure::Fatal(mapped)
}

pub(crate) fn classify_chunk_error(err: &reqwest::Error) -> Failure {
    let mapped = map_request_error(err);
    if mapped.retryable() {
        Failure::Retry {
            err: mapped,
            reduce: false,
            retry_after: None,
        }
    } else {
        Failure::Fatal(mapped)
    }
}

pub(crate) fn classify_write_error(err: Error) -> Failure {
    if err.kind == ErrorKind::Cancelled {
        Failure::Cancelled
    } else {
        Failure::Fatal(err)
    }
}

/// How much to collect for one write when `left` bytes of the piece are missing. Well
/// under half of them, as another worker can take the second half at any time.
fn batch_size(left: u64) -> usize {
    (left / 4).clamp(WRITE_BATCH as u64, MAX_WRITE_BATCH as u64) as usize
}

/// Returns `true` when cancelled while sleeping.
pub(crate) async fn sleep_or_cancel(duration: Duration, cancel: &CancellationToken) -> bool {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => true,
        _ = tokio::time::sleep(duration) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_never_reaches_into_the_half_somebody_may_take() {
        assert_eq!(batch_size(1 << 30), MAX_WRITE_BATCH);
        assert_eq!(batch_size(1), WRITE_BATCH);
        // The smallest piece that is still split.
        for left in [512 * 1024, 2 << 20, 3 << 20, 1 << 30] {
            assert!((batch_size(left) as u64) < left / 2, "{left}");
        }
    }
}
