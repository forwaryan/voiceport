use super::*;

mod trace;
use crate::app_update::{DownloadSnapshot, verify_download};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Instant;

fn wait_for(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "fixture did not make progress");
        thread::sleep(Duration::from_millis(5));
    }
}

fn send_bytes(connection: &mut TcpStream, bytes: &[u8], chunked: bool) {
    if chunked {
        write!(connection, "{:x}\r\n", bytes.len()).unwrap();
    }
    connection.write_all(bytes).unwrap();
    if chunked {
        connection.write_all(b"\r\n").unwrap();
    }
}

#[test]
fn slow_loopback_body_reports_actual_bytes_and_framing() {
    const TOTAL: usize = 4096;
    for (chunked, truncated) in [(false, true), (false, false), (true, false)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/synthetic.zip", listener.local_addr().unwrap());
        let progress = DownloadProgress::default();
        progress.set_total(Some(TOTAL as u64));
        assert_eq!(progress.snapshot().percent(), Some(0));
        let client_progress = progress.clone();
        let client = thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let client = reqwest::Client::builder()
                        .no_proxy()
                        .timeout(Duration::from_secs(8))
                        .build()
                        .unwrap();
                    let response = client.get(url).send().await.unwrap();
                    assert_eq!(response.status(), StatusCode::OK);
                    read_body(response, TOTAL as u64, Some(&client_progress)).await
                })
        });

        let mut accepted = None;
        wait_for(|| {
            accepted = match listener.accept() {
                Ok((stream, _)) => Some(stream),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => None,
                Err(error) => panic!("loopback accept: {error}"),
            };
            accepted.is_some()
        });
        let mut connection = accepted.unwrap();
        connection.set_nonblocking(false).unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut request = BufReader::new(&mut connection);
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(request.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        let framing = if chunked {
            "Transfer-Encoding: chunked".into()
        } else {
            format!("Content-Length: {TOTAL}")
        };
        write!(
            connection,
            "HTTP/1.1 200 OK\r\n{framing}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        send_bytes(&mut connection, &[1; 512], chunked);
        wait_for(|| progress.snapshot().received == 512);
        let first = progress.snapshot();
        assert_eq!(first.percent(), Some(12));
        assert_eq!(first.rate(Instant::now()), None);

        thread::sleep(Duration::from_millis(550));
        send_bytes(&mut connection, &[2; 256], chunked);
        wait_for(|| progress.snapshot().received == 768);
        let second = progress.snapshot();
        let slow = second.rate(Instant::now()).unwrap();
        assert_eq!(second.percent(), Some(18));
        if truncated {
            drop(connection);
            assert!(matches!(
                client.join().unwrap(),
                Err(PublicError::InvalidAsset)
            ));
            assert!(!progress.snapshot().verifying);
            println!(
                "loopback truncated: 512 → 768 B, 12 → 18%, {slow} B/s, failed before verification"
            );
            continue;
        }

        thread::sleep(Duration::from_millis(550));
        send_bytes(&mut connection, &[3; 2048], chunked);
        wait_for(|| progress.snapshot().received == 2816);
        let third = progress.snapshot();
        let fast = third.rate(Instant::now()).unwrap();
        assert!(fast > slow, "{fast} should exceed {slow}");
        assert_eq!(third.percent(), Some(68));
        send_bytes(&mut connection, &[4; TOTAL - 2816], chunked);
        if chunked {
            connection.write_all(b"0\r\n\r\n").unwrap();
        }
        let bytes = client.join().unwrap().unwrap();
        assert_eq!(bytes.len(), TOTAL);
        assert_eq!(progress.snapshot().received, TOTAL as u64);
        assert_eq!(progress.snapshot().percent(), Some(99));
        progress.verifying();
        assert_eq!(progress.snapshot().percent(), Some(100));
        assert_eq!(progress.snapshot().rate(Instant::now()), None);
        println!(
            "loopback {}: 512 → 768 → 2816 → {TOTAL} B, {:?} → {:?} → {:?} → {:?}%, {slow} → {fast} B/s, complete before verification",
            if chunked {
                "chunked"
            } else {
                "known length after retry"
            },
            first.percent(),
            second.percent(),
            third.percent(),
            progress.snapshot().percent(),
        );
    }
}

type Reply = &'static [(u64, &'static str)];
const ARCHIVE_HEADER: &str = "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\n";
const VALID: Reply = &[(0, ARCHIVE_HEADER), (0, "12345678")];
const NO_RESPONSE: Reply = &[(2_000, ARCHIVE_HEADER)];
const NO_BODY: Reply = &[(0, ARCHIVE_HEADER), (2_000, "12345678")];
const PARTIAL_STALL: Reply = &[(0, ARCHIVE_HEADER), (0, "xx"), (2_000, "345678")];
const IDLE: Duration = Duration::from_millis(400);
const TOTAL: Duration = Duration::from_secs(4);

struct ResolverFailure(i32);

impl reqwest::dns::Resolve for ResolverFailure {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        assert_eq!(name.as_str(), "direct.invalid");
        let error = match self.0 {
            0 => io::Error::other("temporary name resolution failure"),
            code => io::Error::from_raw_os_error(code),
        };
        Box::pin(async move { Err(error.into()) })
    }
}

type DownloadResult = (
    std::result::Result<Vec<u8>, PublicError>,
    Vec<String>,
    DownloadSnapshot,
);

async fn fixture_download(
    direct: Option<Reply>,
    asset: Reply,
    deadline: Duration,
) -> DownloadResult {
    fixture_with_resolver(direct, asset, deadline, None).await
}

async fn fixture_with_resolver(
    direct: Option<Reply>,
    asset: Reply,
    deadline: Duration,
    resolver: Option<ResolverFailure>,
) -> DownloadResult {
    fixture_with_progress(
        direct,
        asset,
        deadline,
        resolver,
        DownloadProgress::default(),
    )
    .await
}

