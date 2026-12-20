//! The blocking writer thread. All file IO happens here, so async tasks never block
//! on disk. The queue is bounded so memory stays flat whatever the connection count.

use std::{
    collections::VecDeque,
    fs::File,
    sync::{Arc, Condvar, Mutex},
    thread::JoinHandle,
};

#[cfg(not(windows))]
use std::io::{Seek, SeekFrom, Write};

use bytes::Bytes;
use sluice_core::{Error, ErrorKind, Result};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};

use crate::checkpoint::Segment;
use crate::state::Shared;

/// Total bytes allowed in the write queue at once; when full, producers wait.
pub(crate) const MAX_QUEUED_BYTES: usize = 24 * 1024 * 1024;

pub(crate) enum Command {
    Write(WriteCmd),
    Flush(FlushCmd),
    Truncate(TruncateCmd),
    Stop,
}

pub(crate) struct WriteCmd {
    /// Index of the piece these bytes belong to, for progress accounting. `None` in
    /// single-connection mode, where the caller tracks progress itself.
    pub piece: Option<usize>,
    pub offset: u64,
    pub bytes: Bytes,
    pub done: oneshot::Sender<Result<()>>,
    /// Dropped by the writer thread once the command leaves the queue, returning
    /// its bytes to the queue budget.
    _budget: OwnedSemaphorePermit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlushKind {
    /// Push data into the file; used before saving a checkpoint.
    SyncData,
    /// Push data to stable storage; used before renaming the finished file.
    SyncAll,
}

pub(crate) struct FlushCmd {
    pub kind: FlushKind,
    pub done: oneshot::Sender<Result<Vec<Segment>>>,
}

pub(crate) struct TruncateCmd {
    pub len: u64,
    pub done: oneshot::Sender<Result<()>>,
}

struct Queue {
    commands: VecDeque<Command>,
    stopped: bool,
}

pub(crate) struct Inner {
    queue: Mutex<Queue>,
    wake: Condvar,
    budget: Arc<Semaphore>,
    shared: Arc<Shared>,
}

impl Inner {
    fn run(&self, mut file: File) {
        loop {
            let command = {
                let mut guard = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                while guard.commands.is_empty() && !guard.stopped {
                    guard = self.wake.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
                match guard.commands.pop_front() {
                    Some(command) => command,
                    // Only `Stop` sets the flag, and it is queued behind the rest.
                    None => break,
                }
            };
            match command {
                Command::Write(cmd) => {
                    let piece = cmd.piece;
                    let len = cmd.bytes.len() as u64;
                    let result = write_at(&mut file, cmd.offset, &cmd.bytes);
                    // Return the queue budget before reporting, so waiters wake early.
                    drop(cmd._budget);
                    if result.is_ok()
                        && let Some(index) = piece
                    {
                        self.shared.record(index, len);
                    }
                    let _ = cmd.done.send(result);
                }
                Command::Flush(cmd) => {
                    // Captured right after the flush, before any later write is
                    // processed, so a checkpoint never describes unflushed bytes.
                    let result = flush_file(&mut file, cmd.kind).map(|()| self.shared.segments());
                    let _ = cmd.done.send(result);
                }
                Command::Truncate(cmd) => {
                    let result = file.set_len(cmd.len).map_err(Error::from);
                    let _ = cmd.done.send(result);
                }
                Command::Stop => break,
            }
        }
        // Waking waiters: their channels report the writer as stopped.
        {
            let mut guard = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            guard.commands.clear();
            guard.stopped = true;
        }
        self.budget.close();
    }
}

fn write_at(file: &mut File, offset: u64, bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    seek_write(file, offset, bytes).map_err(Error::from)
}

#[cfg(windows)]
fn seek_write(file: &mut File, mut offset: u64, mut bytes: &[u8]) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    // Positioned write: does not depend on and does not move the file pointer, which
    // is what lets several ranges land in one file at once. Loop because Windows
    // `seek_write` may return a short write on success.
    while !bytes.is_empty() {
        let written = file.seek_write(bytes, offset)?;
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write whole buffer",
            ));
        }
        offset += written as u64;
        bytes = &bytes[written..];
    }
    Ok(())
}

#[cfg(not(windows))]
fn seek_write(file: &mut File, offset: u64, bytes: &[u8]) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(bytes)
}

