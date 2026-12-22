//! Networking utilities: HTTP client builder with User-Agent/Referer/Basic Auth presets
//! and actionable error classification (R10, R12).

use crate::logging::scrub_secrets;
use crate::models::ProxyConfig;
use reqwest::header::{HeaderMap, HeaderValue, REFERER, USER_AGENT};
use reqwest::{Client, StatusCode};
use std::time::{Duration, Instant};
use thiserror::Error;

pub const USER_AGENT_PRESETS: &[(&str, &str)] = &[
    ("Couch (Default)", "CouchIPTV/0.1 (Linux)"),
    ("VLC", "VLC/3.0.20 LibVLC/3.0.20"),
    ("TiviMate", "TiviMate/4.7.0 (Linux; Android 13)"),
    ("Kodi", "Kodi/21.0 (X11; Linux x86_64)"),
    (
        "Chrome Linux",
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
    ),
];

#[derive(Debug, Error)]
pub enum CouchNetError {
    #[error("Authentication failed (HTTP 401): check your username/password or try a different User-Agent preset in Settings -> Sources.")]
    Unauthorized401,

    #[error("Access forbidden (HTTP 403): the server blocked this request. Try switching the User-Agent preset (e.g., VLC or TiviMate) or setting a Referer in Settings -> Sources.")]
    Forbidden403,

    #[error("Playlist or endpoint not found (HTTP 404): verify the URL ({0}).")]
    NotFound404(String),

    #[error("Xtream account is expired or inactive: {0}")]
    ExpiredXtreamToken(String),

    #[error("DNS resolution failed for host: check your internet connection and hostname ({0}).")]
    DnsFailed(String),

    #[error("Connection refused by server: ensure the host/port is reachable ({0}).")]
    ConnectionRefused(String),

    #[error("Request timed out after waiting for server response ({0}).")]
    Timeout(String),

    #[error("HTTP {status} error while fetching {url}")]
    HttpStatus { status: u16, url: String },

    #[error("Network error: {0}")]
    Other(String),
}

pub fn build_http_client(
    user_agent: Option<&str>,
    referer: Option<&str>,
    timeout_secs: u64,
    proxy: Option<&ProxyConfig>,
) -> Result<Client, CouchNetError> {
    let mut headers = HeaderMap::new();
    let ua = user_agent
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(USER_AGENT_PRESETS[0].1);
    if let Ok(v) = HeaderValue::from_str(ua) {
        headers.insert(USER_AGENT, v);
    }
    if let Some(ref_str) = referer.filter(|s| !s.trim().is_empty()) {
        if let Ok(v) = HeaderValue::from_str(ref_str) {
            headers.insert(REFERER, v);
        }
    }
    let mut builder = Client::builder()
        .default_headers(headers)
        .timeout(Duration::from_secs(timeout_secs))
        .connect_timeout(Duration::from_secs(15));

    if let Some(proxy_url) = proxy.and_then(|p| p.to_url()) {
        let p = reqwest::Proxy::all(&proxy_url)
            .map_err(|e| CouchNetError::Other(scrub_secrets(&e.to_string())))?;
        builder = builder.proxy(p);
    }

    builder
        .build()
        .map_err(|e| CouchNetError::Other(scrub_secrets(&e.to_string())))
}

pub fn classify_http_status(status: StatusCode, url: &str) -> Option<CouchNetError> {
    if status.is_success() {
        return None;
    }
    let clean_url = scrub_secrets(url);
    Some(match status {
        StatusCode::UNAUTHORIZED => CouchNetError::Unauthorized401,
        StatusCode::FORBIDDEN => CouchNetError::Forbidden403,
        StatusCode::NOT_FOUND => CouchNetError::NotFound404(clean_url),
        _ => CouchNetError::HttpStatus {
            status: status.as_u16(),
            url: clean_url,
        },
    })
}