async fn fixture_with_progress(
    direct: Option<Reply>,
    asset: Reply,
    deadline: Duration,
    resolver: Option<ResolverFailure>,
    progress: DownloadProgress,
) -> DownloadResult {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpSocket};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    // Keep the port reserved without listening, so the OS refuses the connection.
    let unlistening = direct.is_none().then(|| {
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        socket
    });
    let direct_url = match &unlistening {
        Some(socket) => format!("http://{}/download", socket.local_addr().unwrap()),
        None => format!("{base}/download"),
    };
    let (sent, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let server = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let sent = sent.clone();
            tokio::spawn(async move {
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                let path = line.split_ascii_whitespace().nth(1).unwrap().to_owned();
                let mut accept = false;
                loop {
                    line.clear();
                    assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    assert!(!lower.starts_with("authorization:"));
                    accept |= lower.trim_end() == "accept: application/octet-stream";
                }
                assert!(accept);
                let reply = if path == "/download" {
                    direct.expect("fixture for the direct route")
                } else {
                    asset
                };
                sent.send(path).unwrap();
                for &(delay, bytes) in reply {
                    if delay > 0 {
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                    }
                    // An empty fixture step resets TCP, unlike the ordinary EOF below.
                    if bytes.is_empty() {
                        stream.get_ref().set_zero_linger().unwrap();
                        return;
                    }
                    if stream.get_mut().write_all(bytes.as_bytes()).await.is_err() {
                        return;
                    }
                }
                // Send EOF even if a concurrent fork still holds the socket.
                let _ = stream.get_mut().shutdown().await;
            });
        }
    });
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .read_timeout(IDLE);
    let (client, direct_url) = match resolver {
        Some(error) => (
            client.dns_resolver(std::sync::Arc::new(error)),
            "http://direct.invalid/download".into(),
        ),
        None => (client, direct_url),
    };
    let client = client.build().unwrap();
    progress.set_total(Some(8));
    let start = Instant::now();
    let result = download_public(
        &client,
        &direct_url,
        &format!("{base}/{}", asset_endpoint(23)),
        8,
        &progress,
        deadline,
    )
    .await;
    server.abort();
    let mut paths = Vec::new();
    while let Ok(path) = requests.try_recv() {
        paths.push(path);
    }
    for sample in progress
        .previous_attempt()
        .into_iter()
        .chain([progress.snapshot()])
    {
        eprintln!(
            "attempt={} route={:?} received={}/8 last={:?} outcome={:?}",
            sample.attempt, sample.route, sample.received, sample.last_progress, sample.outcome
        );
    }
    eprintln!(
        "paths={paths:?} idle={IDLE:?} total={deadline:?} actual={:?} result={:?}",
        start.elapsed(),
        result.as_ref().map(Vec::len)
    );
    (result, paths, progress.snapshot())
}

#[tokio::test]
async fn recovery_resolver_only_falls_back_for_connection_failures() {
    let mut failed = Vec::new();
    for code in [
        libc::ECONNREFUSED,
        0,
        libc::ENETDOWN,
        libc::EACCES,
        libc::EINVAL,
    ] {
        let (result, paths, progress) =
            fixture_with_resolver(Some(VALID), VALID, TOTAL, Some(ResolverFailure(code))).await;
        eprintln!("resolver code={code}, API requests={}", paths.len());
        if matches!(code, libc::EACCES | libc::EINVAL) {
            assert_eq!(result, Err(PublicError::Transport));
            assert!(paths.is_empty());
            assert_eq!(progress.attempt, 1);
        } else if result.as_deref() != Ok(b"12345678".as_slice())
            || paths != ["/repos/forwaryan/voiceport/releases/assets/23"]
            || progress.received != 8
            || progress.attempt != 2
        {
            failed.push(code);
        }
    }
    assert!(failed.is_empty(), "missing fallback for {failed:?}");
}

#[tokio::test]
async fn recovery_does_not_retry_a_rejected_tls_handshake() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}/download", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        assert!(stream.read(&mut [0; 8192]).await.unwrap() > 0);
        // TLS fatal handshake_failure alert.
        stream.write_all(&[21, 3, 3, 0, 2, 2, 40]).await.unwrap();
    });
    let progress = DownloadProgress::default();
    progress.set_total(Some(8));
    let client = public_client(None)
        .unwrap()
        .no_proxy()
        .retry(reqwest::retry::never())
        .build()
        .unwrap();
    let result = download_public(&client, &url, &url, 8, &progress, TOTAL).await;
    server.await.unwrap();
    assert_eq!(result, Err(PublicError::Transport));
    assert_eq!(progress.snapshot().attempt, 1);
}

#[tokio::test]
async fn public_direct_and_zero_byte_fallback() {
    let (result, paths, progress) = fixture_download(Some(VALID), NO_RESPONSE, TOTAL).await;
    assert_eq!(result.unwrap(), b"12345678");
    assert_eq!(paths, ["/download"]);
    assert_eq!(progress.percent(), Some(99));

    let (result, paths, progress) = fixture_download(None, VALID, TOTAL).await;
    assert_eq!(result.unwrap(), b"12345678");
    assert_eq!(paths, ["/repos/forwaryan/voiceport/releases/assets/23"]);
    assert_eq!(progress.received, 8);

    for direct in [NO_RESPONSE, NO_BODY] {
        let (result, paths, progress) = fixture_download(Some(direct), VALID, TOTAL).await;
        assert_eq!(result.unwrap(), b"12345678");
        assert_eq!(
            paths,
            ["/download", "/repos/forwaryan/voiceport/releases/assets/23"]
        );
        assert_eq!(progress.received, 8);
    }

    let (result, paths, progress) = fixture_download(Some(NO_RESPONSE), NO_RESPONSE, TOTAL).await;
    assert_eq!(result, Err(PublicError::TimedOut));
    assert_eq!(
        paths,
        ["/download", "/repos/forwaryan/voiceport/releases/assets/23"]
    );
    assert_eq!(progress.received, 0);
    assert!(!progress.verifying);
    assert!(
        public_download_message(result.unwrap_err(), &DownloadProgress::default()).contains("重试")
    );
}

#[tokio::test]
async fn partial_stall_restarts_once_without_reusing_bytes() {
    const RESET: Reply = &[(0, ARCHIVE_HEADER), (0, "xx"), (80, "")];
    for interrupted in [PARTIAL_STALL, RESET] {
        let (result, paths, progress) = fixture_download(Some(interrupted), VALID, TOTAL).await;
        assert_eq!(result.as_deref(), Ok(b"12345678".as_slice()));
        assert_eq!(
            paths,
            ["/download", "/repos/forwaryan/voiceport/releases/assets/23"]
        );
        assert_eq!(progress.attempt, 2);
        assert_eq!(progress.received, 8);
        assert_eq!(progress.outcome, Some(TransferOutcome::Received));
        assert!(!progress.verifying);
    }
    let (result, paths, progress) =
        fixture_download(Some(PARTIAL_STALL), PARTIAL_STALL, TOTAL).await;
    assert_eq!(result, Err(PublicError::TimedOut));
    assert_eq!(paths.len(), 2);
    assert_eq!(progress.received, 2);
    assert!(!progress.verifying);
}

