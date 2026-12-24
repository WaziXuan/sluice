//! Client side: one connection, multiplexed requests, event subscription.

use std::collections::HashMap;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use sluice_core::protocol::{
    Command, Envelope, Event, MAX_REPLY, PROTOCOL_VERSION, Reply, ServerMessage,
};
use sluice_core::{Error, ErrorKind, Result};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::framing::Framer;
use crate::proto::{CLIENT_GRACE, EVENT_QUEUE, encode_line, pipe_path, request_timeout};
use crate::win;

const HELLO_SEQ: u64 = 0;
const BUSY_WAIT: Duration = Duration::from_secs(5);
const READ_BUFFER: usize = 8192;

type Pending = HashMap<u64, oneshot::Sender<Result<Reply>>>;

/// One connection. Requests may overlap; replies are matched by `seq`.
pub struct Client {
    inner: Arc<ClientInner>,
    reader: JoinHandle<()>,
    features: Vec<String>,
}

impl Client {
    /// Connects and checks `Hello`. `ErrorKind::NotFound` when the daemon is not running.
    pub async fn connect(name: &str) -> Result<Self> {
        let path = pipe_path(name);
        let client = open_pipe(&path).await?;

        let my_sid = win::current_user_sid().map_err(|e| {
            Error::new(
                ErrorKind::Internal,
                format!("cannot read the current user SID: {e}"),
            )
        })?;
        // The handle stays alive in `client` for the whole query; only the
        // server PID and its token SID are read.
        let same_user = win::server_is_same_user(client.as_raw_handle(), &my_sid).map_err(|e| {
            Error::new(
                ErrorKind::InvalidInput,
                format!("cannot identify the Sluice service process: {e}"),
            )
        })?;
        if !same_user {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the Sluice pipe belongs to another user",
            ));
        }

        let (mut rd, mut wr) = tokio::io::split(client);
        let hello = Envelope {
            seq: HELLO_SEQ,
            body: Command::Hello {
                version: PROTOCOL_VERSION,
            },
        };
        let line = encode_line(&hello)
            .ok_or_else(|| Error::new(ErrorKind::Internal, "cannot encode hello"))?;
        wr.write_all(&line).await.map_err(|e| {
            Error::new(
                ErrorKind::Io,
                format!("cannot send hello to the Sluice service: {e}"),
            )
        })?;

        let mut framer = Framer::with_limit(MAX_REPLY);
        let mut buf = [0u8; READ_BUFFER];
        // A server that never answers hello must not hang the caller forever.
        let reply_line = tokio::time::timeout(
            request_timeout(&Command::Hello {
                version: PROTOCOL_VERSION,
            }) + CLIENT_GRACE,
            read_line(&mut rd, &mut framer, &mut buf),
        )
        .await
        .map_err(|_| {
            Error::new(
                ErrorKind::Timeout,
                "the Sluice service did not answer hello in time",
            )
        })??;

        let reply_line = reply_line.ok_or_else(|| {
            Error::new(
                ErrorKind::Io,
                "the Sluice service closed the connection during hello",
            )
        })?;
        let msg = decode_server_message(&reply_line).ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidInput,
                "the Sluice service sent an invalid message during hello",
            )
        })?;
        let features = match msg {
            ServerMessage::Reply(env) if env.seq == HELLO_SEQ => match env.body {
                Reply::Hello {
                    version, features, ..
                } if version == PROTOCOL_VERSION => features,
                Reply::Hello { version, .. } => {
                    return Err(Error::new(
                        ErrorKind::InvalidInput,
                        format!(
                            "the Sluice service speaks protocol version {version}, but this client uses version {PROTOCOL_VERSION}"
                        ),
                    ));
                }
                Reply::Error { error } => return Err(error),
                _ => {
                    return Err(Error::new(
                        ErrorKind::InvalidInput,
                        "the Sluice service answered hello with an unexpected reply",
                    ));
                }
            },
            _ => {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "the Sluice service sent an unexpected message during hello",
                ));
            }
        };

        let inner = Arc::new(ClientInner {
            writer: tokio::sync::Mutex::new(wr),
            next_seq: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            subscriber: Mutex::new(None),
            end: CancellationToken::new(),
            closed: AtomicBool::new(false),
        });
        let reader_inner = inner.clone();
        let reader = tokio::spawn(async move {
            reader_loop(rd, framer, reader_inner).await;
        });
        Ok(Self {
            inner,
            reader,
            features,
        })
    }

    pub fn supports(&self, feature: &str) -> bool {
        self.features.iter().any(|name| name == feature)
    }

    /// `Reply::Error` becomes `Err`.
    pub async fn request(&self, command: Command) -> Result<Reply> {
        let timeout = request_timeout(&command) + CLIENT_GRACE;
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(closed_error());
        }
        let seq = self.inner.next_seq.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.inner.lock_pending().insert(seq, tx);
        // The reader may have failed between the check above and the insert.
        if self.inner.closed.load(Ordering::SeqCst) {
            self.inner.lock_pending().remove(&seq);
            return Err(closed_error());
        }
        let line = encode_line(&Envelope { seq, body: command })
            .ok_or_else(|| Error::new(ErrorKind::Internal, "cannot encode the request"))?;
        let deadline = tokio::time::Instant::now() + timeout;
        let written = tokio::select! {
            biased;
            _ = self.inner.end.cancelled() => {
                self.inner.lock_pending().remove(&seq);
                return Err(closed_error());
            }
            res = tokio::time::timeout_at(deadline, async {
                let mut w = self.inner.writer.lock().await;
                w.write_all(&line).await
            }) => res,
        };
        match written {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                self.inner.lock_pending().remove(&seq);
                return Err(Error::new(
                    ErrorKind::Io,
                    format!("cannot send to the Sluice service: {e}"),
                ));
            }
            Err(_) => {
                self.inner.lock_pending().remove(&seq);
                // Partial write or stalled writer leaves the framing stream unusable.
                self.inner.closed.store(true, Ordering::SeqCst);
                self.reader.abort();
                self.inner.fail_all();
                return Err(Error::new(ErrorKind::Timeout, "the request timed out"));
            }
        }
        match tokio::time::timeout_at(deadline, rx).await {
            Ok(Ok(Ok(Reply::Error { error }))) => Err(error),
            Ok(Ok(Ok(reply))) => Ok(reply),
            Ok(Ok(Err(err))) => Err(err),
            Ok(Err(_)) => Err(closed_error()),
            Err(_) => {
                self.inner.lock_pending().remove(&seq);
                Err(Error::new(ErrorKind::Timeout, "the request timed out"))
            }
        }
    }

    /// Sends `Subscribe`; the receiver closes when the connection ends.
    pub async fn subscribe(&self) -> Result<mpsc::Receiver<Event>> {
        let (tx, rx) = mpsc::channel(EVENT_QUEUE);
        {
            let mut slot = self.inner.lock_subscriber();
            *slot = Some(Subscriber {
                tx: tx.clone(),
                lagged: Arc::new(AtomicBool::new(false)),
            });
        }
        match self.request(Command::Subscribe).await {
            Ok(Reply::Ok) => Ok(rx),
            Ok(_) => {
                self.inner.clear_subscriber(&tx);
                Err(Error::new(
                    ErrorKind::InvalidInput,
                    "the Sluice service answered subscribe unexpectedly",
                ))
            }
            Err(e) => {
                self.inner.clear_subscriber(&tx);
                Err(e)
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Stop the reader and release both pipe halves so the server sees EOF.
        self.inner.end.cancel();
        self.inner.fail_all();
        self.reader.abort();
    }
}

fn closed_error() -> Error {
    Error::new(
        ErrorKind::Io,
        "the connection to the Sluice service was closed",
    )
}

struct ClientInner {
    writer: tokio::sync::Mutex<WriteHalf<NamedPipeClient>>,
    next_seq: AtomicU64,
    pending: Mutex<Pending>,
    subscriber: Mutex<Option<Subscriber>>,
    end: CancellationToken,
    closed: AtomicBool,
}

struct Subscriber {
    tx: mpsc::Sender<Event>,
    lagged: Arc<AtomicBool>,
}

impl ClientInner {
    fn lock_pending(&self) -> std::sync::MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_subscriber(&self) -> std::sync::MutexGuard<'_, Option<Subscriber>> {
        self.subscriber
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn clear_subscriber(&self, tx: &mpsc::Sender<Event>) {
        let mut slot = self.lock_subscriber();
        if slot.as_ref().is_some_and(|s| s.tx.same_channel(tx)) {
            *slot = None;
        }
    }

    /// Fails every waiter and closes the event stream. Idempotent.
    fn fail_all(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let drained: Vec<_> = self.lock_pending().drain().map(|(_, tx)| tx).collect();
        for tx in drained {
            let _ = tx.send(Err(closed_error()));
        }
        let old = self.lock_subscriber().take();
        drop(old);
        self.end.cancel();
    }
}

async fn open_pipe(path: &str) -> Result<NamedPipeClient> {
    let deadline = tokio::time::Instant::now() + BUSY_WAIT;
    loop {
        let mut opts = ClientOptions::new();
        // Identification: the server may see who we are but cannot impersonate us.
        opts.security_qos_flags(win::SECURITY_IDENTIFICATION_FLAG);
        match opts.open(path) {
            Ok(client) => return Ok(client),
            Err(e) if win::is_pipe_busy(&e) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(Error::new(
                        ErrorKind::Timeout,
                        "the Sluice service is busy; try again",
                    ));
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) if win::is_not_found(&e) => {
                return Err(Error::new(
                    ErrorKind::NotFound,
                    "the Sluice service is not running",
                ));
            }
            Err(e) if e.raw_os_error() == Some(win::ERROR_ACCESS_DENIED_CODE) => {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "access to the Sluice pipe was denied",
                ));
            }
            Err(e) => {
                return Err(Error::new(
                    ErrorKind::Io,
                    format!("cannot open the Sluice pipe: {e}"),
                ));
            }
        }
    }
}

