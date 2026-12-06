use super::*;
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
const IDLE: Duration = Duration::from_millis(400);
const TOTAL: Duration = Duration::from_secs(4);

async fn fixture_download(
    direct: Option<Reply>,
    asset: Reply,
    deadline: Duration,
) -> (
    std::result::Result<Vec<u8>, PublicError>,
    Vec<String>,
    DownloadSnapshot,
) {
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
                    if stream.get_mut().write_all(bytes.as_bytes()).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .read_timeout(IDLE)
        .build()
        .unwrap();
    let progress = DownloadProgress::default();
    progress.set_total(Some(8));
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
    (result, paths, progress.snapshot())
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
    assert!(public_download_message(result.unwrap_err()).contains("重试"));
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
    let (result, paths, progress) = fixture_download(Some(NO_RESPONSE), SLOW, TOTAL).await;
    assert_eq!(result.unwrap(), b"12345678");
    assert_eq!(paths.len(), 2);
    assert_eq!(progress.received, 8);

    let (result, paths, progress) = fixture_download(Some(STALL), VALID, TOTAL).await;
    assert_eq!(result, Err(PublicError::TimedOut));
    assert_eq!(paths, ["/download"]);
    assert_eq!(progress.received, 2);
    assert_eq!(progress.percent(), Some(25));

    // The first route uses 400 ms of a shared budget. The fallback is still
    // sending within each idle interval when the total deadline ends it.
    let (result, paths, progress) =
        fixture_download(Some(NO_RESPONSE), SLOW, Duration::from_millis(700)).await;
    assert_eq!(result, Err(PublicError::TimedOut));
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
    for reply in [SHORT_HEADER, TRUNCATED, OVERSIZED, JSON, PARTIAL] {
        let (result, paths, progress) = fixture_download(Some(reply), VALID, TOTAL).await;
        assert_eq!(result, Err(PublicError::InvalidAsset));
        assert_eq!(paths, ["/download"]);
        assert!(progress.received <= 8);
        assert!(!progress.verifying);
        assert_eq!(
            public_download_message(result.unwrap_err()),
            INVALID_DOWNLOAD
        );
    }
    let (result, paths, _) = fixture_download(Some(NO_RESPONSE), JSON, TOTAL).await;
    assert_eq!(result, Err(PublicError::InvalidAsset));
    assert_eq!(paths.len(), 2);

    let update = Update {
        version: "0.3.27".into(),
        tag: "v0.3.27".into(),
        asset_name: "VoicePort-v0.3.27-macos-arm64.zip".into(),
        id: 23,
        digest: [0; 32],
        bytes: 8,
        source: Source::Public,
    };
    for (direct, expected_requests) in [(VALID, 1), (NO_RESPONSE, 2)] {
        let (result, paths, _) = fixture_download(Some(direct), VALID, TOTAL).await;
        assert_eq!(paths.len(), expected_requests);
        assert_eq!(
            verify_download(&result.unwrap(), &update),
            Err(INVALID_DOWNLOAD)
        );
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

#[test]
fn public_metadata_works_without_gh_or_credentials() {
    let home = tempfile::tempdir().unwrap();
    let metadata = br#"{"tag_name":"v0.3.14"}"#;
    let (bytes, source) = latest_with(home.path(), Ok(metadata.to_vec()), |_| {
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
        "[ \"$GH_PROMPT_DISABLED\" = 1 ] && [ \"$HOME/.local/bin/gh\" = \"$0\" ] && ",
        "[ \"$*\" = 'api --hostname github.com --method GET repos/forwaryan/voiceport/releases/latest --header Accept: application/vnd.github+json' ] || exit 4\n",
        "printf '%s' '{\"tag_name\":\"v0.3.14\"}'\n",
    )).unwrap();
    let find_cli =
        |home: &Path| executable([home.join("missing/bin/gh"), home.join(".local/bin/gh")]);
    assert!(find_cli(home.path()).is_none());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    for error in [PublicError::Restricted, PublicError::RateLimited] {
        let (bytes, source) = latest_with(home.path(), Err(error), find_cli).unwrap();
        assert_eq!(bytes, br#"{"tag_name":"v0.3.14"}"#);
        assert!(matches!(source, Source::Cli(gh) if gh == path));
    }
    for (exit_code, expected) in [(4, "尚未登录 GitHub"), (1, "GitHub 登录状态")] {
        fs::write(&path, format!("#!/bin/sh\nexit {exit_code}\n")).unwrap();
        let error = latest_with(home.path(), Err(PublicError::Restricted), find_cli).unwrap_err();
        assert!(error.contains(expected));
    }
}

#[test]
fn distinct_public_and_missing_cli_failures_do_not_report_a_version() {
    for (failure, message) in [
        (PublicError::Restricted, "未找到 GitHub CLI"),
        (PublicError::RateLimited, "限制了公开查询"),
        (PublicError::Connection, "无法连接 GitHub"),
        (PublicError::Response, "异常的发布响应"),
    ] {
        let error = latest_with(Path::new("/nonexistent"), Err(failure), |_| None).unwrap_err();
        assert!(error.contains(message), "{error}");
    }
}