#[tokio::test]
async fn public_transfer_separates_idle_and_elapsed_timeouts() {
    const SLOW: Reply = &[
        (0, ARCHIVE_HEADER),
        (0, "12"),
        (180, "34"),
        (180, "56"),
        (180, "78"),
    ];
    const STALL: Reply = &[(0, ARCHIVE_HEADER), (0, "12"), (2_000, "345678")];
    let (result, paths, _) = fixture_download(Some(SLOW), VALID, TOTAL).await;
    assert_eq!(result.unwrap(), b"12345678");
    assert_eq!(paths, ["/download"]);
    let (result, paths, progress) = fixture_download(Some(NO_RESPONSE), SLOW, TOTAL).await;
    assert_eq!(result.unwrap(), b"12345678");
    assert_eq!(paths.len(), 2);
    assert_eq!(progress.received, 8);

    // When the total budget runs out first, even a healthy fallback cannot be used.
    let (result, paths, progress) =
        fixture_download(Some(STALL), VALID, Duration::from_millis(250)).await;
    assert_eq!(result, Err(PublicError::Deadline));
    assert_eq!(paths, ["/download"]);
    assert_eq!(progress.received, 2);
    assert_eq!(progress.percent(), Some(25));

    // The first route uses 400 ms of a shared budget. The fallback is still
    // sending within each idle interval when the total deadline ends it.
    let (result, paths, progress) =
        fixture_download(Some(NO_RESPONSE), SLOW, Duration::from_millis(700)).await;
    assert_eq!(result, Err(PublicError::Deadline));
    assert_eq!(paths.len(), 2);
    assert!((1..8).contains(&progress.received));
    assert!(!progress.verifying);
}

