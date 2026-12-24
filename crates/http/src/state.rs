//! Progress and segment state shared by the workers, the writer thread and the
//! checkpoint loop. All mutation happens under one mutex.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use sluice_core::engine::Progress;
use sluice_core::{Error, ErrorKind, PieceView, Result};
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

use crate::checkpoint::Segment;
use crate::pace::Pace;
use crate::plan::{Piece, split_largest};

/// A new checkpoint is requested after this many freshly written bytes.
pub(crate) const CHECKPOINT_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) struct Shared {
    /// Locked before `pace` where both are needed.
    pieces: Mutex<Vec<Piece>>,
    pace: Mutex<Pace>,
    total: Option<u64>,
    progress: watch::Sender<Progress>,
    since_checkpoint: AtomicU64,
    check_now: Notify,
    work: Notify,
    idle: AtomicUsize,
}

impl Shared {
    pub(crate) fn new(
        pieces: Vec<Piece>,
        total: Option<u64>,
        progress: watch::Sender<Progress>,
    ) -> Self {
        let shared = Self {
            pieces: Mutex::new(pieces),
            pace: Mutex::default(),
            total,
            progress,
            since_checkpoint: AtomicU64::new(0),
            check_now: Notify::new(),
            work: Notify::new(),
            idle: AtomicUsize::new(0),
        };
        shared.publish();
        shared
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Piece>> {
        self.pieces.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pace(&self) -> std::sync::MutexGuard<'_, Pace> {
        self.pace.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn done(&self, index: usize) -> u64 {
        self.lock().get(index).map_or(0, |piece| piece.done)
    }

    /// Measures the connection of piece `index` until the result is dropped.
    pub(crate) fn measure(&self, index: usize) -> Measured<'_> {
        let done = self.done(index);
        self.pace().opened(index, done, Instant::now());
        Measured {
            shared: self,
            index,
        }
    }

    /// Looks at the speeds of all connections; to be called every `LOOK_EVERY`.
    pub(crate) fn look_at_speeds(&self) {
        let idle = self.idle_workers() > 0;
        let mut pieces = self.lock();
        self.pace().look(&mut pieces, idle, Instant::now());
    }

    /// Bytes still to fetch for piece `index` as `(next offset, end)`.
    pub(crate) fn next_range(&self, index: usize) -> Option<(u64, u64)> {
        let guard = self.lock();
        let piece = guard.get(index)?;
        if piece.finished {
            return None;
        }
        Some((piece.start + piece.done, piece.end))
    }

    pub(crate) fn end(&self, index: usize) -> u64 {
        self.lock().get(index).map_or(0, |piece| piece.end)
    }

    pub(crate) fn piece_count(&self) -> usize {
        self.lock().len()
    }

    /// Takes an unfinished, unclaimed piece for a worker. Marks it active.
    pub(crate) fn claim(&self) -> Option<usize> {
        let claimed = {
            let mut guard = self.lock();
            let found = guard
                .iter()
                .position(|piece| !piece.finished && !piece.active && piece.remaining() > 0);
            if let Some(index) = found {
                guard[index].active = true;
                Some(index)
            } else {
                None
            }
        };
        if claimed.is_some() {
            self.publish();
        }
        claimed
    }

    /// Gives a claimed piece back when its worker stops without finishing it.
    pub(crate) fn release(&self, index: usize) {
        {
            let mut guard = self.lock();
            if let Some(piece) = guard.get_mut(index) {
                piece.active = false;
            }
        }
        self.publish();
        self.work.notify_waiters();
    }

    /// Called by the writer thread after bytes for piece `index` reached the file.
    pub(crate) fn record(&self, index: usize, bytes: u64) {
        let mut hit_checkpoint = false;
        {
            let mut guard = self.lock();
            if let Some(piece) = guard.get_mut(index) {
                let remaining = piece.remaining();
                let take = bytes.min(remaining);
                piece.done += take;
                if piece.done >= piece.len() {
                    piece.finished = true;
                    piece.active = false;
                }
            }
        }
        let since = self
            .since_checkpoint
            .fetch_add(bytes, Ordering::AcqRel)
            .saturating_add(bytes);
        if since >= CHECKPOINT_BYTES {
            hit_checkpoint = true;
        }
        self.publish();
        if hit_checkpoint {
            self.check_now.notify_waiters();
        }
    }

    pub(crate) fn reset_checkpoint_counter(&self) {
        self.since_checkpoint.store(0, Ordering::Release);
    }

    /// The cadence for checkpoints: every 2 s, and also as soon as 16 MiB more have
    /// arrived since the last save.
    pub(crate) async fn wait_checkpoint(&self, timeout: Duration) {
        let notified = self.check_now.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        tokio::select! {
            _ = &mut notified => {}
            _ = tokio::time::sleep(timeout) => {}
        }
    }

    /// Splits the largest unfinished piece; returns the new piece's index.
    pub(crate) fn split_largest(&self) -> Option<usize> {
        let new_index = {
            let mut guard = self.lock();
            split_largest(&mut guard)
        };
        if new_index.is_some() {
            self.publish();
            self.work.notify_waiters();
        }
        new_index
    }

    pub(crate) fn all_finished(&self) -> bool {
        self.lock().iter().all(|piece| piece.finished)
    }

    pub(crate) fn done_total(&self) -> u64 {
        self.lock()
            .iter()
            .fold(0u64, |acc, piece| acc.saturating_add(piece.done))
    }

    pub(crate) fn segments(&self) -> Vec<Segment> {
        let mut segments: Vec<Segment> = self
            .lock()
            .iter()
            .map(|piece| Segment {
                start: piece.start,
                end: piece.end,
                done: piece.done,
            })
            .collect();
        // Dynamic splitting appends new pieces at the tail, so sort by start
        // before persisting; Checkpoint::pieces requires contiguous ascending order.
        segments.sort_by_key(|seg| seg.start);
        segments
    }

    /// Waits until work is worth looking at again; used when every piece is either
    /// finished or held by another worker.
    pub(crate) async fn wait_for_work(&self, cancel: &CancellationToken) -> Result<()> {
        struct Idle<'a>(&'a AtomicUsize);
        impl Drop for Idle<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        self.idle.fetch_add(1, Ordering::AcqRel);
        let _idle = Idle(&self.idle);
        let notified = self.work.notified();
        let sleep = tokio::time::sleep(Duration::from_millis(25));
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::new(ErrorKind::Cancelled, "下载已取消")),
            _ = notified => Ok(()),
            _ = sleep => Ok(()),
        }
    }

    /// Workers with nothing to do because every piece is taken.
    pub(crate) fn idle_workers(&self) -> usize {
        self.idle.load(Ordering::Acquire)
    }

    pub(crate) fn publish(&self) {
        let (done, pieces) = {
            let guard = self.lock();
            let views = guard
                .iter()
                .map(|piece| PieceView {
                    start: piece.start,
                    end: piece.end,
                    done: piece.done,
                    active: piece.active,
                })
                .collect::<Vec<_>>();
            let done = guard
                .iter()
                .fold(0u64, |acc, piece| acc.saturating_add(piece.done));
            (done, views)
        };
        self.progress.send_replace(Progress {
            done,
            total: self.total,
            pieces,
            pieces_done: None,
            merging: false,
        });
    }

    /// Publishes progress for the single-connection mode, which has no segments.
    pub(crate) fn publish_single(&self, done: u64, total: Option<u64>) {
        let end = total.unwrap_or(done);
        self.progress.send_replace(Progress {
            done,
            total,
            pieces: vec![PieceView {
                start: 0,
                end: end.max(done),
                done,
                active: true,
            }],
            pieces_done: None,
            merging: false,
        });
    }
}

/// A connection whose speed is being measured.
pub(crate) struct Measured<'a> {
    shared: &'a Shared,
    index: usize,
}

impl Measured<'_> {
    /// Another connection should take over: this one is far slower than the rest.
    pub(crate) fn too_slow(&self) -> bool {
        self.shared.pace().take_reopen(self.index)
    }
}

impl Drop for Measured<'_> {
    fn drop(&mut self) {
        let done = self.shared.done(self.index);
        self.shared.pace().closed(self.index, done, Instant::now());
    }
}

/// Jitter fraction in `[0, 1)` for retry backoff, so parallel workers do not line up.
pub(crate) fn jitter_fraction() -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    (nanos % 1000) as f64 / 1000.0
}
