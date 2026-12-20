//! Server side: pipe instances, per-connection reading and routing.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sluice_core::protocol::{Command, Envelope, Event, PROTOCOL_VERSION, Reply, ServerMessage};
use sluice_core::{Error, ErrorKind, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt, WriteHalf};
use tokio::net::windows::named_pipe::{NamedPipeServer, PipeMode, ServerOptions};
use tokio::sync::{Semaphore, broadcast, mpsc};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::framing::Framer;
use crate::proto::{
    MAX_CONNECTIONS, MAX_IN_FLIGHT, OUT_QUEUE, encode_line, error_message, pipe_path,
    request_timeout,
};
use crate::{Handler, win};

/// How long a closing connection may spend flushing its last replies.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

fn create_instance(
    path: &str,
    sec: &mut win::UserOnlySecurity,
    first: bool,
) -> std::io::Result<NamedPipeServer> {
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first)
        // The pipe must never be reachable from another machine.
        .reject_remote_clients(true)
        .pipe_mode(PipeMode::Byte)
        // Headroom so a just-finished instance can never block the next create.
        .max_instances(MAX_CONNECTIONS + 8)
        .in_buffer_size(64 * 1024)
        .out_buffer_size(64 * 1024);
    // SAFETY: `attrs_ptr()` points at a SECURITY_ATTRIBUTES whose descriptor is
    // owned by `sec` and lives for the whole call.
    unsafe { opts.create_with_security_attributes_raw(path, sec.attrs_ptr()) }
}

pub(crate) async fn serve(
    name: &str,
    handler: Arc<dyn Handler>,
    stop: CancellationToken,
) -> Result<()> {
    let path = pipe_path(name);
    let mut sec = win::UserOnlySecurity::new().map_err(|e| {
        Error::new(
            ErrorKind::Internal,
            format!("cannot build the pipe security descriptor: {e}"),
        )
    })?;

    // The first instance carries FILE_FLAG_FIRST_PIPE_INSTANCE, so a second
    // daemon fails here instead of silently sharing the pipe.
    let first_pipe = create_instance(&path, &mut sec, true).map_err(|e| {
        if win::is_pipe_owned(&e) {
            Error::new(
                ErrorKind::Io,
                "another Sluice service already owns this pipe",
            )
        } else {
            Error::new(ErrorKind::Io, format!("cannot create the Sluice pipe: {e}"))
        }
    })?;

    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let conn_root = CancellationToken::new();
    let mut tasks: JoinSet<()> = JoinSet::new();
    let mut next_instance = Some(first_pipe);

    loop {
        if stop.is_cancelled() {
            break;
        }
        // Reap finished connection tasks so the set stays small.
        while tasks.try_join_next().is_some() {}

        let permit = tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            p = slots.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => break,
            },
        };

        let pipe = match next_instance.take() {
            Some(p) => p,
            None => {
                let created = loop {
                    match create_instance(&path, &mut sec, false) {
                        Ok(p) => break Some(p),
                        Err(_) if stop.is_cancelled() => break None,
                        // A transient instance failure must not kill the service.
                        Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                    }
                };
                let Some(p) = created else { break };
                p
            }
        };

        let connected = tokio::select! {
            biased;
            _ = stop.cancelled() => false,
            r = pipe.connect() => match r {
                Ok(()) => true,
                Err(e) => win::is_already_connected(&e),
            },
        };
        if !connected {
            drop(pipe);
            if stop.is_cancelled() {
                break;
            }
            // A failed accept must not spin; give the OS a moment to recover.
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        }

        let handler = handler.clone();
        let conn_hard = conn_root.child_token();
        tasks.spawn(async move {
            run_connection(pipe, handler, conn_hard).await;
            drop(permit);
        });
    }

    // Stop every live connection and wait for their handles to close so the
    // pipe name is free when `serve` returns.
    conn_root.cancel();
    while tasks.join_next().await.is_some() {}
    Ok(())
}

