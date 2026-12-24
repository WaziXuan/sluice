//! Form posts, sign-ins, FTP, changing the connection count while running and
//! replacing a connection that went quiet.

mod common;

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use common::{
    RunHarness, engine, job, probe, probe_with, read_all, start_server, temp_dir, wait_until,
};
use md5::{Digest, Md5};
use sluice_core::{Engine, ErrorKind, RequestSpec};
use sluice_testserver::{Route, pattern};

const MIB: usize = 1024 * 1024;

/// Serves every connection on its own thread with `serve`; returns `host:port`.
fn listen(serve: impl Fn(TcpStream) + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let serve = Arc::new(serve);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let serve = Arc::clone(&serve);
            std::thread::spawn(move || serve(stream));
        }
    });
    address
}

/// Reads one request; the head is lower-cased except for values.
fn request(stream: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).ok()? == 0 {
            return None;
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).to_string();
    let length = header(&head, "content-length").and_then(|v| v.parse().ok());
    let mut body = vec![0; length.unwrap_or(0)];
    stream.read_exact(&mut body).ok()?;
    Some((head, body))
}

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name)
            .then(|| value.trim().to_string())
    })
}

fn range(head: &str, total: usize) -> (usize, usize) {
    let value = header(head, "range").expect("a range");
    let (start, end) = value
        .trim_start_matches("bytes=")
        .split_once('-')
        .expect("start and end");
    (
        start.parse().unwrap(),
        end.parse::<usize>().unwrap().min(total - 1),
    )
}