#[tokio::test]
async fn public_bad_http_response_does_not_trigger_fallback() {
    const MALFORMED: Reply = &[(
        0,
        "HTTP/1.1 200 OK\r\nContent-Length: nope\r\nConnection: close\r\n\r\n",
    )];
    const NOT_FOUND: Reply = &[(
        0,
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )];
    const RATE_LIMIT: Reply = &[(
        0,
        "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )];
    for (reply, expected) in [
        (MALFORMED, PublicError::Response),
        (NOT_FOUND, PublicError::Restricted),
        (RATE_LIMIT, PublicError::RateLimited),
        (&[(0, ARCHIVE_HEADER)][..], PublicError::InvalidAsset),
    ] {
        let (result, paths, progress) = fixture_download(Some(reply), VALID, TOTAL).await;
        assert_eq!(paths, ["/download"], "{result:?}, {} B", progress.received);
        assert_eq!(result, Err(expected));
        assert_eq!(progress.received, 0);
        assert!(!progress.verifying);
    }
}

#[tokio::test]
async fn public_invalid_asset_is_not_retried_or_promoted_to_verification() {
    const SHORT_HEADER: Reply = &[(
        0,
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n12",
    )];
    const TRUNCATED: Reply = &[(0, ARCHIVE_HEADER), (10, "12")];
    const OVERSIZED: Reply = &[(0, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n123456789")];
    const JSON: Reply = &[(
        0,
        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.github+json; charset=utf-8\r\nContent-Length: 8\r\nConnection: close\r\n\r\n{\"id\":1}",
    )];
    const PARTIAL: Reply = &[(
        0,
        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-1/8\r\nContent-Length: 2\r\nConnection: close\r\n\r\n12",
    )];
    const HTML_STALL: Reply = &[
        (
            0,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 8\r\n\r\n<html>",
        ),
        (2_000, ".."),
    ];
    const ENCODED: Reply = &[(
        0,
        "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 8\r\n\r\n12345678",
    )];
    for reply in [
        SHORT_HEADER,
        TRUNCATED,
        OVERSIZED,
        JSON,
        PARTIAL,
        HTML_STALL,
        ENCODED,
    ] {
        let (result, paths, progress) = fixture_download(Some(reply), VALID, TOTAL).await;
        assert_eq!(result, Err(PublicError::InvalidAsset));
        assert_eq!(paths, ["/download"]);
        assert!(progress.received <= 8);
        assert!(!progress.verifying);
        assert_eq!(
            public_download_message(result.unwrap_err(), &DownloadProgress::default()),
            INVALID_DOWNLOAD
        );
    }
    // All expected bytes arrived, but the stream lacks the terminating chunk.
    const MISSING_END: Reply = &[
        (
            0,
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\n12345678\r\n",
        ),
        (2_000, "0\r\n\r\n"),
    ];
    let (result, paths, progress) = fixture_download(Some(MISSING_END), VALID, TOTAL).await;
    assert_eq!(result, Err(PublicError::TimedOut));
    assert_eq!(progress.percent(), Some(99));
    assert_eq!(paths, ["/download"]);
    let (result, paths, _) = fixture_download(Some(NO_RESPONSE), JSON, TOTAL).await;
    assert_eq!(result, Err(PublicError::InvalidAsset));
    assert_eq!(paths.len(), 2);

    let mut update = Update {
        version: "0.3.27".into(),
        tag: "v0.3.27".into(),
        asset_name: "VoicePort-v0.3.27-macos-arm64.zip".into(),
        id: 23,
        digest: [0; 32],
        bytes: 8,
        source: Source::Public,
    };
    for (direct, expected_requests) in [(VALID, 1), (NO_RESPONSE, 2), (PARTIAL_STALL, 2)] {
        let (result, paths, _) = fixture_download(Some(direct), VALID, TOTAL).await;
        assert_eq!(paths.len(), expected_requests);
        let bytes = result.unwrap();
        update.digest = [0; 32];
        assert!(matches!(
            verify_download(&bytes, &update),
            Err((
                crate::app_update::HASH_MISMATCH,
                crate::app_update::UpdateFailure::Verification
            ))
        ));
        update
            .digest
            .copy_from_slice(ring::digest::digest(&ring::digest::SHA256, b"12345678").as_ref());
        assert!(verify_download(&bytes, &update).is_ok());
    }
}

#[test]
fn asset_redirects_allow_only_the_official_https_hosts_and_bounded_hops() {
    for host in [
        "release-assets.githubusercontent.com",
        "objects.githubusercontent.com",
    ] {
        let url = Url::parse(&format!("https://{host}/asset")).unwrap();
        assert!(allowed_asset_redirect(&url, 3));
        assert!(!allowed_asset_redirect(&url, 4));
    }
    for url in [
        "http://release-assets.githubusercontent.com/asset",
        "https://release-assets.githubusercontent.com:8443/asset",
        "https://user:pass@release-assets.githubusercontent.com/asset",
        "https://release-assets.githubusercontent.com.example.org/asset",
        "https://api.github.com/repos/forwaryan/voiceport/releases/assets/23",
        "https://github.com/other/repo/releases/download/v1/asset",
    ] {
        assert!(
            !allowed_asset_redirect(&Url::parse(url).unwrap(), 1),
            "{url}"
        );
    }
}

fn assert_reaped(pid: libc::pid_t) {
    assert!(pid > 0);
    // SAFETY: waitid writes to valid storage. WNOWAIT leaves any child untouched.
    let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
    let status = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    let error = io::Error::last_os_error();
    assert_eq!(status, -1, "child {pid} was not reaped");
    assert_eq!(error.raw_os_error(), Some(libc::ECHILD));
}

// Use the same monotonic clock on both sides of fork. The retry timestamp
// precedes the production idle timer, which starts after spawn returns.
fn monotonic_ns() -> io::Result<u64> {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes to a valid timespec and is async-signal-safe.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64)
}

fn fixture_cli(
    first: &str,
    second: &str,
    idle: Duration,
    total: Duration,
) -> (Result<Vec<u8>>, DownloadProgress, bool) {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;

    let temp = tempfile::tempdir().unwrap();
    let first_launch = fs::File::create(temp.path().join("first")).unwrap();
    let retry_launch = fs::File::create(temp.path().join("retry_pid")).unwrap();
    let retry_clock = fs::File::create(temp.path().join("retry_clock")).unwrap();
    let mut command = Command::new("/bin/sh");
    // Record the child before spawn returns, outside the shell idle budget.
    // SAFETY: The closure owns the descriptors and only uses async-signal-safe
    // syscalls and stack storage between fork and exec.
    unsafe {
        command.pre_exec(move || {
            let first = first_launch.as_raw_fd();
            let offset = libc::lseek(first, 0, libc::SEEK_CUR);
            if offset < 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = if offset == 0 {
                first
            } else {
                let stamp = monotonic_ns()?.to_ne_bytes();
                let written =
                    libc::write(retry_clock.as_raw_fd(), stamp.as_ptr().cast(), stamp.len());
                if written != stamp.len() as isize {
                    return Err(io::Error::from_raw_os_error(libc::EIO));
                }
                retry_launch.as_raw_fd()
            };
            // Format the positive PID without allocating in the forked child.
            let mut pid = libc::getpid();
            let mut buf = [b'\n'; 11];
            let mut pos = buf.len() - 1;
            while pid > 0 {
                pos -= 1;
                buf[pos] = b'0' + (pid % 10) as u8;
                pid /= 10;
            }
            let record = &buf[pos..];
            let written = libc::write(fd, record.as_ptr().cast(), record.len());
            if written != record.len() as isize {
                return Err(io::Error::from_raw_os_error(libc::EIO));
            }
            Ok(())
        });
    }
    command
        .env_clear()
        .current_dir(temp.path())
        .arg("-c")
        .arg(format!(
            r#"
            if test -s retry_pid; then
                read -r pid < first || exit 6
                if test "$pid" != "$$" && kill -0 "$pid" 2>/dev/null; then
                    owner=$(/bin/ps -p "$pid" -o ppid=) || exit 6
                    test "$((owner))" != "$PPID" || exit 7
                fi
                printf '%s\n' "$$" >> retry || exit 8
                {second}
            else
                {first}
            fi"#
        ));
    let progress = DownloadProgress::default();
    progress.set_total(Some(8));
    let start = Instant::now();
    let result = cli_archive(&mut command, 8, &progress, idle, total);
    let finished = monotonic_ns().unwrap();
    let last = progress.snapshot();
    let first_pid = fs::read_to_string(temp.path().join("first")).expect("first launch");
    assert_reaped(first_pid.strip_suffix('\n').unwrap().parse().unwrap());
    let retries = fs::read_to_string(temp.path().join("retry_pid")).expect("retry launches");
    let clock = fs::read(temp.path().join("retry_clock")).expect("retry timestamp");
    let launched = !retries.is_empty();
    if launched {
        let started = u64::from_ne_bytes(clock.try_into().expect("one retry timestamp"));
        let elapsed = Duration::from_nanos(finished.checked_sub(started).unwrap());
        if last.outcome == Some(TransferOutcome::TimedOut) && last.received == 0 {
            assert!(elapsed >= idle, "retry timed out after {elapsed:?}");
        }
        assert_eq!(last.attempt, 2);
        assert_reaped(retries.strip_suffix('\n').unwrap().parse().unwrap());
        match fs::read_to_string(temp.path().join("retry")) {
            Ok(marker) => assert_eq!(marker, retries),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                assert_eq!(last.received, 0);
                match last.outcome {
                    Some(TransferOutcome::TimedOut) => assert!(elapsed >= idle),
                    Some(TransferOutcome::Deadline) => assert!(start.elapsed() >= total),
                    _ => panic!("missing retry marker: {error}"),
                }
            }
            Err(error) => panic!("read retry marker: {error}"),
        }
    } else {
        assert!(clock.is_empty());
        assert!(!temp.path().join("retry").try_exists().unwrap());
        if last.attempt == 2 {
            assert_eq!(last.outcome, Some(TransferOutcome::Deadline));
            assert_eq!(last.received, 0);
            assert!(start.elapsed() >= total);
        }
    }
    eprintln!(
        "cli {first:?} elapsed={:?} tries={} received={}/8 outcome={:?} idle={idle:?} total={total:?}",
        start.elapsed(),
        last.attempt,
        last.received,
        last.outcome
    );
    (result, progress, launched)
}

// Cumulative bytes, pipe read time and consumer time in ms. Reads with the
// same consumer time must all complete before the single wakeup is taken.
fn scheduled_cli(chunks: &[(u64, u64, u64)]) -> (Result<Vec<u8>>, DownloadProgress) {
    scheduled_with_progress(chunks, DownloadProgress::default())
}

fn scheduled_with_progress(
    chunks: &[(u64, u64, u64)],
    progress: DownloadProgress,
) -> (Result<Vec<u8>>, DownloadProgress) {
    let current = std::cell::Cell::new(0);
    progress.set_total(Some(8));
    let result = cli_attempts(
        8,
        &progress,
        || current.get() >= 900,
        || {
            if progress.snapshot().attempt == 2 {
                progress.received(8);
                return Ok(b"12345678".to_vec());
            }
            scheduled_read(&progress, Instant::now(), &current, chunks).map(|(bytes, _)| bytes)
        },
    );
    (result, progress)
}

// Both attempts use the same clock origin. With no more pipe events, advance
// by the timeout requested by receive_output, including a shortened final wait.
fn scheduled_read(
    progress: &DownloadProgress,
    start: Instant,
    current: &std::cell::Cell<u64>,
    chunks: &[(u64, u64, u64)],
) -> io::Result<(Vec<u8>, Instant)> {
    use crate::app_update::{CommandOutput, receive_output};
    use std::sync::{Mutex, mpsc};
    let at = |ms| start + Duration::from_millis(ms);
    let deadline = at(900);
    let idle = Duration::from_millis(200);
    let (tx, rx) = mpsc::sync_channel(1);
    let output = Mutex::new(CommandOutput {
        snapshot: progress.snapshot(),
        until: deadline.min(at(current.get()) + idle),
        result: None,
    });
    let mut batches = chunks.chunk_by(|a, b| a.2 == b.2);
    let wait = |timeout: Duration| {
        let Some(batch) = batches.next() else {
            current.set(current.get() + u64::try_from(timeout.as_millis()).unwrap());
            return Err(mpsc::RecvTimeoutError::Timeout);
        };
        let mut state = output.lock().unwrap();
        for &(count, read, consumed) in batch {
            assert!(read <= consumed && current.get() <= consumed);
            current.set(consumed);
            if let Err(err) = state.received(count, at(read), idle, deadline, &tx) {
                state.result = Some(Err(err));
                break;
            }
            if count == 8 {
                state.result = Some(Ok(b"12345678".to_vec()));
            }
        }
        rx.recv_timeout(Duration::ZERO)
    };
    receive_output(
        &output,
        wait,
        deadline,
        Some(progress),
        || at(current.get()),
    )
}

#[test]
fn recovery_cli_uses_pipe_read_times_even_when_the_consumer_is_late() {
    // 12, 34, 5678 at 120 ms intervals cross the first 200 ms cutoff.
    // The last two cases delay the consumer past the previous cutoff.
    for chunks in [
        &[(2, 0, 0), (4, 120, 120), (8, 240, 240)][..],
        &[(2, 6, 6), (8, 24, 285)],
        &[(2, 1, 1), (4, 2, 266), (8, 3, 266)],
    ] {
        let (result, progress) = scheduled_cli(chunks);
        assert_eq!(result.unwrap(), b"12345678");
        let last = progress.snapshot();
        assert_eq!(last.attempt, 1);
        assert_eq!(last.outcome, Some(TransferOutcome::Received));
        assert_eq!(last.received, 8);
        assert!(!last.verifying);
    }
}

#[test]
fn recovery_cli_full_slot_preserves_rate_and_the_first_missed_cutoff() {
    let mut chunks = std::array::from_fn::<_, 8, _>(|i| (i as u64 + 1, i as u64 * 100, 850));
    let before = Instant::now();
    let (result, progress) = scheduled_cli(&chunks);
    assert_eq!(result.unwrap(), b"12345678");
    let last = progress.snapshot();
    assert_eq!((last.attempt, last.received), (1, 8));
    let read = Duration::from_millis(700);
    assert!((read..=read + before.elapsed()).contains(&last.last_progress.unwrap()));
    assert_eq!(last.rate(before + read), Some(10.0));

    // A gap exactly at the cutoff followed by a fast final chunk must stay a stall.
    chunks[6].1 = 700;
    chunks[7].1 = 710;
    let before = Instant::now();
    let (result, progress) = scheduled_cli(&chunks);
    assert_eq!(result.unwrap(), b"12345678");
    assert_eq!(progress.snapshot().attempt, 2);
    let first = progress.previous_attempt().unwrap();
    assert_eq!(first.outcome, Some(TransferOutcome::TimedOut));
    assert_eq!(first.received, 6);
    let read = Duration::from_millis(500);
    assert!((read..=read + before.elapsed()).contains(&first.last_progress.unwrap()));
    assert_eq!(first.rate(before + read), Some(10.0));
}

#[test]
fn recovery_cli_delayed_consumption_cannot_extend_idle_or_total_time() {
    // A 260 ms gap is a stall even if the receiver processes both events late.
    let (result, progress) = scheduled_cli(&[(2, 0, 0), (4, 120, 280), (8, 380, 400)]);
    assert_eq!(result.unwrap(), b"12345678");
    let first = progress.previous_attempt().unwrap();
    assert_eq!(first.received, 4);
    assert_eq!(first.outcome, Some(TransferOutcome::TimedOut));
    assert_eq!(progress.snapshot().attempt, 2);

    let (result, progress) = scheduled_cli(&[(2, 6, 6), (8, 24, 901)]);
    assert!(result.is_err());
    assert_eq!(progress.snapshot().attempt, 1);
    assert_eq!(progress.snapshot().outcome, Some(TransferOutcome::Deadline));
    assert_eq!(progress.snapshot().received, 2);
}

#[test]
fn recovery_cli_idle_follows_progress_across_stdout_eof() {
    use TransferOutcome::{CliFailure, InvalidAsset, Received};
    let mut failed = Vec::new();
    for (first, attempts, outcome) in [
        ("printf xx; exec /bin/sleep 3", 2, Received),
        ("printf xx; exec 1>&-; exec /bin/sleep 3", 2, Received),
        ("exec 1>&-; exec /bin/sleep 3", 2, Received),
        ("printf 12345678", 1, Received),
        ("printf xx; exit 1", 1, CliFailure),
        ("printf xx", 1, InvalidAsset),
        ("printf 12345678; exec /bin/sleep .36", 1, Received),
        (
            "printf 12345678; exec 1>&-; exec /bin/sleep .36",
            1,
            Received,
        ),
        ("printf 12345678; exec 1>&-; exit 1", 1, CliFailure),
    ] {
        let (result, progress, launched) = fixture_cli(
            first,
            "printf 12345678",
            Duration::from_millis(200),
            Duration::from_millis(900),
        );
        assert_eq!(launched, attempts == 2);
        let last = progress.snapshot();
        assert!(!last.verifying);
        if last.attempt != attempts
            || last.outcome != Some(outcome)
            || (outcome == Received) != (result.as_deref() == Ok(b"12345678".as_slice()))
        {
            failed.push(first);
        }
    }
    assert!(failed.is_empty(), "unexpected CLI result for {failed:?}");
}

#[test]
fn cli_stall_reaps_the_child_and_restarts_only_once() {
    for second in ["printf 12345678", "exec /bin/sleep 4", "printf 12; exit 1"] {
        let (result, progress, launched) =
            fixture_cli("printf xx; exec /bin/sleep 4", second, IDLE, TOTAL);
        assert!(launched);
        let first = progress.previous_attempt().unwrap();
        let last = progress.snapshot();
        assert_eq!(first.route, Some(DownloadRoute::GithubCli));
        assert_eq!(first.outcome, Some(TransferOutcome::TimedOut));
        assert_eq!(first.received, 2);
        assert!(first.last_progress.is_some());
        assert_eq!(last.attempt, 2);
        match second {
            "printf 12345678" => assert_eq!(result.unwrap(), b"12345678"),
            "exec /bin/sleep 4" => assert!(result.unwrap_err().contains("下载中断")),
            _ => assert!(result.unwrap_err().contains("CLI 下载失败")),
        }
    }
}

#[test]
fn cli_does_not_retry_rejection_invalid_output_or_elapsed_deadline() {
    for (script, expected) in [
        ("printf xx; exit 1", TransferOutcome::CliFailure),
        ("printf xx", TransferOutcome::InvalidAsset),
        ("printf 123456789", TransferOutcome::InvalidAsset),
        ("printf 12; exec /bin/sleep 4", TransferOutcome::Deadline),
    ] {
        let progress = DownloadProgress::default();
        progress.set_total(Some(8));
        let mut command = Command::new("/bin/sh");
        command.env_clear().args(["-c", script]);
        assert!(cli_archive(&mut command, 8, &progress, IDLE, Duration::from_millis(250)).is_err());
        assert_eq!(progress.snapshot().outcome, Some(expected));
        assert_eq!(progress.snapshot().attempt, 1);
        assert!(!progress.snapshot().verifying);
    }
}

#[test]
fn cli_retry_waits_for_complete_output_only_until_the_shared_deadline() {
    // The first stall consumes at least 200 ms. The second child would exit
    // successfully within a fresh 900 ms budget, but cannot finish in 700 ms.
    let total = Duration::from_millis(900);
    let start = Instant::now();
    let (result, progress, launched) = fixture_cli(
        "printf 12; exec /bin/sleep 3",
        "printf 12345678; exec 1>&-; exec /bin/sleep .8",
        Duration::from_millis(200),
        total,
    );
    assert!(result.is_err());
    let last = progress.snapshot();
    assert!(!last.verifying);
    match progress.previous_attempt() {
        None => {
            assert!(!launched);
            assert_eq!(last.attempt, 1);
            assert!(matches!(last.received, 0 | 2));
            assert_eq!(last.outcome, Some(TransferOutcome::Deadline));
            assert!(start.elapsed() >= total);
        }
        Some(first) => {
            assert_eq!(first.attempt, 1);
            assert_eq!(first.outcome, Some(TransferOutcome::TimedOut));
            assert!(matches!(first.received, 0 | 2));
            assert_eq!(last.attempt, 2);
            // A read can miss the idle cutoff or publication can miss the total
            // deadline. A complete published body must still await exit.
            match (launched, last.received, last.outcome) {
                (true, 0, Some(TransferOutcome::TimedOut)) => {
                    assert!(last.last_progress.is_none());
                }
                (_, 0, Some(TransferOutcome::Deadline)) => {
                    assert!(last.last_progress.is_none());
                    assert!(start.elapsed() >= total);
                }
                (true, 8, Some(TransferOutcome::Deadline)) => {
                    assert!(last.last_progress.is_some());
                    assert!(start.elapsed() >= total);
                }
                stage => panic!("unexpected retry stage: {stage:?}"),
            }
        }
    }
}

#[test]
fn cli_timeout_classified_at_the_shared_deadline_does_not_restart() {
    let progress = DownloadProgress::default();
    progress.set_total(Some(8));
    let current = std::cell::Cell::new(0);
    let result = cli_attempts(
        8,
        &progress,
        || current.get() >= 900,
        || {
            assert_eq!(progress.snapshot().attempt, 1);
            let result = scheduled_read(&progress, Instant::now(), &current, &[(2, 0, 0)]);
            assert_eq!(current.get(), 200);
            assert_eq!(result.as_ref().unwrap_err().kind(), io::ErrorKind::TimedOut);
            // Cleanup consumed the rest of the budget before classification.
            current.set(900);
            result.map(|(bytes, _)| bytes)
        },
    );
    assert!(result.is_err());
    assert!(progress.previous_attempt().is_none());
    let last = progress.snapshot();
    assert_eq!((last.attempt, last.received), (1, 2));
    assert_eq!(last.outcome, Some(TransferOutcome::Deadline));
    assert!(!last.verifying);
}

#[test]
fn cli_retry_uses_the_remaining_budget_at_each_boundary() {
    use TransferOutcome::{Deadline, TimedOut};
    for (first_read, restart, received, read, consumed, published, end, outcome) in [
        (0, 200, 8, 250, 250, 8, 900, Deadline),
        (0, 200, 2, 250, 250, 2, 450, TimedOut),
        (0, 800, 2, 850, 850, 2, 900, Deadline),
        (0, 900, 0, 900, 900, 0, 900, Deadline),
        (0, 200, 8, 250, 900, 0, 900, Deadline),
        (200, 200, 8, 250, 250, 8, 900, Deadline),
        (0, 200, 8, 400, 400, 0, 400, TimedOut),
    ] {
        let progress = DownloadProgress::default();
        progress.set_total(Some(8));
        let current = std::cell::Cell::new(0);
        let start = Instant::now();
        let mut launches = 0;
        let result = cli_attempts(
            8,
            &progress,
            || current.get() >= 900,
            || {
                if progress.snapshot().attempt == 1 {
                    launches += 1;
                    return scheduled_read(
                        &progress,
                        start,
                        &current,
                        &[(2, first_read, first_read)],
                    )
                    .map(|(bytes, _)| bytes);
                }
                assert_eq!(progress.snapshot().attempt, 2);
                assert_eq!(current.get(), 200);
                // Scheduling can consume the remaining budget after begin_attempt.
                current.set(restart);
                if current.get() >= 900 {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                launches += 1;
                let (bytes, until) =
                    scheduled_read(&progress, start, &current, &[(received, read, consumed)])?;
                // The complete body reached EOF, but the child never exits.
                assert_eq!(bytes, b"12345678");
                assert_eq!(until, start + Duration::from_millis(900));
                current.set(u64::try_from(until.duration_since(start).as_millis()).unwrap());
                Err(io::ErrorKind::TimedOut.into())
            },
        );
        assert!(result.is_err());
        assert_eq!(current.get(), end);
        assert_eq!(launches, if restart == 900 { 1 } else { 2 });
        let first = progress.previous_attempt().unwrap();
        assert_eq!(first.attempt, 1);
        assert_eq!(first.received, if first_read == 0 { 2 } else { 0 });
        assert_eq!(first.outcome, Some(TimedOut));
        let last = progress.snapshot();
        assert_eq!((last.attempt, last.received), (2, published));
        assert_eq!(last.outcome, Some(outcome));
        assert!(!last.verifying);
    }
}

#[test]
fn gh_reports_stdout_with_asset_size_and_requires_a_successful_exit() {
    let home = tempfile::tempdir().unwrap();
    let gh = home.path().join("fixture-gh");
    fs::write(&gh, concat!(
        "#!/bin/sh\n",
        "[ \"$*\" = 'api --hostname github.com --method GET repos/forwaryan/voiceport/releases/assets/23 --header Accept: application/octet-stream' ] || exit 4\n",
        "printf 12\n",
        "i=0\n",
        "while [ ! -f \"$HOME/continue\" ]; do\n",
        "  [ \"$i\" -lt 250 ] || exit 2\n",
        "  i=$((i + 1))\n",
        "  /bin/sleep .02\n",
        "done\n",
        "printf 345678\n",
        "exit 1\n",
    )).unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();
    let update = Update {
        version: "0.3.14".into(),
        tag: "v0.3.14".into(),
        asset_name: "VoicePort-macos-arm64.zip".into(),
        id: 23,
        digest: [0; 32],
        bytes: 8,
        source: Source::Cli(gh),
    };
    let progress = DownloadProgress::default();
    let result = thread::scope(|scope| {
        let worker = scope.spawn(|| download(home.path(), &update, &progress));
        wait_for(|| progress.snapshot().received > 0);
        let first = progress.snapshot();
        assert_eq!(first.received, 2);
        assert_eq!(first.percent(), Some(25));
        assert_eq!(first.rate(Instant::now()), None);
        thread::sleep(Duration::from_millis(550));
        fs::write(home.path().join("continue"), []).unwrap();
        worker.join().unwrap()
    });
    assert!(result.is_err());
    let last = progress.snapshot();
    assert_eq!(last.received, 8);
    assert_eq!(last.percent(), Some(99));
    assert!(last.rate(Instant::now()).is_some_and(|rate| rate > 0.0));
    assert!(!last.verifying);
    println!("synthetic gh: 2 → 8 B, 25 → 99%, nonzero exit blocked verification");
}

#[tokio::test]
async fn public_requests_use_https_connect_and_never_retry_proxy_rejection() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let client = public_client(Some(test_proxy(proxy)))
        .unwrap()
        .build()
        .unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = tokio::io::BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim_end(), "CONNECT api.github.com:443 HTTP/1.1");
        stream
            .get_mut()
            .write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n")
            .await
            .unwrap();
        listener
    });
    let result = public_metadata(
        &client,
        "https://api.github.com/releases/latest",
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(result, Err(PublicError::Transport));
    let listener = server.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(20), listener.accept())
            .await
            .is_err()
    );
}

