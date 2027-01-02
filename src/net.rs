use reqwest::blocking::Client;
use std::net::IpAddr;
use std::sync::OnceLock;
use std::time::Duration;

static LOOPBACK_CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
static REMOTE_CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();

/// Returns true if `url` targets a loopback address (`localhost`, `127.x.x.x`, `::1`, `[::1]`).
/// Loopback services (such as local GPUStack) MUST bypass system/env HTTP proxies so
/// desktop proxy tools (Clash/mihomo/v2rayN) never hijack local traffic.
pub fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if host_unbracketed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(ip) = host_unbracketed.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    false
}

/// Returns a pooled, Keep-Alive `reqwest::blocking::Client` (separate pools for loopback vs
/// remote endpoints so local GPUStack bypasses system proxies while cloud endpoints reuse TCP/TLS
/// sessions across consecutive dictations and LLM polish calls).
/// Callers should apply per-request timeouts via `RequestBuilder::timeout(...)`.
pub fn shared_http_client(target_url: &str) -> Result<&'static Client, String> {
    let slot = if is_loopback_url(target_url) {
        &LOOPBACK_CLIENT
    } else {
        &REMOTE_CLIENT
    };
    let res = slot.get_or_init(|| {
        let mut builder = Client::builder()
            .user_agent(concat!("rime-voice/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .pool_idle_timeout(Duration::from_secs(90));
        if is_loopback_url(target_url) {
            builder = builder.no_proxy();
        }
        builder
            .build()
            .map_err(|e| format!("创建 HTTP 客户端失败: {e}"))
    });
    match res {
        Ok(client) => Ok(client),
        Err(err) => Err(err.clone()),
    }
}

/// Builds a one-shot blocking HTTP client with explicit timeout/connect-timeout (e.g. for
/// large streaming downloads where a custom connect timeout is needed).
pub fn build_http_client(
    target_url: &str,
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
) -> Result<Client, String> {
    let mut builder =
        Client::builder().user_agent(concat!("rime-voice/", env!("CARGO_PKG_VERSION")));
    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }
    if let Some(ct) = connect_timeout {
        builder = builder.connect_timeout(ct);
    }
    if is_loopback_url(target_url) {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_detection_covers_ipv4_ipv6_and_localhost() {
        assert!(is_loopback_url("http://127.0.0.1/v1"));
        assert!(is_loopback_url(
            "http://127.0.0.1:8080/v1/audio/transcriptions"
        ));
        assert!(is_loopback_url("http://127.0.1.1:8000/v1"));
        assert!(is_loopback_url("http://localhost:80/v1"));
        assert!(is_loopback_url("http://LOCALHOST/v1"));
        assert!(is_loopback_url("http://[::1]:8000/v1"));

        assert!(!is_loopback_url(
            "https://generativelanguage.googleapis.com"
        ));
        assert!(!is_loopback_url("https://api.openai.com/v1"));
        assert!(!is_loopback_url("http://192.168.1.10/v1"));
        assert!(!is_loopback_url("not-a-url"));
    }
}