/// Reads one newline-terminated line, never buffering more than the framer allows.
async fn read_line<R: AsyncRead + Unpin>(
    rd: &mut R,
    framer: &mut Framer,
    buf: &mut [u8],
) -> Result<Option<Vec<u8>>> {
    loop {
        if let Some(line) = framer.pop_line() {
            return Ok(Some(line));
        }
        match rd.read(buf).await {
            Ok(0) => return Ok(None),
            Ok(n) => {
                if framer.push(&buf[..n]).is_err() {
                    return Err(Error::new(
                        ErrorKind::InvalidInput,
                        "message from the Sluice service exceeds the size limit",
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(Error::new(
                    ErrorKind::Io,
                    format!("connection to the Sluice service failed: {e}"),
                ));
            }
        }
    }
}

fn decode_server_message(line: &[u8]) -> Option<ServerMessage> {
    let text = std::str::from_utf8(line).ok()?;
    serde_json::from_str::<ServerMessage>(text).ok()
}

async fn reader_loop(
    mut rd: ReadHalf<NamedPipeClient>,
    mut framer: Framer,
    inner: Arc<ClientInner>,
) {
    let mut buf = [0u8; READ_BUFFER];
    loop {
        let next = tokio::select! {
            biased;
            _ = inner.end.cancelled() => break,
            r = read_line(&mut rd, &mut framer, &mut buf) => r,
        };
        let line = match next {
            Ok(Some(line)) => line,
            _ => break,
        };
        let Some(msg) = decode_server_message(&line) else {
            break;
        };
        match msg {
            ServerMessage::Reply(env) => {
                let waiter = inner.lock_pending().remove(&env.seq);
                if let Some(tx) = waiter {
                    let _ = tx.send(Ok(env.body));
                }
            }
            ServerMessage::Event(event) => deliver_event(&inner, event),
        }
    }
    inner.fail_all();
}

fn deliver_event(inner: &Arc<ClientInner>, event: Event) {
    let guard = inner.lock_subscriber();
    let Some(sub) = guard.as_ref() else {
        return;
    };
    if sub.lagged.load(Ordering::SeqCst) {
        // One `Lagged` marker is already on its way; drop events until it is sent.
        return;
    }
    match sub.tx.try_send(event) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(_)) => {
            if !sub.lagged.swap(true, Ordering::SeqCst) {
                spawn_lagged_notice(sub.tx.clone(), sub.lagged.clone(), inner.end.clone());
            }
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {
            drop(guard);
            *inner.lock_subscriber() = None;
        }
    }
}

/// Waits for room in the caller's mailbox, then reports `Event::Lagged`.
fn spawn_lagged_notice(tx: mpsc::Sender<Event>, lagged: Arc<AtomicBool>, end: CancellationToken) {
    tokio::spawn(async move {
        let tx = tx;
        let permit = tokio::select! {
            biased;
            _ = end.cancelled() => None,
            p = tx.reserve() => p.ok(),
        };
        if let Some(permit) = permit {
            permit.send(Event::Lagged);
        }
        lagged.store(false, Ordering::SeqCst);
    });
}