fn test_proxy(address: impl Into<String>) -> UpdateProxy {
    UpdateProxy::new(address.into(), Vec::new(), "")
}

#[tokio::test]
async fn system_exceptions_and_no_proxy_apply_per_host_without_bypassing_the_api() {
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let proxy = UpdateProxy::new(
        format!("http://{address}"),
        vec!["github.com", "release-assets.githubusercontent.com"],
        "objects.githubusercontent.com:443",
    );
    assert_routes(
        &listener,
        proxy,
        "release-assets.githubusercontent.com,objects.githubusercontent.com",
        &["github.com", ASSET_HOSTS[0], ASSET_HOSTS[1]],
    )
    .await;
    for (rules, cli, direct) in [
        (
            "api.github.com:443",
            "api.github.com",
            &["api.github.com"][..],
        ),
        ("api.github.com:80", "", &[]),
        (
            " .GITHUB.COM, unrelated.test ",
            "api.github.com",
            &["api.github.com"],
        ),
        (
            "github.com",
            "api.github.com",
            &["api.github.com", "github.com"],
        ),
        (
            "*.githubusercontent.com:443",
            "release-assets.githubusercontent.com,objects.githubusercontent.com",
            &ASSET_HOSTS,
        ),
        (
            "*",
            "api.github.com,release-assets.githubusercontent.com,objects.githubusercontent.com",
            &UPDATE_HOSTS,
        ),
        ("", "", &[]),
    ] {
        let proxy = UpdateProxy::new(format!("http://{address}"), Vec::new(), rules);
        assert_routes(&listener, proxy, cli, direct).await;
    }
}

