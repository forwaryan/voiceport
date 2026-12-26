use super::download_progress::{DownloadRoute, TransferOutcome};
use super::{
    CheckError, CheckResult, CommandFailed, DownloadProgress, INVALID_DOWNLOAD, RELEASES_PAGE,
    Result, Update, bounded_output, bounded_output_with_progress,
};
use reqwest::{Client, Response, StatusCode, Url, header, redirect::Policy};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const REPO: &str = "repos/forwaryan/voiceport";
const LATEST: &str = "repos/forwaryan/voiceport/releases/latest";
const MAX_METADATA: u64 = 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const ASSET_IDLE_TIMEOUT: Duration = Duration::from_secs(20);
const ASSET_TOTAL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug)]
pub(super) enum Source {
    Public,
    Cli(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PublicError {
    Restricted,
    RateLimited,
    Connection,
    TimedOut,
    Deadline,
    HttpStatus,
    /// Transport-level failure while connecting (TLS, proxy or an
    /// unclassified connect error). It is never retried and is reported as a
    /// network failure rather than a response parse failure.
    Transport,
    /// Unexpected or malformed response framing/body after a connection.
    Response,
    InvalidAsset,
}

// A reqwest connect error can also be a TLS or proxy protocol rejection.
// Only retry known transport failures. EOF and malformed framing stay terminal.
fn network_error(error: &reqwest::Error, otherwise: PublicError) -> PublicError {
    use std::error::Error;
    use std::io::ErrorKind::*;
    if error.is_timeout() {
        return PublicError::TimedOut;
    }
    let mut parent: &dyn Error = error;
    while let Some(cause) = parent.source() {
        if let Some(io) = cause.downcast_ref::<io::Error>() {
            return match io.kind() {
                ConnectionReset | ConnectionAborted | ConnectionRefused | BrokenPipe
                | HostUnreachable | NetworkUnreachable | NetworkDown => PublicError::Connection,
                // The system resolver can report lookup failures as Other. hyper-util's
                // private ConnectError exposes only this fixed label for the DNS stage.
                Other if error.is_connect() && parent.to_string() == "dns error" => {
                    PublicError::Connection
                }
                _ => otherwise,
            };
        }
        parent = cause;
    }
    otherwise
}

const ASSET_HOSTS: [&str; 2] = [
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
];
const UPDATE_HOSTS: [&str; 4] = [
    "api.github.com",
    "github.com",
    ASSET_HOSTS[0],
    ASSET_HOSTS[1],
];

#[derive(Clone)]
struct UpdateProxy {
    address: String,
    excluded: Vec<&'static str>,
}

fn update_proxy() -> Option<UpdateProxy> {
    // Resolve the same HTTPS route for reqwest and the environment-cleared gh child.
    let (address, excluded) = environment_proxy(|key| std::env::var_os(key))
        .map(|address| (address, Vec::new()))
        .or_else(|| crate::proxy::system_update_proxy(&UPDATE_HOSTS))?;
    let bypass = environment_bypass(|key| std::env::var(key).ok());
    Some(UpdateProxy::new(address, excluded, &bypass))
}

fn environment_bypass(read: impl Fn(&str) -> Option<String>) -> String {
    ["NO_PROXY", "no_proxy"]
        .into_iter()
        .filter_map(read)
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

// All updater destinations are HTTPS on port 443. Resolve these names once
// instead of handing the original rules to two different HTTP stacks.
fn bypasses_host(rules: &str, host: &str) -> bool {
    rules.split(',').any(|rule| {
        let rule = rule.trim().to_ascii_lowercase();
        let rule = rule.strip_suffix(":443").unwrap_or(&rule);
        if rule == "*" {
            return true;
        }
        let rule = rule
            .strip_prefix('*')
            .filter(|suffix| suffix.starts_with('.'))
            .unwrap_or(rule);
        if rule.starts_with('.') {
            return host.ends_with(rule);
        }
        host == rule
            || host
                .strip_suffix(rule)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

fn environment_proxy(read: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<String> {
    ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .into_iter()
        .filter_map(read)
        .find(|value| !value.is_empty())
        .map(|value| value.into_string().unwrap_or_default())
}

fn public_client(
    proxy: Option<UpdateProxy>,
) -> std::result::Result<reqwest::ClientBuilder, PublicError> {
    let mut builder = Client::builder()
        .https_only(true)
        .no_proxy()
        .referer(false)
        .user_agent("VoicePort-Updater")
        .connect_timeout(Duration::from_secs(10));
    if let Some(proxy) = proxy {
        builder = builder.proxy(proxy.public()?);
    }
    Ok(builder)
}

impl UpdateProxy {
    fn new(address: String, mut excluded: Vec<&'static str>, bypass: &str) -> Self {
        for host in UPDATE_HOSTS {
            if !excluded.contains(&host) && bypasses_host(bypass, host) {
                excluded.push(host);
            }
        }
        Self { address, excluded }
    }

    fn public(self) -> std::result::Result<reqwest::Proxy, PublicError> {
        // Only a native exact exception can exclude github.com alone. A suffix
        // rule would also bypass api.github.com, so match the fixed hosts directly.
        if self.excluded.contains(&"github.com") && !self.excluded.contains(&"api.github.com") {
            return Ok(reqwest::Proxy::custom(move |url| {
                (!self.excluded.contains(&url.host_str()?)).then(|| self.address.clone())
            }));
        }
        let proxy = reqwest::Proxy::https(self.address).map_err(|_| PublicError::Transport)?;
        Ok(proxy.no_proxy(reqwest::NoProxy::from_string(&self.excluded.join(","))))
    }
}

fn allowed_asset_redirect(url: &Url, hops: usize) -> bool {
    hops <= 3
        && url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url
            .host_str()
            .is_some_and(|host| ASSET_HOSTS.contains(&host))
}

async fn get(
    client: &Client,
    url: &str,
    limit: u64,
    progress: Option<&DownloadProgress>,
) -> std::result::Result<Vec<u8>, PublicError> {
    let response = client
        .get(url)
        .header(
            header::ACCEPT,
            if progress.is_some() {
                "application/octet-stream"
            } else {
                "application/vnd.github+json"
            },
        )
        .send()
        .await
        .map_err(|error| {
            if error.is_redirect() {
                PublicError::HttpStatus
            } else if error.is_connect() {
                network_error(&error, PublicError::Transport)
            } else {
                network_error(&error, PublicError::Response)
            }
        })?;
    if let Some(progress) = progress {
        progress.observe(voiceport_control::trace::update::TransferStage::ResponseReceived);
    }
    match response.status() {
        StatusCode::OK => (),
        StatusCode::PARTIAL_CONTENT if progress.is_some() => return Err(PublicError::InvalidAsset),
        StatusCode::TOO_MANY_REQUESTS => return Err(PublicError::RateLimited),
        StatusCode::FORBIDDEN
            if response
                .headers()
                .get("x-ratelimit-remaining")
                .is_some_and(|v| v == "0") =>
        {
            return Err(PublicError::RateLimited);
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
            return Err(PublicError::Restricted);
        }
        _ => return Err(PublicError::HttpStatus),
    }
    read_body(response, limit, progress).await
}

async fn read_body(
    mut response: Response,
    limit: u64,
    progress: Option<&DownloadProgress>,
) -> std::result::Result<Vec<u8>, PublicError> {
    let length = response.content_length();
    let invalid_body = if let Some(progress) = progress {
        let headers = response.headers();
        let non_archive = headers.get_all(header::CONTENT_TYPE).iter().any(|value| {
            let Ok(value) = value.to_str() else {
                return true;
            };
            let mime = value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            mime == "application/json" || mime.ends_with("+json") || mime.starts_with("text/")
        });
        if non_archive
            || headers.contains_key(header::CONTENT_RANGE)
            || headers.contains_key(header::CONTENT_ENCODING)
            || (headers.contains_key(header::CONTENT_LENGTH)
                && headers.contains_key(header::TRANSFER_ENCODING))
        {
            return Err(PublicError::InvalidAsset);
        }
        if length.is_some_and(|size| size != limit) {
            progress.reject_length();
            return Err(PublicError::InvalidAsset);
        }
        PublicError::InvalidAsset
    } else {
        PublicError::Response
    };
    if length.is_some_and(|size| size > limit) {
        return Err(invalid_body);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| network_error(&error, invalid_body))?
    {
        if bytes.len() as u64 + chunk.len() as u64 > limit {
            if let Some(progress) = progress {
                progress.reject_length();
            }
            return Err(invalid_body);
        }
        bytes.extend_from_slice(&chunk);
        if let Some(progress) = progress {
            progress.received(bytes.len() as u64);
        }
    }
    if let Some(progress) = progress
        && bytes.len() as u64 != limit
    {
        progress.reject_length();
        return Err(PublicError::InvalidAsset);
    }
    Ok(bytes)
}

async fn download_public(
    client: &Client,
    direct: &str,
    asset: &str,
    limit: u64,
    progress: &DownloadProgress,
    deadline: Duration,
) -> std::result::Result<Vec<u8>, PublicError> {
    let until = tokio::time::Instant::now() + deadline;
    let mut route = DownloadRoute::Release;
    let mut url = direct;
    loop {
        progress.begin_attempt(route);
        // Each GET owns a fresh buffer. Drop the response before starting over.
        let result = tokio::time::timeout_at(until, get(client, url, limit, Some(progress)))
            .await
            .unwrap_or(Err(PublicError::Deadline));
        let outcome = match result {
            Ok(_) => TransferOutcome::Received,
            Err(PublicError::TimedOut) => TransferOutcome::TimedOut,
            Err(PublicError::Connection) => TransferOutcome::Connection,
            Err(PublicError::Deadline) => TransferOutcome::Deadline,
            Err(PublicError::InvalidAsset) => TransferOutcome::InvalidAsset,
            Err(PublicError::Restricted) => TransferOutcome::Restricted,
            Err(PublicError::RateLimited) => TransferOutcome::RateLimited,
            Err(PublicError::HttpStatus | PublicError::Transport | PublicError::Response) => {
                TransferOutcome::Response
            }
        };
        if !progress.finish_attempt(outcome) || tokio::time::Instant::now() >= until {
            return result;
        }
        route = DownloadRoute::AssetApi;
        url = asset;
    }
}

fn public_runtime() -> std::result::Result<tokio::runtime::Runtime, PublicError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| PublicError::Connection)
}

fn executable(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|path| {
        fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })
}

fn github_client(home: &Path) -> Option<PathBuf> {
    executable([
        PathBuf::from("/opt/homebrew/bin/gh"),
        PathBuf::from("/usr/local/bin/gh"),
        home.join(".local/bin/gh"),
    ])
}

fn github(
    gh: &Path,
    home: &Path,
    endpoint: &str,
    media_type: &str,
    proxy: Option<UpdateProxy>,
) -> Result<Command> {
    let mut command = Command::new(gh);
    // The CLI manages its saved GitHub login. Do not inherit shell tokens,
    // inspect credentials, run a shell, or let the release specify a host.
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
        .current_dir("/")
        .args([
            "api",
            "--hostname",
            "github.com",
            "--method",
            "GET",
            endpoint,
            "--header",
            media_type,
        ]);
    if let Some(UpdateProxy {
        address,
        mut excluded,
    }) = proxy
    {
        // Never forward embedded credentials or silently connect directly.
        let proxy = if address.contains("://") {
            address
        } else {
            format!("http://{address}")
        };
        let url =
            Url::parse(&proxy).map_err(|_| "GitHub CLI 需要有效的 HTTP 或 HTTPS 代理地址。")?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("GitHub CLI 需要不含凭据的 HTTP 或 HTTPS 代理地址。");
        }
        command.env("HTTPS_PROXY", proxy);
        // gh uses the API and asset hosts. Adding github.com to Go's suffix
        // list would also bypass the API when only the web host is excluded.
        excluded.retain(|host| *host != "github.com");
        if !excluded.is_empty() {
            command.env("NO_PROXY", excluded.join(","));
        }
    }
    Ok(command)
}

fn latest_with(
    home: &Path,
    proxy: Option<UpdateProxy>,
    public: std::result::Result<Vec<u8>, PublicError>,
    find_cli: impl FnOnce(&Path) -> Option<PathBuf>,
) -> CheckResult<(Vec<u8>, Source)> {
    use voiceport_control::trace::update::LookupFailure;
    let unavailable = match public {
        Ok(bytes) => return Ok((bytes, Source::Public)),
        Err(PublicError::Restricted) => (
            "GitHub 未公开可用发行，且未找到 GitHub CLI（gh）；私有发布需要登录并拥有仓库权限。",
            LookupFailure::HttpStatus,
        ),
        Err(PublicError::RateLimited) => (
            "GitHub 限制了公开查询，且未找到 GitHub CLI（gh）；请稍后重试。",
            LookupFailure::HttpStatus,
        ),
        Err(PublicError::Connection) => {
            return Err(CheckError::lookup(
                "无法连接 GitHub 或查询超时，请检查网络后重试。",
                LookupFailure::Network,
            ));
        }
        Err(PublicError::TimedOut | PublicError::Deadline) => {
            return Err(CheckError::lookup(
                "无法连接 GitHub 或查询超时，请检查网络后重试。",
                LookupFailure::Timeout,
            ));
        }
        Err(PublicError::HttpStatus) => {
            return Err(CheckError::lookup(
                "GitHub 返回了异常的发布响应，请稍后重试。",
                LookupFailure::HttpStatus,
            ));
        }
        Err(PublicError::Transport) => {
            return Err(CheckError::lookup(
                "无法连接 GitHub 或代理拒绝连接，请检查网络或代理设置后重试。",
                LookupFailure::Network,
            ));
        }
        Err(PublicError::Response | PublicError::InvalidAsset) => {
            return Err(CheckError::lookup(
                "GitHub 返回了异常的发布响应，请稍后重试。",
                LookupFailure::Parse,
            ));
        }
    };
    let gh = find_cli(home).ok_or_else(|| CheckError::lookup(unavailable.0, unavailable.1))?;
    let bytes = bounded_output(
        &mut github(
            &gh,
            home,
            LATEST,
            "Accept: application/vnd.github+json",
            proxy,
        )
        .map_err(|message| CheckError::lookup(message, LookupFailure::Network))?,
        MAX_METADATA,
        REQUEST_TIMEOUT,
    )
    .map_err(|error| {
        let (message, code) = match error.kind() {
            io::ErrorKind::TimedOut => (
                "GitHub CLI 查询超时，请检查网络后重试。",
                LookupFailure::Timeout,
            ),
            io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => (
                "无法启动 GitHub CLI（gh），请检查其安装。",
                LookupFailure::Cli,
            ),
            io::ErrorKind::InvalidData => {
                ("GitHub CLI 返回了异常的发布响应。", LookupFailure::Parse)
            }
            // gh documents exit 4 as authentication required. Never surface stderr.
            _ if error
                .get_ref()
                .and_then(|e| e.downcast_ref::<CommandFailed>())
                .is_some_and(|failed| failed.0.code() == Some(4)) =>
            {
                (
                    "GitHub CLI 尚未登录 GitHub，请使用有仓库访问权限的账号登录。",
                    LookupFailure::Cli,
                )
            }
            _ => (
                "GitHub CLI 查询失败，请检查 GitHub 登录状态、仓库权限和网络。",
                LookupFailure::Cli,
            ),
        };
        CheckError::lookup(message, code)
    })?;
    Ok((bytes, Source::Cli(gh)))
}

async fn public_metadata(
    client: &Client,
    url: &str,
    deadline: Duration,
) -> std::result::Result<Vec<u8>, PublicError> {
    // Keep both attempts inside the original lookup budget and use the same
    // client. A failed response is discarded before starting a fresh GET.
    tokio::time::timeout(deadline, async {
        match get(client, url, MAX_METADATA, None).await {
            Err(PublicError::Connection | PublicError::TimedOut) => {
                get(client, url, MAX_METADATA, None).await
            }
            result => result,
        }
    })
    .await
    .unwrap_or(Err(PublicError::Deadline))
}

pub(super) fn latest(home: &Path) -> CheckResult<(Vec<u8>, Source)> {
    let proxy = update_proxy();
    let response = public_runtime().and_then(|runtime| {
        let client = public_client(proxy.clone())?
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .read_timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| PublicError::Connection)?;
        runtime.block_on(public_metadata(
            &client,
            &format!("https://api.github.com/{LATEST}"),
            REQUEST_TIMEOUT,
        ))
    });
    latest_with(home, proxy, response, github_client)
}

fn asset_endpoint(id: u64) -> String {
    format!("{REPO}/releases/assets/{id}")
}

fn public_archive(update: &Update, progress: &DownloadProgress) -> Result<Vec<u8>> {
    public_runtime()
        .and_then(|runtime| {
            let client = public_client(update_proxy())?
                .redirect(Policy::custom(|attempt| {
                    if allowed_asset_redirect(attempt.url(), attempt.previous().len()) {
                        attempt.follow()
                    } else {
                        attempt.error("unexpected GitHub asset redirect")
                    }
                }))
                .retry(reqwest::retry::never())
                .read_timeout(ASSET_IDLE_TIMEOUT)
                .build()
                .map_err(|_| PublicError::Connection)?;
            runtime.block_on(download_public(
                &client,
                &format!(
                    "{RELEASES_PAGE}/download/{}/{}",
                    update.tag, update.asset_name
                ),
                &format!("https://api.github.com/{}", asset_endpoint(update.id)),
                update.bytes,
                progress,
                ASSET_TOTAL_TIMEOUT,
            ))
        })
        .map_err(|error| public_download_message(error, progress))
}

fn network_message(progress: &DownloadProgress) -> &'static str {
    let current = progress.snapshot();
    if current.total == Some(current.received) {
        "已收到预期字节，但未能确认传输完成。请检查网络后重试。"
    } else if current.received > 0 && current.route == Some(DownloadRoute::GithubCli) {
        "GitHub CLI 下载中途无进展，请检查网络后重试。"
    } else if current.received > 0 {
        "更新包下载中途停止，请检查网络或代理后重试。"
    } else if progress
        .previous_attempt()
        .is_some_and(|old| old.last_progress.is_some())
    {
        "更新包下载中断，重试后未收到数据。请检查网络或代理后重试。"
    } else {
        "未收到更新包数据，请检查网络或代理后重试。"
    }
}

fn public_download_message(error: PublicError, progress: &DownloadProgress) -> &'static str {
    match error {
        PublicError::TimedOut | PublicError::Connection => network_message(progress),
        PublicError::Deadline => "更新包下载已达总时限，请检查网络后重试。",
        PublicError::InvalidAsset => INVALID_DOWNLOAD,
        PublicError::RateLimited => "GitHub 限制了更新包下载，请稍后重试。",
        PublicError::Transport => "无法连接 GitHub 或代理拒绝连接，请检查网络或代理设置后重试。",
        PublicError::HttpStatus | PublicError::Response => {
            "GitHub 返回了异常的下载响应，请重新检查更新。"
        }
        PublicError::Restricted => "无法访问更新包，请重新检查更新或查看发布页。",
    }
}