fn flush_file(file: &mut File, kind: FlushKind) -> Result<()> {
    match kind {
        // A checkpoint only promises bytes are in the file, not stable storage;
        // `sync_data` is the cheapest call that survives the process dying.
        FlushKind::SyncData => file.sync_data().map_err(Error::from),
        FlushKind::SyncAll => {
            crate::disk::set_sparse(file, false);
            file.sync_all().map_err(Error::from)
        }
    }
}

/// Handle held by async tasks to enqueue writes and flushes.
#[derive(Clone)]
pub(crate) struct WriterHandle {
    inner: Arc<Inner>,
}

pub(crate) struct WriterThread {
    handle: WriterHandle,
    join: Option<JoinHandle<()>>,
}

impl WriterThread {
    pub(crate) fn spawn(file: File, shared: Arc<Shared>) -> Result<Self> {
        let inner = Arc::new(Inner {
            queue: Mutex::new(Queue {
                commands: VecDeque::new(),
                stopped: false,
            }),
            wake: Condvar::new(),
            budget: Arc::new(Semaphore::new(MAX_QUEUED_BYTES)),
            shared,
        });
        let thread_inner = Arc::clone(&inner);
        let join = std::thread::Builder::new()
            .name("sluice-http-writer".to_string())
            .spawn(move || thread_inner.run(file))
            .map_err(|e| Error::new(ErrorKind::Io, format!("无法启动写入线程：{e}")))?;
        Ok(Self {
            handle: WriterHandle { inner },
            join: Some(join),
        })
    }

    pub(crate) fn handle(&self) -> WriterHandle {
        self.handle.clone()
    }

    /// Stops the writer thread after draining queued work, and waits for the file to
    /// be closed. The join runs on the blocking pool so the async runtime is not held.
    pub(crate) async fn shutdown(&mut self) {
        if let Some(join) = self.join.take() {
            self.halt();
            let _ = tokio::task::spawn_blocking(move || join.join()).await;
        }
    }

    fn halt(&self) {
        self.handle.inner.enqueue(Command::Stop);
    }
}

impl Drop for WriterThread {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            self.halt();
            let _ = join.join();
        }
    }
}

impl Inner {
    fn enqueue(&self, command: Command) {
        {
            let mut guard = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if guard.stopped {
                return;
            }
            guard.commands.push_back(command);
        }
        self.wake.notify_one();
    }

    fn is_stopped(&self) -> bool {
        let guard = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        guard.stopped
    }
}

impl WriterHandle {
    /// Queues `bytes` at `offset`. Waits while the queue is full, but always notices
    /// cancellation, so pausing stays well inside the 2 s limit.
    pub(crate) async fn write(
        &self,
        piece: Option<usize>,
        offset: u64,
        bytes: Bytes,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<()> {
        let len = bytes.len();
        if len == 0 {
            return Ok(());
        }
        let budget = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(cancelled()),
            permit = self.inner.budget.clone().acquire_many_owned(len as u32) => {
                permit.map_err(|_| stopped())?
            }
        };
        if self.inner.is_stopped() {
            return Err(stopped());
        }
        let (tx, rx) = oneshot::channel();
        self.inner.enqueue(Command::Write(WriteCmd {
            piece,
            offset,
            bytes,
            done: tx,
            _budget: budget,
        }));
        match rx.await {
            Ok(result) => result,
            Err(_) => Err(stopped()),
        }
    }

    /// Waits until everything queued so far is written and synced, then returns the
    /// segment progress as it stood at that moment: the checkpoint never claims bytes
    /// that were not written.
    pub(crate) async fn flush(&self, kind: FlushKind) -> Result<Vec<Segment>> {
        let (tx, rx) = oneshot::channel();
        self.inner
            .enqueue(Command::Flush(FlushCmd { kind, done: tx }));
        match rx.await {
            Ok(result) => result,
            Err(_) => Err(stopped()),
        }
    }

    /// Shortens the file to `len` bytes, used when a single-connection download
    /// restarts from the beginning.
    pub(crate) async fn truncate(&self, len: u64) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.inner
            .enqueue(Command::Truncate(TruncateCmd { len, done: tx }));
        match rx.await {
            Ok(result) => result,
            Err(_) => Err(stopped()),
        }
    }
}

fn cancelled() -> Error {
    Error::new(ErrorKind::Cancelled, "下载已取消")
}

fn stopped() -> Error {
    Error::new(ErrorKind::Io, "无法写入文件：写入线程已停止")
}