async fn assert_routes(
    listener: &tokio::net::TcpListener,
    proxy: UpdateProxy,
    cli: &str,
    direct: &[&str],
) {
    use tokio::io::AsyncReadExt;
    let command = github(
        Path::new("/gh"),
        Path::new("/home"),
        LATEST,
        "Accept: */*",
        Some(proxy.clone()),
    )
    .unwrap();
    let bypass = command
        .get_envs()
        .find(|(key, _)| *key == "NO_PROXY")
        .and_then(|(_, value)| value);
    assert_eq!(bypass, (!cli.is_empty()).then(|| std::ffi::OsStr::new(cli)));
    let address = listener.local_addr().unwrap();
    let mut builder = public_client(Some(proxy)).unwrap();
    for host in UPDATE_HOSTS {
        builder = builder.resolve(host, address);
    }
    let client = builder.build().unwrap();
    for host in UPDATE_HOSTS {
        let request = client.get(format!("https://{host}/")).send();
        let observe = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut prefix = [0; 7];
            stream.read_exact(&mut prefix).await.unwrap();
            if direct.contains(&host) {
                assert_eq!(prefix[0], 0x16, "expected direct TLS for {host}");
            } else {
                assert_eq!(&prefix, b"CONNECT", "expected proxy for {host}");
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(request, observe)
        })
        .await
        .unwrap();
        assert!(result.is_err());
    }
}

