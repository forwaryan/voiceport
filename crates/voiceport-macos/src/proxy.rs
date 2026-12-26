//! Read an explicit HTTPS proxy without changing the process environment.
use core_foundation::{
    array::{CFArray, CFArrayRef},
    base::{CFType, TCFType},
    dictionary::{CFDictionary, CFDictionaryRef},
    number::CFNumber,
    string::{CFString, CFStringRef},
    url::{CFURL, CFURLCreateWithString, CFURLRef},
};
use std::net::Ipv6Addr;

#[link(name = "CFNetwork", kind = "framework")]
unsafe extern "C" {
    fn CFNetworkCopySystemProxySettings() -> CFDictionaryRef;
    fn CFNetworkCopyProxiesForURL(url: CFURLRef, settings: CFDictionaryRef) -> CFArrayRef;
    static kCFProxyTypeKey: CFStringRef;
    static kCFProxyTypeNone: CFStringRef;
}

/// Pass the result to `TranscriptionClient::new_with_proxy` for URL validation.
/// An explicitly set value, including an empty/invalid one, takes precedence;
/// invalid configuration must fail validation rather than silently fall back.
/// This function never reads credentials or applies PAC/auto-discovery rules.
pub fn https_proxy() -> Option<String> {
    if let Some(value) = std::env::var_os("VOICEPORT_HTTPS_PROXY") {
        // Non-Unicode environment bytes cannot form the required URL. Keep an
        // explicit invalid value so the core rejects it without exposing it.
        return Some(value.into_string().unwrap_or_default());
    }
    system_https_proxy()
}

type Settings = CFDictionary<CFString, CFType>;

fn system_https_proxy() -> Option<String> {
    manual_https_proxy(&system_settings()?)
}

fn system_settings() -> Option<Settings> {
    let raw = unsafe { CFNetworkCopySystemProxySettings() };
    if raw.is_null() {
        return None;
    }
    // Copy returns an owned dictionary of property-list keys and values. This
    // wrapper releases it on every exit; downcasts check each value's CF type.
    Some(unsafe { Settings::wrap_under_create_rule(raw) })
}

fn manual_https_proxy(settings: &Settings) -> Option<String> {
    let number = |key: &str| {
        settings
            .find(CFString::new(key))?
            .downcast::<CFNumber>()?
            .to_f64()
    };
    let enabled = number("HTTPSEnable")?;
    if enabled != 1.0 {
        return None;
    }
    let host = settings
        .find(CFString::new("HTTPSProxy"))?
        .downcast::<CFString>()?
        .to_string();
    format_proxy(enabled, &host, number("HTTPSPort")?)
}

