use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    M3uUrl,
    M3uFile,
    Xtream,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContentKind {
    Live,
    Movie,
    Series,
}

impl Default for ContentKind {
    fn default() -> Self {
        Self::Live
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub kind: SourceKind,
    pub url_or_path: String,
    pub username: Option<String>,
    /// Secret reference key in GNOME Keyring / fallback file (never stored raw in SQLite)
    pub secret_key: Option<String>,
    pub enabled: bool,
    pub user_agent: Option<String>,
    pub referer: Option<String>,
    pub refresh_interval_mins: u32,
    pub epg_url: Option<String>,
    pub last_refreshed_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Channel {
    pub id: String,
    pub source_id: String,
    pub name: String,
    pub url: String,
    pub group_title: String,
    pub tvg_id: Option<String>,
    pub tvg_name: Option<String>,
    pub tvg_logo: Option<String>,
    pub tvg_shift: Option<f64>,
    pub resolution: Option<String>,
    pub content_kind: ContentKind,
    pub vlc_opts: Vec<(String, String)>,
    pub catchup: Option<String>,
    pub catchup_days: Option<u32>,
    pub catchup_source: Option<String>,
    pub extra_attrs: BTreeMap<String, String>,
    // Resolved fields from overrides / user state
    pub display_name: String,
    pub display_group: String,
    pub hidden: bool,
    pub favorite: bool,
    pub epg_id_override: Option<String>,
    pub last_watched_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Category {
    pub name: String,
    pub is_custom: bool,
    pub enabled: bool,
    pub pinned: bool,
    pub sort_order: i32,
    pub channel_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpgProgram {
    pub id: i64,
    pub channel_epg_id: String,
    pub title: String,
    pub description: Option<String>,
    pub category: Option<String>,
    pub start_ts: i64,
    pub end_ts: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecordingStatus {
    Scheduled,
    Recording,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recording {
    pub id: String,
    pub channel_id: String,
    pub channel_name: String,
    pub stream_url: String,
    pub title: String,
    pub output_path: String,
    pub start_ts: i64,
    pub end_ts: Option<i64>,
    pub scheduled_end_ts: Option<i64>,
    pub status: RecordingStatus,
    pub file_size_bytes: u64,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ProxyConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl ProxyConfig {
    /// Build a full HTTP proxy URL (e.g. `http://user:pass@192.0.2.10:8888`).
    /// Returns `None` if disabled or host is empty.
    pub fn to_url(&self) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let host = self.host.trim();
        if host.is_empty() || self.port == 0 {
            return None;
        }
        let clean_host = host
            .strip_prefix("http://")
            .or_else(|| host.strip_prefix("https://"))
            .unwrap_or(host)
            .trim_end_matches('/');
        let user = self.username.as_deref().unwrap_or("").trim();
        let pass = self.password.as_deref().unwrap_or("");
        if !user.is_empty() {
            Some(format!("http://{}:{}@{}:{}", user, pass, clean_host, self.port))
        } else {
            Some(format!("http://{}:{}", clean_host, self.port))
        }
    }
}

fn default_proxy_port() -> u16 {
    8888
}

fn default_video_quality() -> String {
    "1080p".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    // Playback & Video
    pub hwdec: String,
    #[serde(default = "default_video_quality")]
    pub preferred_video_quality: String,
    pub aspect_ratio: String,
    pub deinterlace: bool,
    pub cache_secs: u32,
    pub auto_reconnect: bool,
    // Audio & Subtitles
    pub audio_device: String,
    pub hdmi_passthrough: bool,
    #[serde(default = "default_true")]
    pub audio_boost: bool,
    pub preferred_audio_lang: String,
    pub preferred_sub_lang: String,
    pub sub_font_size: u32,
    // Recording (DVR)
    pub recording_dir: String,
    pub recording_container: String,
    pub pre_padding_mins: u32,
    pub post_padding_mins: u32,
    pub max_concurrent_recordings: u32,
    pub disk_warn_gb: u32,
    // EPG
    pub epg_refresh_hours: u32,
    pub epg_retain_past_days: u32,
    pub epg_retain_future_days: u32,
    pub epg_global_shift_hours: f64,
    pub manual_epg_urls: Vec<String>,
    // Interface & Couch Mode
    pub theme: String,
    pub resume_last_channel: bool,
    pub osd_hide_secs: u32,
    pub cursor_hide_secs: u32,
    pub legal_notice_accepted: bool,
    // HTTP Proxy (VPN)
    #[serde(default)]
    pub proxy_enabled: bool,
    #[serde(default)]
    pub proxy_host: String,
    #[serde(default = "default_proxy_port")]
    pub proxy_port: u16,
    #[serde(default)]
    pub proxy_username: String,
    #[serde(default)]
    pub proxy_secret_key: Option<String>,
    // Import Filter & Category Priority
    #[serde(default)]
    pub import_english_only: bool,
    #[serde(default)]
    pub priority_categories: String,
    // Diagnostics
    #[serde(default)]
    pub verbose_logging: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        let rec_dir = dirs::video_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| "/tmp".into()))
            .join("Couch Recordings")
            .to_string_lossy()
            .to_string();
        Self {
            hwdec: "auto-safe".to_string(),
            preferred_video_quality: "1080p".to_string(),
            aspect_ratio: "auto".to_string(),
            deinterlace: false,
            cache_secs: 10,
            auto_reconnect: true,
            audio_device: "auto".to_string(),
            hdmi_passthrough: false,
            audio_boost: true,
            preferred_audio_lang: "eng,en".to_string(),
            preferred_sub_lang: "eng,en".to_string(),
            sub_font_size: 42,
            recording_dir: rec_dir,
            recording_container: "ts".to_string(),
            pre_padding_mins: 2,
            post_padding_mins: 5,
            max_concurrent_recordings: 2,
            disk_warn_gb: 5,
            epg_refresh_hours: 12,
            epg_retain_past_days: 7,
            epg_retain_future_days: 14,
            epg_global_shift_hours: 0.0,
            manual_epg_urls: Vec::new(),
            theme: "system".to_string(),
            resume_last_channel: false,
            osd_hide_secs: 4,
            cursor_hide_secs: 3,
            legal_notice_accepted: false,
            proxy_enabled: false,
            proxy_host: String::new(),
            proxy_port: 8888,
            proxy_username: String::new(),
            proxy_secret_key: None,
            import_english_only: false,
            priority_categories: String::new(),
            verbose_logging: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionState {
    pub last_category: Option<String>,
    pub last_channel_id: Option<String>,
    pub scroll_position: f64,
    pub volume: f64,
    pub muted: bool,
}
