//! HTTPS proxy selection for the transcription client. An explicit
//! VOICEPORT_HTTPS_PROXY always wins; otherwise the current user's Windows
//! Internet Settings manual proxy is used so the tray app works behind the
//! system proxy without extra environment setup. Registry read only; nothing
//! is written, persisted or logged.
use std::ptr;
use windows_sys::Win32::{
    Foundation::ERROR_SUCCESS,
    System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW},
};
const INTERNET_SETTINGS: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";
fn wide0(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
fn read_dword(value: &str) -> Option<u32> {
    let subkey = wide0(INTERNET_SETTINGS);
    let name = wide0(value);
    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            ptr::addr_of_mut!(data).cast(),
            &mut size,
        )
    };
    (status == ERROR_SUCCESS).then_some(data)
}
fn read_string(value: &str) -> Option<String> {
    let subkey = wide0(INTERNET_SETTINGS);
    let name = wide0(value);
    let mut buf = vec![0u16; 512];
    let mut size = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let len = (size as usize / 2).min(buf.len());
    let text = String::from_utf16_lossy(&buf[..len]);
    let text = text.trim_end_matches('\0');
    (!text.is_empty()).then(|| text.to_string())
}
/// "host:port" or "http=host:port;https=host:port" as stored in the registry.
/// Only http/https proxies are usable by the core client; socks entries are
/// skipped. Returns a validated-looking URL without scheme validation, which
/// the core client still performs.
fn parse_proxy_server(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let entry = if raw.contains('=') {
        let mut chosen: Option<&str> = None;
        for part in raw.split(';') {
            let Some((key, value)) = part.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            let rank = if key.eq_ignore_ascii_case("https") {
                0
            } else if key.eq_ignore_ascii_case("http") {
                1
            } else {
                continue;
            };
            if chosen.is_none() || rank == 0 {
                chosen = Some(value);
                if rank == 0 {
                    break;
                }
            }
        }
        chosen?
    } else {
        raw
    };
    let entry = entry.trim();
    if entry.is_empty()
        || entry.chars().any(|c| c.is_whitespace() || c == ';')
        || !entry.contains(':')
    {
        return None;
    }
    if entry.contains("://") {
        let lower = entry.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            return None;
        }
        Some(entry.to_string())
    } else {
        Some(format!("http://{entry}"))
    }
}
/// Proxy URL passed to the core client, or None for a direct connection.
pub fn https_proxy() -> Option<String> {
    match std::env::var("VOICEPORT_HTTPS_PROXY") {
        Ok(value) => Some(value),
        Err(_) => system_proxy(),
    }
}
fn system_proxy() -> Option<String> {
    if read_dword("ProxyEnable")? == 0 {
        return None;
    }
    parse_proxy_server(&read_string("ProxyServer")?)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn single_host_port_becomes_http_proxy_url() {
        assert_eq!(
            parse_proxy_server("127.0.0.1:7897").as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(
            parse_proxy_server(" http://proxy.local:8080 ").as_deref(),
            Some("http://proxy.local:8080")
        );
    }
    #[test]
    fn protocol_entries_prefer_https_then_http_and_skip_socks() {
        assert_eq!(
            parse_proxy_server("http=127.0.0.1:8080;https=127.0.0.1:7897").as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(
            parse_proxy_server("https=127.0.0.1:7897;http=127.0.0.1:8080").as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(
            parse_proxy_server("socks=127.0.0.1:1080;http=127.0.0.1:8080").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(parse_proxy_server("socks=127.0.0.1:1080"), None);
    }
    #[test]
    fn malformed_or_unsupported_values_are_ignored() {
        assert_eq!(parse_proxy_server(""), None);
        assert_eq!(parse_proxy_server("   "), None);
        assert_eq!(parse_proxy_server("nohost"), None);
        assert_eq!(parse_proxy_server("ftp=127.0.0.1:21"), None);
        assert_eq!(
            parse_proxy_server("http=127.0.0.1:8080;bogus"),
            Some("http://127.0.0.1:8080".into())
        );
        assert_eq!(parse_proxy_server("socks5://127.0.0.1:1080"), None);
        assert_eq!(parse_proxy_server("127.0.0.1:8080;extra"), None);
    }
}
