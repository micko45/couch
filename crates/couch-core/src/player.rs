//! High-level libmpv playback configuration, per-channel `#EXTVLCOPT` mapping,
//! telemetry stats, and exponential-backoff reconnect policy (R13, R14).

use crate::models::{AppSettings, Channel, ProxyConfig};
use crate::mpv_ffi::MpvHandle;
use anyhow::Result;
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct PlaybackStats {
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub hwdec_current: Option<String>,
    pub resolution: Option<String>,
    pub time_pos: f64,
    pub paused: bool,
    pub paused_for_cache: bool,
    pub cache_buffering_pct: Option<f64>,
    pub cache_duration_secs: Option<f64>,
    pub cache_speed_bps: Option<f64>,
    pub dropped_frames: i64,
    pub core_idle: bool,
}

/// Exponential backoff reconnect tracker (1s, 2s, 4s, cap 3 retries) (R13).
#[derive(Debug, Clone)]
pub struct ReconnectPolicy {
    pub max_retries: u32,
    pub attempts: u32,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            attempts: 0,
        }
    }
}

impl ReconnectPolicy {
    pub fn reset(&mut self) {
        self.attempts = 0;
    }

    /// Returns the next backoff duration (1s, 2s, 4s) or `None` if cap reached.
    pub fn next_delay(&mut self) -> Option<Duration> {
        if self.attempts >= self.max_retries {
            return None;
        }
        let secs = 1u64 << self.attempts; // 1, 2, 4
        self.attempts += 1;
        Some(Duration::from_secs(secs))
    }
}

/// Apply `AppSettings` (and optional HTTP proxy) to an initialized `MpvHandle` (R14).
pub fn apply_settings_to_mpv(
    mpv: &MpvHandle,
    settings: &AppSettings,
    proxy: Option<&ProxyConfig>,
) {
    let _ = mpv.set_property_string("hwdec", &settings.hwdec);
    let hls_bitrate = match settings.preferred_video_quality.as_str() {
        "max" => "max",
        "720p" => "4000000",
        "480p" => "1800000",
        _ => "8000000", // 1080p standard default
    };
    let _ = mpv.set_property_string("hls-bitrate", hls_bitrate);
    let _ = mpv.set_property_bool("deinterlace", settings.deinterlace);
    if settings.aspect_ratio != "auto" && !settings.aspect_ratio.is_empty() {
        let _ = mpv.set_property_string("video-aspect-override", &settings.aspect_ratio);
    } else {
        let _ = mpv.set_property_string("video-aspect-override", "-1");
    }
    let _ = mpv.set_property_string("cache", "yes");
    let _ = mpv.set_property_string("cache-secs", &settings.cache_secs.to_string());
    let _ = mpv.set_property_string("demuxer-readahead-secs", &settings.cache_secs.to_string());

    // PipeWire / Audio & HDMI bitstream passthrough (R14)
    if !settings.audio_device.is_empty() && settings.audio_device != "auto" {
        let _ = mpv.set_property_string("audio-device", &settings.audio_device);
    }
    if settings.hdmi_passthrough {
        let _ = mpv.set_property_string("audio-spdif", "ac3,eac3,dts");
        let _ = mpv.set_property_string("af", "");
    } else {
        let _ = mpv.set_property_string("audio-spdif", "");
        let _ = mpv.set_property_string("audio-normalize-downmix", "no");
        if settings.audio_boost {
            let _ = mpv.set_property_string("af", "lavfi=[dynaudnorm=f=150:g=15:p=0.95:m=10]");
        } else {
            let _ = mpv.set_property_string("af", "");
        }
    }
    if !settings.preferred_audio_lang.is_empty() {
        let _ = mpv.set_property_string("alang", &settings.preferred_audio_lang);
    }
    if !settings.preferred_sub_lang.is_empty() {
        let _ = mpv.set_property_string("slang", &settings.preferred_sub_lang);
    }
    let _ = mpv.set_property_string("sub-font-size", &settings.sub_font_size.to_string());

    // HTTP Proxy (for VPN routing through mpv/ffmpeg)
    if let Some(proxy_url) = proxy.and_then(|p| p.to_url()) {
        let _ = mpv.set_property_string("http-proxy", &proxy_url);
    } else {
        let _ = mpv.set_property_string("http-proxy", "");
    }
}

/// Apply per-channel `#EXTVLCOPT` arguments (e.g. `http-user-agent`, `http-referrer`) before loading.
pub fn apply_channel_vlc_opts(mpv: &MpvHandle, channel: &Channel, default_ua: Option<&str>) {
    let mut ua = default_ua.map(|s| s.to_string());
    let mut referer: Option<String> = None;

    for (k, v) in &channel.vlc_opts {
        match k.to_ascii_lowercase().as_str() {
            "http-user-agent" => ua = Some(v.clone()),
            "http-referrer" | "http-referer" => referer = Some(v.clone()),
            _ => {}
        }
    }

    if let Some(u) = ua.filter(|s| !s.is_empty()) {
        let _ = mpv.set_property_string("user-agent", &u);
    }
    if let Some(r) = referer.filter(|s| !s.is_empty()) {
        let _ = mpv.set_property_string("referrer", &r);
    } else {
        let _ = mpv.set_property_string("referrer", "");
    }
}

pub fn read_playback_stats(mpv: &MpvHandle) -> PlaybackStats {
    let w = mpv.get_property_string("video-params/w");
    let h = mpv.get_property_string("video-params/h");
    let resolution = match (w, h) {
        (Some(w), Some(h)) => Some(format!("{}x{}", w, h)),
        _ => None,
    };
    let dropped_vo = mpv.get_property_f64("frame-drop-count").unwrap_or(0.0) as i64;
    let dropped_dec = mpv.get_property_f64("decoder-frame-drop-count").unwrap_or(0.0) as i64;
    PlaybackStats {
        video_codec: mpv.get_property_string("video-codec"),
        audio_codec: mpv.get_property_string("audio-codec-name"),
        hwdec_current: mpv.get_property_string("hwdec-current"),
        resolution,
        time_pos: mpv.get_property_f64("time-pos").unwrap_or(0.0),
        paused: mpv.get_property_bool("pause").unwrap_or(false),
        paused_for_cache: mpv.get_property_bool("paused-for-cache").unwrap_or(false),
        cache_buffering_pct: mpv.get_property_f64("cache-buffering-state"),
        cache_duration_secs: mpv.get_property_f64("demuxer-cache-duration"),
        cache_speed_bps: mpv.get_property_f64("cache-speed"),
        dropped_frames: dropped_vo + dropped_dec,
        core_idle: mpv.get_property_bool("core-idle").unwrap_or(false),
    }
}

/// Headless player helper for automated tests & stream validation.
pub fn create_headless_mpv() -> Result<MpvHandle> {
    let mpv = MpvHandle::create()?;
    mpv.set_option_string("vo", "null")?;
    mpv.set_option_string("ao", "null")?;
    mpv.set_option_string("hwdec", "no")?;
    mpv.set_option_string("terminal", "no")?;
    mpv.initialize()?;
    Ok(mpv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_backoff_is_1_2_4_then_caps() {
        let mut p = ReconnectPolicy::default();
        assert_eq!(p.next_delay(), Some(Duration::from_secs(1)));
        assert_eq!(p.next_delay(), Some(Duration::from_secs(2)));
        assert_eq!(p.next_delay(), Some(Duration::from_secs(4)));
        assert_eq!(p.next_delay(), None);
        p.reset();
        assert_eq!(p.next_delay(), Some(Duration::from_secs(1)));
    }
}