pub(crate) fn system_update_proxy(hosts: &[&'static str]) -> Option<(String, Vec<&'static str>)> {
    let settings = system_settings()?;
    let address = manual_https_proxy(&settings)?;
    Some((address, excluded_hosts(&settings, hosts)))
}

fn excluded_hosts(settings: &Settings, hosts: &[&'static str]) -> Vec<&'static str> {
    // Ask CFNetwork to interpret macOS exceptions against just the manual HTTPS
    // settings. Never pass PAC, auto-discovery or unrelated proxy settings.
    let entries: Vec<_> = [
        "HTTPSEnable",
        "HTTPSProxy",
        "HTTPSPort",
        "ExceptionsList",
        "ExcludeSimpleHostnames",
    ]
    .into_iter()
    .filter_map(|key| {
        let key = CFString::new(key);
        let value = settings.find(&key)?.as_CFType();
        Some((key, value))
    })
    .collect();
    let manual = Settings::from_CFType_pairs(&entries);
    hosts
        .iter()
        .copied()
        .filter(|host| bypasses_proxy(&manual, host))
        .collect()
}

fn bypasses_proxy(settings: &Settings, host: &str) -> bool {
    let url = CFString::new(&format!("https://{host}/"));
    // Both Copy/Create functions return owned references. A missing or
    // unrecognized result must not silently bypass the configured proxy.
    unsafe {
        let raw = CFURLCreateWithString(
            std::ptr::null(),
            url.as_concrete_TypeRef(),
            std::ptr::null(),
        );
        if raw.is_null() {
            return false;
        }
        let url = CFURL::wrap_under_create_rule(raw);
        let raw =
            CFNetworkCopyProxiesForURL(url.as_concrete_TypeRef(), settings.as_concrete_TypeRef());
        if raw.is_null() {
            return false;
        }
        let proxies = CFArray::<Settings>::wrap_under_create_rule(raw);
        let key = CFString::wrap_under_get_rule(kCFProxyTypeKey);
        let direct = CFString::wrap_under_get_rule(kCFProxyTypeNone);
        proxies.get(0).is_some_and(|proxy| {
            proxy
                .find(&key)
                .and_then(|kind| kind.downcast::<CFString>())
                == Some(direct)
        })
    }
}

fn format_proxy(enabled: f64, host: &str, port: f64) -> Option<String> {
    if enabled != 1.0
        || host.is_empty()
        || host.len() > 253
        || !port.is_finite()
        || port.fract() != 0.0
        || !(1.0..=65535.0).contains(&port)
    {
        return None;
    }
    let authority = if let Ok(ipv6) = host.parse::<Ipv6Addr>() {
        format!("[{ipv6}]")
    } else if let Some(inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        format!("[{}]", inner.parse::<Ipv6Addr>().ok()?)
    } else if host
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        host.to_owned()
    } else {
        // No userinfo, embedded port, path, percent escape, whitespace or URL
        // delimiters can turn a system host into a different proxy authority.
        return None;
    };
    // The HTTPS destination uses an HTTP CONNECT proxy, matching macOS's
    // manual HTTPS proxy setting rather than treating it as a TLS proxy URL.
    Some(format!("http://{authority}:{}", port as u16))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_exceptions_match_only_the_requested_hosts() {
        let exceptions = CFArray::from_CFTypes(&[
            CFString::new("api.github.com"),
            CFString::new("*.githubusercontent.com"),
        ]);
        let settings = Settings::from_CFType_pairs(&[
            (CFString::new("HTTPSEnable"), CFNumber::from(1).as_CFType()),
            (
                CFString::new("HTTPSProxy"),
                CFString::new("proxy.test").as_CFType(),
            ),
            (CFString::new("HTTPSPort"), CFNumber::from(7897).as_CFType()),
            (CFString::new("ExceptionsList"), exceptions.as_CFType()),
        ]);
        let hosts = [
            "api.github.com",
            "github.com",
            "release-assets.githubusercontent.com",
            "objects.githubusercontent.com",
        ];
        assert_eq!(
            excluded_hosts(&settings, &hosts),
            [hosts[0], hosts[2], hosts[3]]
        );
    }

    #[test]
    fn formats_dns_ipv4_and_ipv6_connect_proxies() {
        for (host, expected) in [
            ("proxy.example.com", "http://proxy.example.com:8080"),
            ("localhost", "http://localhost:8080"),
            ("127.0.0.1", "http://127.0.0.1:8080"),
            ("::1", "http://[::1]:8080"),
            ("[2001:db8::1]", "http://[2001:db8::1]:8080"),
        ] {
            assert_eq!(format_proxy(1.0, host, 8080.0).as_deref(), Some(expected));
        }
        assert_eq!(
            format_proxy(1.0, "proxy", 65535.0).as_deref(),
            Some("http://proxy:65535")
        );
    }

    #[test]
    fn rejects_disabled_fractional_and_out_of_range_settings() {
        for enabled in [0.0, -1.0, 0.5, 2.0, f64::NAN] {
            assert!(format_proxy(enabled, "proxy", 8080.0).is_none());
        }
        for port in [-1.0, 0.0, 80.5, 65536.0, f64::NAN, f64::INFINITY] {
            assert!(format_proxy(1.0, "proxy", port).is_none());
        }
    }

    #[test]
    fn rejects_host_authority_injection_and_malformed_ipv6() {
        for host in [
            "",
            " ",
            "proxy host",
            "proxy\n",
            "user@proxy",
            "proxy/path",
            "proxy?query",
            "proxy#fragment",
            "proxy:80",
            "proxy\\path",
            "%70roxy",
            "http://proxy",
            "[::1",
            "[invalid]",
            "::gg",
        ] {
            assert!(format_proxy(1.0, host, 8080.0).is_none(), "{host:?}");
        }
        assert!(format_proxy(1.0, &"a".repeat(254), 8080.0).is_none());
    }
}