pub fn classify_reqwest_error(err: &reqwest::Error, url: &str) -> CouchNetError {
    let clean_url = scrub_secrets(url);
    if err.is_timeout() {
        return CouchNetError::Timeout(clean_url);
    }
    let msg = err.to_string().to_lowercase();
    if msg.contains("dns") || msg.contains("failed to lookup address") || msg.contains("no such host")
    {
        return CouchNetError::DnsFailed(clean_url);
    }
    if msg.contains("connection refused") {
        return CouchNetError::ConnectionRefused(clean_url);
    }
    CouchNetError::Other(scrub_secrets(&err.to_string()))
}

/// Fetch text from an HTTP(S) URL with optional Basic Auth, UA, Referer, and HTTP Proxy.
pub async fn fetch_text(
    url: &str,
    username: Option<&str>,
    password: Option<&str>,
    user_agent: Option<&str>,
    referer: Option<&str>,
    proxy: Option<&ProxyConfig>,
) -> Result<String, CouchNetError> {
    fetch_text_with_progress(url, username, password, user_agent, referer, proxy, |_, _| {}).await
}

/// Fetch text from an HTTP(S) URL while streaming chunks and reporting `(bytes_downloaded, total_bytes)`.
pub async fn fetch_text_with_progress<F>(
    url: &str,
    username: Option<&str>,
    password: Option<&str>,
    user_agent: Option<&str>,
    referer: Option<&str>,
    proxy: Option<&ProxyConfig>,
    mut on_progress: F,
) -> Result<String, CouchNetError>
where
    F: FnMut(u64, Option<u64>),
{
    let client = build_http_client(user_agent, referer, 120, proxy)?;
    let mut req = client.get(url);
    if let Some(u) = username.filter(|s| !s.is_empty()) {
        req = req.basic_auth(u, password);
    }
    let mut resp = req
        .send()
        .await
        .map_err(|e| classify_reqwest_error(&e, url))?;
    if let Some(err) = classify_http_status(resp.status(), url) {
        return Err(err);
    }
    let total = resp.content_length();
    let mut buf = Vec::with_capacity(total.unwrap_or(65_536).min(16 * 1024 * 1024) as usize);
    let mut downloaded: u64 = 0;
    on_progress(0, total);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| classify_reqwest_error(&e, url))?
    {
        buf.extend_from_slice(&chunk);
        downloaded += chunk.len() as u64;
        on_progress(downloaded, total);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[derive(Debug, Clone)]
pub struct ProxyTestResult {
    pub status: u16,
    pub latency_ms: u128,
    pub bytes: usize,
    pub m3u_channels: Option<usize>,
    pub exit_ip: Option<String>,
}

/// Test connectivity through the configured HTTP proxy against `test_url`.
pub async fn test_http_proxy(
    proxy: &ProxyConfig,
    test_url: &str,
) -> Result<ProxyTestResult, CouchNetError> {
    let mut active_proxy = proxy.clone();
    active_proxy.enabled = true;
    if active_proxy.to_url().is_none() {
        return Err(CouchNetError::Other("Proxy host and port are required".into()));
    }
    let client = build_http_client(None, None, 20, Some(&active_proxy))?;
    let start = Instant::now();
    let resp = client
        .get(test_url)
        .send()
        .await
        .map_err(|e| classify_reqwest_error(&e, test_url))?;
    let status = resp.status();
    if let Some(err) = classify_http_status(status, test_url) {
        return Err(err);
    }
    let body = resp
        .text()
        .await
        .map_err(|e| classify_reqwest_error(&e, test_url))?;
    let latency_ms = start.elapsed().as_millis();
    let m3u_channels = if body.trim_start().starts_with("#EXTM3U") {
        Some(crate::m3u::parse_m3u(&body, "proxy_test").channels.len())
    } else {
        None
    };
    let exit_ip = match client.get("https://api.ipify.org").send().await {
        Ok(r) if r.status().is_success() => r
            .text()
            .await
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        _ => None,
    };
    Ok(ProxyTestResult {
        status: status.as_u16(),
        latency_ms,
        bytes: body.len(),
        m3u_channels,
        exit_ip,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_status_codes_actionably() {
        let e401 = classify_http_status(StatusCode::UNAUTHORIZED, "http://ex/a?pass=123").unwrap();
        assert!(matches!(e401, CouchNetError::Unauthorized401));
        let e403 = classify_http_status(StatusCode::FORBIDDEN, "http://ex/a").unwrap();
        assert!(e403.to_string().contains("User-Agent"));
        let e404 = classify_http_status(StatusCode::NOT_FOUND, "http://ex/a?token=secret").unwrap();
        assert!(!e404.to_string().contains("secret"));
    }

    #[test]
    fn proxy_config_builds_url_and_scrubs_cleanly() {
        let p = ProxyConfig {
            enabled: true,
            host: "192.0.2.10".into(),
            port: 8888,
            username: Some("proxyuser".into()),
            password: Some("proxypass".into()),
        };
        let url = p.to_url().unwrap();
        assert_eq!(url, "http://proxyuser:proxypass@192.0.2.10:8888");
        let scrubbed = scrub_secrets(&url);
        assert!(!scrubbed.contains("proxyuser:proxypass"));
        assert!(scrubbed.contains("192.0.2.10:8888"));
    }

    /// Live integration test (opt-in via `--ignored`) verifying HTTP proxy + M3U fetch + libmpv http-proxy.
    /// Set `COUCH_TEST_PROXY_HOST`, `COUCH_TEST_PROXY_PORT`, `COUCH_TEST_PROXY_USER`, `COUCH_TEST_PROXY_PASS`.
    #[tokio::test]
    #[ignore]
    async fn live_proxy_fetches_comedy_m3u_and_configures_mpv() {
        let host = std::env::var("COUCH_TEST_PROXY_HOST").expect("set COUCH_TEST_PROXY_HOST");
        let port: u16 = std::env::var("COUCH_TEST_PROXY_PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(8888);
        let proxy = ProxyConfig {
            enabled: true,
            host: host.clone(),
            port,
            username: std::env::var("COUCH_TEST_PROXY_USER").ok(),
            password: std::env::var("COUCH_TEST_PROXY_PASS").ok(),
        };
        let test_url = "https://iptv-org.github.io/iptv/categories/comedy.m3u";
        let res = test_http_proxy(&proxy, test_url)
            .await
            .expect("proxy fetch of comedy.m3u failed");
        println!(
            "PROXY_FETCH_OK status={} latency_ms={} bytes={} m3u_channels={:?}",
            res.status, res.latency_ms, res.bytes, res.m3u_channels
        );
        assert_eq!(res.status, 200);
        assert!(res.m3u_channels.unwrap_or(0) > 0, "expected >0 channels in comedy.m3u");

        // Also fetch full M3U through proxy and verify libmpv accepts http-proxy and advances a stream
        let body = fetch_text(test_url, None, None, None, None, Some(&proxy))
            .await
            .expect("fetch_text via proxy");
        let parsed = crate::m3u::parse_m3u(&body, "comedy_proxy");
        println!("PARSED_CHANNELS={} first={:?}", parsed.channels.len(), parsed.channels.first().map(|c| (&c.name, &c.url)));

        let mpv = crate::player::create_headless_mpv().expect("headless mpv");
        let settings = crate::models::AppSettings::default();
        crate::player::apply_settings_to_mpv(&mpv, &settings, Some(&proxy));
        let mpv_proxy = mpv.get_property_string("http-proxy").unwrap_or_default();
        assert!(mpv_proxy.contains(&format!("{}:{}", host, port)), "mpv http-proxy not set: {}", mpv_proxy);

        // Try up to first 5 channels to verify live playback through the proxy
        let mut played = false;
        for ch in parsed.channels.iter().take(5) {
            let _ = mpv.command(&["loadfile", &ch.url, "replace"]);
            for _ in 0..40 {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                let pos = mpv.get_property_f64("time-pos").unwrap_or(0.0);
                if pos > 0.2 {
                    println!(
                        "MPV_PROXY_PLAY_OK channel=\"{}\" time_pos={:.2} vcodec={:?} acodec={:?}",
                        ch.name,
                        pos,
                        mpv.get_property_string("video-codec"),
                        mpv.get_property_string("audio-codec-name")
                    );
                    played = true;
                    break;
                }
            }
            if played {
                break;
            }
        }
        assert!(played, "Expected at least one channel from comedy.m3u to play via libmpv over proxy");
    }

    /// Live IP-leak & fail-closed verification (opt-in via `--ignored`):
    /// 1. Confirms reqwest via proxy returns a different external IP than direct connection.
    /// 2. Confirms reqwest fails closed when proxy is unreachable (no direct fallback).
    /// 3. Confirms libmpv fails closed when http-proxy points to an unreachable port (no real IP leak).
    /// 4. Confirms ffmpeg fails closed when http_proxy/https_proxy points to an unreachable port.
    #[tokio::test]
    #[ignore]
    async fn live_proxy_leak_and_fail_closed_check() {
        let proxy = ProxyConfig {
            enabled: true,
            host: std::env::var("COUCH_TEST_PROXY_HOST").expect("set COUCH_TEST_PROXY_HOST"),
            port: std::env::var("COUCH_TEST_PROXY_PORT")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(8888),
            username: std::env::var("COUCH_TEST_PROXY_USER").ok(),
            password: std::env::var("COUCH_TEST_PROXY_PASS").ok(),
        };

        // 1. Compare direct external IP vs VPN proxy external IP
        let direct_ip = fetch_text("https://api.ipify.org", None, None, None, None, None)
            .await
            .expect("direct ipify");
        let proxy_ip = fetch_text("https://api.ipify.org", None, None, None, None, Some(&proxy))
            .await
            .expect("proxy ipify");
        println!(
            "IP_CHECK direct_ip={} proxy_ip={} differs={}",
            direct_ip.trim(),
            proxy_ip.trim(),
            direct_ip.trim() != proxy_ip.trim()
        );
        assert_ne!(
            direct_ip.trim(),
            proxy_ip.trim(),
            "Proxy IP matched direct IP! VPN proxy is not masking your IP."
        );

        // 2. Fail-closed test for reqwest (dead proxy must NOT fall back to direct)
        let dead_proxy = ProxyConfig {
            enabled: true,
            host: "127.0.0.1".into(),
            port: 1,
            username: None,
            password: None,
        };
        let reqwest_dead = fetch_text("https://api.ipify.org", None, None, None, None, Some(&dead_proxy)).await;
        println!("REQWEST_DEAD_PROXY_ERR={:?}", reqwest_dead.as_ref().err());
        assert!(reqwest_dead.is_err(), "reqwest leaked direct connection when proxy was dead!");

        // 3. Fail-closed test for libmpv on an HTTPS HLS stream (dead proxy must NOT play)
        let mpv = crate::player::create_headless_mpv().expect("headless mpv");
        let settings = crate::models::AppSettings::default();
        crate::player::apply_settings_to_mpv(&mpv, &settings, Some(&dead_proxy));
        let test_hls = "https://fast-tailor.3catdirectes.cat/v1/channel/ccma-channel2/hls.m3u8";
        let _ = mpv.command(&["loadfile", test_hls, "replace"]);
        let mut leaked_play = false;
        for _ in 0..20 {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            if mpv.get_property_f64("time-pos").unwrap_or(0.0) > 0.05 {
                leaked_play = true;
                break;
            }
        }
        println!("MPV_DEAD_PROXY_LEAKED={}", leaked_play);
        assert!(!leaked_play, "CRITICAL: libmpv bypassed dead http-proxy and played directly!");

        // 4. Fail-closed test for ffmpeg on HTTPS HLS stream (dead proxy must fail)
        let ff = std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-t", "1", "-i", test_hls, "-f", "null", "-"])
            .env("http_proxy", "http://127.0.0.1:1")
            .env("https_proxy", "http://127.0.0.1:1")
            .status()
            .expect("ffmpeg run");
        println!("FFMPEG_DEAD_PROXY_SUCCESS={}", ff.success());
        assert!(!ff.success(), "CRITICAL: ffmpeg bypassed dead http_proxy/https_proxy and connected directly!");
    }
}