#[test]
fn bypass_prefers_nonempty_uppercase_and_falls_back_to_lowercase() {
    for (upper, lower, expected) in [
        (Some("api.github.com:443"), Some("*"), "api.github.com:443"),
        (Some(""), Some(".github.com"), ".github.com"),
        (None, Some("*"), "*"),
        (Some(""), Some(""), ""),
        (None, None, ""),
    ] {
        let read = |key: &str| match key {
            "NO_PROXY" => upper.map(String::from),
            "no_proxy" => lower.map(String::from),
            _ => panic!("unexpected variable"),
        };
        assert_eq!(environment_bypass(read), expected);
    }
}

#[test]
fn gh_uses_explicit_https_then_all_proxy_for_both_requests() {
    let mut env = std::collections::HashMap::from([
        ("VOICEPORT_HTTPS_PROXY", "http://ignored.test:1"),
        ("all_proxy", "http://all-lower.test:2"),
        ("ALL_PROXY", "http://all.test:3"),
        ("https_proxy", "http://https-lower.test:4"),
        ("HTTPS_PROXY", "http://https.test:5"),
    ]);
    for key in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
        let proxy = environment_proxy(|name| env.get(name).map(Into::into)).map(test_proxy);
        for endpoint in [LATEST, &asset_endpoint(7)] {
            let command = github(
                Path::new("/gh"),
                Path::new("/home"),
                endpoint,
                "Accept: */*",
                proxy.clone(),
            )
            .unwrap();
            let actual = command
                .get_envs()
                .find(|(name, _)| *name == "HTTPS_PROXY")
                .unwrap()
                .1;
            assert_eq!(actual, Some(std::ffi::OsStr::new(env[key])));
        }
        env.remove(key);
    }
    assert!(environment_proxy(|name| env.get(name).map(Into::into)).is_none());
}

#[test]
fn gh_rejects_credentials_and_invalid_proxies_instead_of_connecting_directly() {
    for address in [
        "http://user:secret@proxy.test",
        "http://:secret@proxy.test",
        "bad host",
        "socks5://proxy.test",
    ] {
        let error = github(
            Path::new("/gh"),
            Path::new("/home"),
            LATEST,
            "Accept: */*",
            Some(test_proxy(address)),
        )
        .unwrap_err();
        assert!(!error.contains(address));
    }
}