fn answer_range(stream: &mut TcpStream, head: &str, file: &[u8]) {
    let (start, end) = range(head, file.len());
    let part = &file[start..=end];
    let _ = write!(
        stream,
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Type: application/zip\r\n\r\n",
        part.len(),
        file.len()
    );
    let _ = stream.write_all(part);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_form_post_is_repeated_for_every_range() {
    let file = pattern(6 * MIB, 3);
    let served = file.clone();
    let address = listen(move |mut stream| {
        while let Some((head, body)) = request(&mut stream) {
            if !head.starts_with("POST ")
                || body != b"id=7&name=%E4%BD%A0"
                || header(&head, "content-type").as_deref()
                    != Some("application/x-www-form-urlencoded")
            {
                let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
                continue;
            }
            answer_range(&mut stream, &head, &served);
        }
    });
    let mut spec = RequestSpec::new(format!("http://{address}/export.zip"));
    spec.post = Some(b"id=7&name=%E4%BD%A0".to_vec());
    spec.headers.push((
        "Content-Type".into(),
        "application/x-www-form-urlencoded".into(),
    ));
    let engine = engine();
    let info = probe_with(&engine, &spec).await.expect("probe");
    assert!(info.resumable);
    let dir = temp_dir();
    let mut job = job(&spec.url, &info, &dir.path().join("export.zip"), 4);
    job.request = spec;
    let outcome = RunHarness::new().run(&engine, job).await.expect("run");
    assert_eq!(read_all(&outcome.path), file.as_ref());
}

fn md5(text: String) -> String {
    Md5::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sign_ins_in_the_link_work_with_basic_and_digest() {
    for digest in [false, true] {
        let file = pattern(5 * MIB, 4);
        let served = file.clone();
        let first_had_password = Arc::new(AtomicUsize::new(0));
        let early = Arc::clone(&first_had_password);
        let address = listen(move |mut stream| {
            while let Some((head, _)) = request(&mut stream) {
                let auth = header(&head, "authorization");
                let ok = match &auth {
                    None => false,
                    Some(value) if !digest => value == "Basic bWU6c2VjcmV0",
                    Some(value) => {
                        let get = |key: &str| {
                            value
                                .split([',', ' '])
                                .find_map(|p| p.strip_prefix(&format!("{key}=")))
                                .map(|v| v.trim_matches('"').to_string())
                                .unwrap_or_default()
                        };
                        let secret = md5("me:files:secret".into());
                        let target = md5(format!("GET:{}", get("uri")));
                        get("uri") == "/f.zip?v=1"
                            && get("response")
                                == md5(format!(
                                    "{secret}:abc:{}:{}:auth:{target}",
                                    get("nc"),
                                    get("cnonce")
                                ))
                    }
                };
                if ok {
                    answer_range(&mut stream, &head, &served);
                    continue;
                }
                if auth.is_some() {
                    early.fetch_add(1, Ordering::SeqCst);
                }
                let scheme = if digest {
                    "Digest realm=\"files\", nonce=\"abc\", qop=\"auth\""
                } else {
                    "Basic realm=\"files\""
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: {scheme}\r\nContent-Length: 0\r\n\r\n"
                );
            }
        });
        let engine = engine();
        let url = format!("http://me:secret@{address}/f.zip?v=1");
        let info = probe(&engine, &url).await.expect("probe");
        let dir = temp_dir();
        let job = job(&url, &info, &dir.path().join("f.zip"), 4);
        let outcome = RunHarness::new().run(&engine, job).await.expect("run");
        assert_eq!(read_all(&outcome.path), file.as_ref(), "digest {digest}");
        // Never offered before being asked, never wrong.
        assert_eq!(first_had_password.load(Ordering::SeqCst), 0);

        let error = probe(&engine, &format!("http://me:wrong@{address}/f.zip?v=1"))
            .await
            .expect_err("wrong password");
        assert_eq!(error.kind, ErrorKind::LinkExpired);
        assert!(!error.message.contains("wrong"));
    }
}

/// A passive-mode FTP server for one file, with at most `slots` sign-ins at a time.
fn ftp_server(file: Vec<u8>, slots: usize, log: Arc<Mutex<Vec<String>>>) -> String {
    let busy = Arc::new(AtomicUsize::new(0));
    listen(move |mut stream| {
        struct Slot(Arc<AtomicUsize>);
        impl Drop for Slot {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let mut say = stream.try_clone().unwrap();
        let mut say = move |text: &str| {
            let _ = say.write_all(text.as_bytes());
        };
        if busy.fetch_add(1, Ordering::SeqCst) >= slots {
            busy.fetch_sub(1, Ordering::SeqCst);
            say("421 Too many connections\r\n");
            return;
        }
        let _slot = Slot(Arc::clone(&busy));
        say("220-Hello\r\n220 ready\r\n");
        let (mut start, mut data, mut user) = (0usize, None::<TcpListener>, String::new());
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            match stream.read(&mut byte) {
                Ok(1) => {}
                _ => return,
            }
            if byte[0] != b'\n' {
                line.push(byte[0]);
                continue;
            }
            let text = String::from_utf8(std::mem::take(&mut line)).unwrap();
            let text = text.trim_end();
            let (verb, argument) = text.split_once(' ').unwrap_or((text, ""));
            log.lock().unwrap().push(verb.to_string());
            match verb {
                "USER" => {
                    user = argument.to_string();
                    say("331 password?\r\n");
                }
                "PASS" if user == "me" && argument == "p@ss" => say("230 in\r\n"),
                "PASS" => say("530 no\r\n"),
                "OPTS" | "EPSV" => say("500 what\r\n"),
                "TYPE" => say("200 ok\r\n"),
                "SIZE" if argument == "pub/你 好.zip" => say(&format!("213 {}\r\n", file.len())),
                "SIZE" => say("550 no such file\r\n"),
                "MDTM" => say("213 20260101000000\r\n"),
                "REST" => {
                    start = argument.parse().unwrap();
                    say("350 ok\r\n");
                }
                "PASV" => {
                    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                    let port = listener.local_addr().unwrap().port();
                    // A wrong host on purpose: only the port may be used.
                    say(&format!(
                        "227 Passive (10,9,8,7,{},{})\r\n",
                        port / 256,
                        port % 256
                    ));
                    data = Some(listener);
                }
                "RETR" => {
                    let (mut out, _) = data.take().unwrap().accept().unwrap();
                    say("150 here\r\n");
                    let sent = out.write_all(&file[start..]);
                    drop(out);
                    if sent.is_ok() {
                        say("226 done\r\n");
                    }
                }
                _ => say("502 no\r\n"),
            }
        }
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ftp_files_download_in_pieces_and_respect_the_server_limit() {
    let file = pattern(12 * MIB, 5);
    let log = Arc::new(Mutex::new(Vec::new()));
    let address = ftp_server(file.to_vec(), 3, Arc::clone(&log));
    let engine = engine();
    let url = format!("ftp://me:p%40ss@{address}/pub/%E4%BD%A0%20%E5%A5%BD.zip");
    let info = probe(&engine, &url).await.expect("probe");
    assert_eq!(info.file_name, "你 好.zip");
    assert_eq!(info.total, Some(12 * MIB as u64));
    assert!(info.resumable);
    let dir = temp_dir();
    let job = job(&url, &info, &dir.path().join("f.zip"), 6);
    let outcome = RunHarness::new().run(&engine, job).await.expect("run");
    assert_eq!(read_all(&outcome.path), file.as_ref());
    let pieces = log.lock().unwrap().iter().filter(|v| *v == "RETR").count();
    assert!(pieces > 1, "{pieces} transfers");

    let error = probe(&engine, &format!("ftp://me:nope@{address}/pub/x.zip"))
        .await
        .expect_err("wrong password");
    assert_eq!(error.kind, ErrorKind::LinkExpired);
    let error = probe(&engine, &format!("ftp://me:p%40ss@{address}/pub/x.zip"))
        .await
        .expect_err("missing");
    assert_eq!(error.kind, ErrorKind::NotFound);
    let error = probe(
        &engine,
        &format!("ftp://me:p%40ss@{address}/a%0D%0ADELE%20b"),
    )
    .await
    .expect_err("line break");
    assert_eq!(error.kind, ErrorKind::InvalidInput);
    assert!(!log.lock().unwrap().iter().any(|v| v == "DELE"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_connection_count_changes_while_downloading() {
    let server = start_server().await;
    let file = pattern(24 * MIB, 6);
    server.set(
        "/slow",
        Route {
            body: file.clone(),
            bytes_per_sec: Some(MIB as u64),
            ..Route::default()
        },
    );
    let url = server.url("/slow");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let job = job(&url, &info, &dir.path().join("slow.bin"), 2);
    let harness = RunHarness::new();
    let progress = harness.receiver();
    let active = || {
        progress
            .borrow()
            .pieces
            .iter()
            .filter(|p| p.active && p.done < p.end - p.start)
            .count()
    };
    let steer = async {
        assert!(
            wait_until(Duration::from_secs(5), || server.peak_parallel("/slow")
                == 2)
            .await
        );
        harness.connections.send(12).unwrap();
        assert!(
            wait_until(Duration::from_secs(5), || server.peak_parallel("/slow")
                >= 12)
            .await,
            "{} active",
            active()
        );
        harness.connections.send(1).unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let before = progress.borrow().done;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let rate = progress.borrow().done - before;
        assert!(rate < 3 * MIB as u64, "{rate} bytes/s with one connection");
        harness.connections.send(32).unwrap();
    };
    let (outcome, ()) = tokio::join!(harness.run(&engine, job), steer);
    assert_eq!(read_all(&outcome.expect("run").path), file.as_ref());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_connection_is_replaced_when_the_rest_is_done() {
    let file = pattern(8 * MIB, 7);
    let served = file.clone();
    let hung = Arc::new(AtomicUsize::new(0));
    let address = listen(move |mut stream| {
        while let Some((head, _)) = request(&mut stream) {
            let (start, end) = range(&head, served.len());
            if start > 0 && end == served.len() - 1 && hung.fetch_add(1, Ordering::SeqCst) == 0 {
                // Accepts the request and never answers.
                std::thread::sleep(Duration::from_secs(60));
                return;
            }
            answer_range(&mut stream, &head, &served);
        }
    });
    let engine = engine();
    let url = format!("http://{address}/f.zip");
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let job = job(&url, &info, &dir.path().join("f.zip"), 4);
    let started = Instant::now();
    let outcome = RunHarness::new().run(&engine, job).await.expect("run");
    assert_eq!(read_all(&outcome.path), file.as_ref());
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn other_schemes_are_refused() {
    let error = engine()
        .probe(&RequestSpec::new("gopher://127.0.0.1/x"))
        .await
        .expect_err("scheme");
    assert_eq!(error.kind, ErrorKind::InvalidInput);
}

/// Like `answer_range`, at `rate` bytes per second. False when the client went away.
fn answer_slowly(stream: &mut TcpStream, head: &str, file: &[u8], rate: usize) -> bool {
    let (start, end) = range(head, file.len());
    let part = &file[start..=end];
    let _ = write!(
        stream,
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Type: application/zip\r\nETag: \"a\"\r\n\r\n",
        part.len(),
        file.len()
    );
    let started = Instant::now();
    let mut sent = 0;
    for bytes in part.chunks((rate / 50).clamp(200, 64 * 1024)) {
        if stream.write_all(bytes).is_err() {
            return false;
        }
        sent += bytes.len();
        let due = Duration::from_secs_f64(sent as f64 / rate as f64);
        std::thread::sleep(due.saturating_sub(started.elapsed()));
    }
    true
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_slow_connection_does_not_hold_up_the_end() {
    let file = pattern(32 * MIB, 11);
    let served = file.clone();
    let slow = AtomicUsize::new(0);
    let address = listen(move |mut stream| {
        while let Some((head, _)) = request(&mut stream) {
            // The first connection for the last piece only dribbles: over a minute for 2 MiB.
            let (start, end) = range(&head, served.len());
            let last = start == 28 * MIB && end > start;
            let rate = match last && slow.fetch_add(1, Ordering::SeqCst) == 0 {
                true => 30 * 1024,
                false => 4 * MIB,
            };
            if !answer_slowly(&mut stream, &head, &served, rate) {
                return;
            }
        }
    });
    let url = format!("http://{address}/f.zip");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    let dir = temp_dir();
    let started = Instant::now();
    let outcome = RunHarness::new()
        .run(&engine, job(&url, &info, &dir.path().join("f.zip"), 8))
        .await
        .expect("run");
    assert_eq!(read_all(&outcome.path), file.as_ref());
    let took = started.elapsed().as_secs_f64();
    assert!(took < 12.0, "{took:.1} s");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_is_slow_for_everyone_is_not_asked_again() {
    let file = pattern(4 * MIB, 12);
    let served = file.clone();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    let address = listen(move |mut stream| {
        while let Some((head, _)) = request(&mut stream) {
            log.lock().unwrap().push(range(&head, served.len()));
            if !answer_slowly(&mut stream, &head, &served, 100 * 1024) {
                return;
            }
        }
    });
    let url = format!("http://{address}/f.zip");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    asked.lock().unwrap().clear();
    let dir = temp_dir();
    // Eight connections for four pieces: the others wait or take a share.
    let harness = RunHarness::new();
    let ctx = harness.context();
    harness.connections.send_replace(8);
    let outcome = engine
        .run(job(&url, &info, &dir.path().join("f.zip"), 8), ctx)
        .await
        .expect("run");
    assert_eq!(read_all(&outcome.path), file.as_ref());
    // Every request got new bytes up to the end of a piece: none took over from another.
    let mut asked = asked.lock().unwrap().clone();
    let ends: std::collections::HashSet<_> = asked.iter().map(|(_, end)| *end).collect();
    let requests = asked.len();
    asked.sort_unstable();
    asked.dedup();
    assert_eq!(asked.len(), requests, "{asked:?}");
    assert!(requests <= 16, "{asked:?}");
    assert!(ends.len() >= 4);
}

#[tokio::test]
async fn a_socks5_proxy_gets_the_name_of_the_site() {
    let kinds = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&kinds);
    let address = listen(move |mut stream| {
        let mut bytes = [0u8; 300];
        let _ = stream.read(&mut bytes);
        let _ = stream.write_all(&[5, 0]);
        if stream.read(&mut bytes).is_ok_and(|n| n > 3) {
            log.lock().unwrap().push(bytes[3]);
        }
    });
    for fallback in [true, false] {
        let url = format!("socks5://{address}");
        let proxy = sluice_core::ProxySetting::Manual { url };
        let client = sluice_http::build_file_client(&proxy, fallback).expect("client");
        let _ = client.get("http://localhost:9/x").send().await;
    }
    // 1 and 4 would be addresses, 3 is a name.
    assert_eq!(*kinds.lock().unwrap(), [3, 3]);
}