fn cli_archive(
    command: &mut Command,
    size: u64,
    progress: &DownloadProgress,
    idle: Duration,
    total: Duration,
) -> Result<Vec<u8>> {
    let deadline = std::time::Instant::now() + total;
    cli_attempts(
        size,
        progress,
        || std::time::Instant::now() >= deadline,
        || bounded_output_with_progress(command, size, deadline, Some((progress, idle))),
    )
}

fn cli_attempts(
    size: u64,
    progress: &DownloadProgress,
    expired: impl Fn() -> bool,
    mut download: impl FnMut() -> io::Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    loop {
        progress.begin_attempt(DownloadRoute::GithubCli);
        let result = download();
        let (outcome, result) = match result {
            Ok(bytes) if bytes.len() as u64 == size => (TransferOutcome::Received, Ok(bytes)),
            Ok(_) => {
                progress.reject_length();
                (TransferOutcome::InvalidAsset, Err(INVALID_DOWNLOAD))
            }
            Err(err) if err.kind() == io::ErrorKind::TimedOut => {
                if expired() {
                    (
                        TransferOutcome::Deadline,
                        Err("GitHub CLI 下载已达总时限，请检查网络后重试。"),
                    )
                } else {
                    (TransferOutcome::TimedOut, Err(network_message(progress)))
                }
            }
            Err(err) if err.kind() != io::ErrorKind::InvalidData => (
                TransferOutcome::CliFailure,
                Err("GitHub CLI 下载失败，请检查 GitHub 登录状态、仓库权限和网络后重试。"),
            ),
            Err(_) => (TransferOutcome::InvalidAsset, Err(INVALID_DOWNLOAD)),
        };
        if !progress.finish_attempt(outcome) {
            return result;
        }
    }
}

pub(super) fn download(
    home: &Path,
    update: &Update,
    progress: &DownloadProgress,
) -> Result<Vec<u8>> {
    progress.set_total(Some(update.bytes));
    match &update.source {
        Source::Public => public_archive(update, progress),
        Source::Cli(gh) => cli_archive(
            &mut github(
                gh,
                home,
                &asset_endpoint(update.id),
                "Accept: application/octet-stream",
                update_proxy(),
            )?,
            update.bytes,
            progress,
            ASSET_IDLE_TIMEOUT,
            REQUEST_TIMEOUT,
        ),
    }
}

#[cfg(test)]
mod tests;