#[test]
fn gh_receives_only_the_configured_proxy_and_minimal_environment() {
    let proxy = "http://127.0.0.1:12345";
    let command = github(
        Path::new("/gh"),
        Path::new("/home"),
        LATEST,
        "Accept: application/vnd.github+json",
        Some(test_proxy(proxy)),
    )
    .unwrap();
    let env: std::collections::HashMap<_, _> = command.get_envs().collect();
    assert_eq!(
        env[std::ffi::OsStr::new("HTTPS_PROXY")],
        Some(std::ffi::OsStr::new(proxy))
    );
    for key in [
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "ALL_PROXY",
        "VOICEPORT_HTTPS_PROXY",
    ] {
        assert!(!env.contains_key(std::ffi::OsStr::new(key)));
    }
}

#[tokio::test]
async fn metadata_retries_only_transient_errors_within_one_deadline() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let client = Client::builder()
        .no_proxy()
        .retry(reqwest::retry::never())
        .read_timeout(Duration::from_millis(100))
        .build()
        .unwrap();
    let success = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
    let limited = "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n";
    let partial = "HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nold";
    for (replies, budget, expected) in [
        (vec![partial, success], 1000, Ok(b"{}".to_vec())),
        (vec![partial, partial], 1000, Err(PublicError::TimedOut)),
        (vec![partial, partial], 150, Err(PublicError::Deadline)),
        (vec![limited], 1000, Err(PublicError::RateLimited)),
        (
            vec!["HTTP/1.1 200 OK\r\nContent-Length: bad\r\n\r\n"],
            1000,
            Err(PublicError::Response),
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/latest", listener.local_addr().unwrap());
        let count = replies.len();
        let server = tokio::spawn(async move {
            let mut held = Vec::new();
            for reply in replies {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = tokio::io::BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert_eq!(line.trim_end(), "GET /latest HTTP/1.1");
                stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
                held.push(stream);
            }
            (listener, held)
        });
        let result = public_metadata(&client, &url, Duration::from_millis(budget)).await;
        assert_eq!(result, expected, "expected {count} requests");
        let (listener, _held) = tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .unwrap()
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), listener.accept())
                .await
                .is_err()
        );
    }
}

#[test]
fn public_metadata_works_without_gh_or_credentials() {
    let home = tempfile::tempdir().unwrap();
    let metadata = br#"{"tag_name":"v0.3.14"}"#;
    let (bytes, source) = latest_with(home.path(), None, Ok(metadata.to_vec()), |_| {
        panic!("a successful public request does not discover or execute gh")
    })
    .unwrap();
    assert_eq!(bytes, metadata);
    assert!(matches!(source, Source::Public));
}

#[test]
fn restricted_or_rate_limited_requests_find_home_gh_with_minimal_path() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(".local/bin/gh");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, concat!(
        "#!/bin/sh\n",
        "[ \"$PATH\" = /usr/bin:/bin ] && [ \"$PWD\" = / ] && ",
        "[ \"$HTTPS_PROXY\" = http://proxy.test:9000 ] && [ \"$NO_PROXY\" = api.github.com ] && ",
        "[ \"$GH_PROMPT_DISABLED\" = 1 ] && [ \"$HOME/.local/bin/gh\" = \"$0\" ] && ",
        "[ \"$*\" = 'api --hostname github.com --method GET repos/forwaryan/voiceport/releases/latest --header Accept: application/vnd.github+json' ] || exit 4\n",
        "printf '%s' '{\"tag_name\":\"v0.3.14\"}'\n",
    )).unwrap();
    let find_cli =
        |home: &Path| executable([home.join("missing/bin/gh"), home.join(".local/bin/gh")]);
    assert!(find_cli(home.path()).is_none());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    for error in [PublicError::Restricted, PublicError::RateLimited] {
        let proxy = UpdateProxy::new(
            "http://proxy.test:9000".into(),
            Vec::new(),
            "API.GITHUB.COM:443",
        );
        let (bytes, source) = latest_with(home.path(), Some(proxy), Err(error), find_cli).unwrap();
        assert_eq!(bytes, br#"{"tag_name":"v0.3.14"}"#);
        assert!(matches!(source, Source::Cli(gh) if gh == path));
    }
    for (exit_code, expected) in [(4, "尚未登录 GitHub"), (1, "GitHub 登录状态")] {
        fs::write(&path, format!("#!/bin/sh\nexit {exit_code}\n")).unwrap();
        let error =
            latest_with(home.path(), None, Err(PublicError::Restricted), find_cli).unwrap_err();
        assert!(error.message.contains(expected));
        assert_eq!(
            error.code,
            voiceport_control::trace::update::LookupFailure::Cli
        );
    }
}

#[test]
fn distinct_public_and_missing_cli_failures_do_not_report_a_version() {
    use voiceport_control::trace::update::LookupFailure;
    for (failure, message, code) in [
        (
            PublicError::Restricted,
            "未找到 GitHub CLI",
            LookupFailure::HttpStatus,
        ),
        (
            PublicError::RateLimited,
            "限制了公开查询",
            LookupFailure::HttpStatus,
        ),
        (
            PublicError::Connection,
            "无法连接 GitHub",
            LookupFailure::Network,
        ),
        (
            PublicError::TimedOut,
            "无法连接 GitHub",
            LookupFailure::Timeout,
        ),
        (
            PublicError::Deadline,
            "无法连接 GitHub",
            LookupFailure::Timeout,
        ),
        (
            PublicError::HttpStatus,
            "异常的发布响应",
            LookupFailure::HttpStatus,
        ),
        (
            PublicError::Transport,
            "无法连接 GitHub 或代理",
            LookupFailure::Network,
        ),
        (
            PublicError::Response,
            "异常的发布响应",
            LookupFailure::Parse,
        ),
    ] {
        let error =
            latest_with(Path::new("/nonexistent"), None, Err(failure), |_| None).unwrap_err();
        assert!(error.message.contains(message), "{}", error.message);
        assert_eq!(error.code, code, "{failure:?}");
    }
}

#[tokio::test]
async fn transport_failures_are_network_failures_not_parse_errors() {
    use voiceport_control::trace::update::LookupFailure;
    let error = latest_with(
        Path::new("/nonexistent"),
        None,
        Err(PublicError::Transport),
        |_| None,
    )
    .unwrap_err();
    assert_eq!(error.code, LookupFailure::Network);
    assert!(error.message.contains("代理"));
    let error = latest_with(
        Path::new("/nonexistent"),
        None,
        Err(PublicError::Response),
        |_| None,
    )
    .unwrap_err();
    assert_eq!(error.code, LookupFailure::Parse);
    assert!(error.message.contains("发布响应"));
    assert_eq!(
        public_download_message(PublicError::Transport, &DownloadProgress::default()),
        "无法连接 GitHub 或代理拒绝连接，请检查网络或代理设置后重试。"
    );
}