async fn run_connection(pipe: NamedPipeServer, handler: Arc<dyn Handler>, hard: CancellationToken) {
    let (mut rd, wr) = tokio::io::split(pipe);
    // Cancelled on server stop (propagated from `hard`) or when this side ends.
    let conn_done = hard.child_token();

    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(OUT_QUEUE);
    // Replies and events share this single queue and its one writer.
    let mut writer = tokio::spawn(writer_loop(wr, out_rx, hard.clone()));

    let inflight = Arc::new(Semaphore::new(MAX_IN_FLIGHT));
    let subscribed = Arc::new(AtomicBool::new(false));
    let mut requests: JoinSet<()> = JoinSet::new();
    let mut framer = Framer::new();
    let mut buf = [0u8; 64 * 1024];
    let mut hello_done = false;

    'conn: loop {
        let cap = framer.read_capacity();
        let n = tokio::select! {
            biased;
            _ = conn_done.cancelled() => break 'conn,
            r = rd.read(&mut buf[..cap]) => match r {
                Ok(0) => break 'conn,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break 'conn,
            },
        };
        // Reject an oversized line as soon as the limit is crossed, without
        // waiting for its newline.
        if framer.push(&buf[..n]).is_err() {
            send_reply(
                &out_tx,
                error_message(0, ErrorKind::InvalidInput, "message exceeds the size limit"),
            )
            .await;
            break 'conn;
        }
        while let Some(line) = framer.pop_line() {
            let (seq, command) = match parse_command(&line) {
                Ok(v) => v,
                Err((seq, message)) => {
                    send_reply(
                        &out_tx,
                        error_message(seq, ErrorKind::InvalidInput, message),
                    )
                    .await;
                    break 'conn;
                }
            };
            if !hello_done {
                match &command {
                    Command::Hello { version } => {
                        if *version != PROTOCOL_VERSION {
                            send_reply(
                                &out_tx,
                                error_message(
                                    seq,
                                    ErrorKind::InvalidInput,
                                    format!(
                                        "protocol version {version} is not supported; this service uses version {PROTOCOL_VERSION}"
                                    ),
                                ),
                            )
                            .await;
                            break 'conn;
                        }
                        hello_done = true;
                    }
                    _ => {
                        send_reply(
                            &out_tx,
                            error_message(
                                seq,
                                ErrorKind::InvalidInput,
                                "the first message must be hello",
                            ),
                        )
                        .await;
                        break 'conn;
                    }
                }
            }

            let permit = tokio::select! {
                biased;
                _ = conn_done.cancelled() => break 'conn,
                p = inflight.clone().acquire_owned() => match p {
                    Ok(p) => p,
                    Err(_) => break 'conn,
                },
            };
            // Reap finished request handlers continuously so long-lived connections
            // do not accumulate completed JoinSet entries.
            while requests.try_join_next().is_some() {}
            let handler = handler.clone();
            let out = out_tx.clone();
            let task_close = conn_done.clone();
            let subscribed = subscribed.clone();
            let timeout = request_timeout(&command);
            let is_subscribe = matches!(command, Command::Subscribe);
            // Subscribe before replying so no event published after the reply
            // can be missed.
            let sub_rx = is_subscribe.then(|| handler.events());
            requests.spawn(async move {
                let reply = tokio::select! {
                    biased;
                    _ = task_close.cancelled() => return,
                    r = tokio::time::timeout(timeout, handler.handle(command)) => match r {
                        Ok(reply) => reply,
                        Err(_) => Reply::Error {
                            error: Error::new(ErrorKind::Timeout, "the request timed out"),
                        },
                    },
                };
                let msg = ServerMessage::Reply(Envelope { seq, body: reply });
                if let Some(bytes) = encode_line(&msg) {
                    tokio::select! {
                        biased;
                        _ = task_close.cancelled() => return,
                        _ = out.send(bytes) => {}
                    }
                }
                if let Some(events) = sub_rx
                    && !subscribed.swap(true, Ordering::SeqCst)
                {
                    spawn_event_forwarder(events, out, task_close);
                }
                drop(permit);
            });
        }
    }

    // Stop in-flight requests; they must not send more replies.
    conn_done.cancel();
    requests.abort_all();
    while requests.join_next().await.is_some() {}
    drop(out_tx);

    // Let the writer flush what is already queued, but a stalled peer cannot
    // pin this task.
    if tokio::time::timeout(DRAIN_TIMEOUT, &mut writer)
        .await
        .is_err()
    {
        writer.abort();
        let _ = writer.await;
    }
    // Dropping `rd` releases our read half; the writer already ended, so the
    // pipe instance closes and the client sees EOF.
    drop(rd);
}

async fn writer_loop(
    mut wr: WriteHalf<NamedPipeServer>,
    mut out_rx: mpsc::Receiver<Vec<u8>>,
    hard: CancellationToken,
) {
    loop {
        let bytes = match out_rx.recv().await {
            Some(b) => b,
            None => return,
        };
        let wrote = tokio::select! {
            biased;
            // On server stop, drop the connection even if the peer is stalled.
            _ = hard.cancelled() => return,
            r = wr.write_all(&bytes) => r,
        };
        if wrote.is_err() {
            return;
        }
    }
}

async fn send_reply(out: &mpsc::Sender<Vec<u8>>, msg: ServerMessage) {
    if let Some(bytes) = encode_line(&msg) {
        let _ = out.send(bytes).await;
    }
}

/// Parse one line into `(seq, command)`. On failure the `seq` is recovered when
/// possible so the client can match the error; messages never echo the input.
fn parse_command(line: &[u8]) -> std::result::Result<(u64, Command), (u64, &'static str)> {
    let text = std::str::from_utf8(line).map_err(|_| (0u64, "message is not valid UTF-8"))?;
    match serde_json::from_str::<Envelope<Command>>(text) {
        Ok(env) => Ok((env.seq, env.body)),
        Err(_) => {
            let seq = serde_json::from_str::<serde_json::Value>(text)
                .ok()
                .and_then(|v| v.get("seq").and_then(serde_json::Value::as_u64))
                .unwrap_or(0);
            Err((seq, "message is not a valid command"))
        }
    }
}

/// Forwards broadcast events into the connection's single write queue.
/// When the queue is full the event is dropped and one `Event::Lagged` is
/// queued once there is room again.
fn spawn_event_forwarder(
    mut events: broadcast::Receiver<Event>,
    out: mpsc::Sender<Vec<u8>>,
    close: CancellationToken,
) {
    tokio::spawn(async move {
        let mut lagged = false;
        loop {
            if lagged {
                let permit = tokio::select! {
                    biased;
                    _ = close.cancelled() => return,
                    p = out.reserve() => match p {
                        Ok(p) => p,
                        Err(_) => return,
                    },
                };
                if let Some(bytes) = encode_line(&ServerMessage::Event(Event::Lagged)) {
                    permit.send(bytes);
                }
                lagged = false;
                continue;
            }
            let event = tokio::select! {
                biased;
                _ = close.cancelled() => return,
                r = events.recv() => match r {
                    Ok(ev) => ev,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        lagged = true;
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                },
            };
            let Some(bytes) = encode_line(&ServerMessage::Event(event)) else {
                continue;
            };
            match out.try_send(bytes) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => lagged = true,
                Err(mpsc::error::TrySendError::Closed(_)) => return,
            }
        }
    });
}
