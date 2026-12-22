use couch_core::db::Database;
use couch_core::logging::LogBuffer;
use couch_core::models::{AppSettings, Channel, ProxyConfig, SessionState};
use couch_core::recorder::RecorderManager;
use couch_core::secrets::SecretStore;
use couch_core::system::IdleInhibitor;
use gtk4::glib;
use gtk4::subclass::prelude::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub struct SyncStatus {
    pub active: bool,
    pub message: String,
    /// `Some(0.0..=1.0)` for determinate progress, `None` for pulsing indeterminate bar.
    pub fraction: Option<f64>,
    /// Unix timestamp when a terminal message (done/error) should auto-clear in the main header.
    pub clear_after_ts: Option<i64>,
}

/// Shared application state accessible from all UI windows and callbacks.
#[derive(Clone)]
pub struct AppContext {
    pub db: Database,
    pub recorder: RecorderManager,
    pub inhibitor: IdleInhibitor,
    pub logs: LogBuffer,
    pub secrets: Arc<SecretStore>,
    pub runtime: Arc<tokio::runtime::Runtime>,
    pub settings: Arc<std::sync::Mutex<AppSettings>>,
    pub session: Arc<std::sync::Mutex<SessionState>>,
    pub proxy_password: Arc<std::sync::Mutex<Option<String>>>,
    pub sync_status: Arc<std::sync::Mutex<SyncStatus>>,
}

impl AppContext {
    pub fn new(in_memory: bool) -> anyhow::Result<Self> {
        let db = if in_memory {
            Database::open_in_memory()?
        } else {
            let db_path = data_dir().join("couch.db");
            Database::open(db_path)?
        };
        let settings = db.load_settings();
        let session = db.load_session();
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(4)
                .build()?,
        );
        let secrets = Arc::new(SecretStore::default());
        let initial_proxy_pw = if let Some(ref k) = settings.proxy_secret_key {
            runtime.block_on(secrets.get_secret(k)).ok().flatten()
        } else {
            None
        };
        let logs = LogBuffer::new(1500);
        logs.set_verbose(settings.verbose_logging);
        if !in_memory {
            logs.set_log_file(Some(data_dir().join("couch.log")));
        }
        Ok(Self {
            db,
            recorder: RecorderManager::new(),
            inhibitor: IdleInhibitor::new(),
            logs,
            secrets,
            runtime,
            settings: Arc::new(std::sync::Mutex::new(settings)),
            session: Arc::new(std::sync::Mutex::new(session)),
            proxy_password: Arc::new(std::sync::Mutex::new(initial_proxy_pw)),
            sync_status: Arc::new(std::sync::Mutex::new(SyncStatus::default())),
        })
    }

    pub fn log_info(&self, msg: &str) {
        let line = format!("[{}] {}", chrono::Local::now().format("%H:%M:%S"), msg);
        self.logs.push(&line);
        tracing::info!("{}", couch_core::logging::scrub_secrets(msg));
    }

    pub fn log_verbose(&self, msg: &str) {
        if self.logs.is_verbose() {
            let line = format!("[{}] [VERBOSE] {}", chrono::Local::now().format("%H:%M:%S"), msg);
            self.logs.push(&line);
            tracing::debug!("{}", couch_core::logging::scrub_secrets(msg));
        }
    }

    pub fn settings_snapshot(&self) -> AppSettings {
        self.settings.lock().unwrap().clone()
    }

    pub fn update_settings(&self, new_settings: AppSettings) {
        *self.settings.lock().unwrap() = new_settings.clone();
        let _ = self.db.save_settings(&new_settings);
    }

    pub fn proxy_config(&self) -> ProxyConfig {
        let s = self.settings_snapshot();
        let pw = self.proxy_password.lock().unwrap().clone();
        ProxyConfig {
            enabled: s.proxy_enabled,
            host: s.proxy_host,
            port: s.proxy_port,
            username: if s.proxy_username.trim().is_empty() {
                None
            } else {
                Some(s.proxy_username)
            },
            password: pw,
        }
    }

    pub fn set_proxy_password(&self, pw: Option<String>) {
        *self.proxy_password.lock().unwrap() = pw.clone();
        let mut s = self.settings_snapshot();
        let key = "http_proxy_password".to_string();
        let secrets = self.secrets.clone();
        if let Some(p) = pw.filter(|x| !x.is_empty()) {
            s.proxy_secret_key = Some(key.clone());
            self.update_settings(s);
            self.runtime.spawn(async move {
                let _ = secrets.set_secret(&key, &p).await;
            });
        } else {
            s.proxy_secret_key = None;
            self.update_settings(s);
            self.runtime.spawn(async move {
                let _ = secrets.delete_secret(&key).await;
            });
        }
    }

    pub fn session_snapshot(&self) -> SessionState {
        self.session.lock().unwrap().clone()
    }

    pub fn update_session<F: FnOnce(&mut SessionState)>(&self, f: F) {
        let mut s = self.session.lock().unwrap();
        f(&mut s);
        let _ = self.db.save_session(&s);
    }

    pub fn set_sync_progress(&self, message: impl Into<String>, fraction: Option<f64>) {
        if let Ok(mut st) = self.sync_status.lock() {
            st.active = true;
            st.message = message.into();
            st.fraction = fraction;
            st.clear_after_ts = None;
        }
    }

    pub fn finish_sync(&self, message: impl Into<String>) {
        if let Ok(mut st) = self.sync_status.lock() {
            st.active = false;
            st.message = message.into();
            st.fraction = Some(1.0);
            st.clear_after_ts = Some(chrono::Utc::now().timestamp() + 6);
        }
    }

    pub fn sync_status_snapshot(&self) -> SyncStatus {
        self.sync_status.lock().unwrap().clone()
    }

    pub fn clear_sync_status(&self) {
        if let Ok(mut st) = self.sync_status.lock() {
            *st = SyncStatus::default();
        }
    }

    /// Clear disk cache (`~/.cache/couch`), in-memory logs, sync status, and SQLite WAL checkpoint
    /// without touching EPG data, sources, channels, settings, or favorites.
    /// Returns `(anything_cleared, summary_message)`.
    pub fn clear_app_cache(&self) -> (bool, String) {
        let mut disk_files: usize = 0;
        let mut disk_bytes: u64 = 0;
        let cache_dir = dirs::cache_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("couch");
        if cache_dir.exists() {
            if let Ok(entries) = std::fs::read_dir(&cache_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if let Ok(meta) = entry.metadata() {
                        if meta.is_file() {
                            disk_bytes += meta.len();
                            if std::fs::remove_file(&path).is_ok() {
                                disk_files += 1;
                            }
                        } else if meta.is_dir() {
                            if std::fs::remove_dir_all(&path).is_ok() {
                                disk_files += 1;
                            }
                        }
                    }
                }
            }
        }

        let _ = self.db.checkpoint_wal();
        let log_lines = self.logs.snapshot().len();
        self.logs.clear();
        let had_sync = !self.sync_status_snapshot().message.is_empty();
        self.clear_sync_status();

        let cleared_any = disk_files > 0 || log_lines > 0 || had_sync;
        let msg = if cleared_any {
            format!(
                "App cache cleared: {} disk cache items ({:.1} KB), {} log entries; mpv routing/proxy state reset (EPG preserved).",
                disk_files,
                (disk_bytes as f64) / 1024.0,
                log_lines
            )
        } else {
            "No cached files or logs to clear (already clean) — mpv routing/proxy state refreshed (EPG preserved)."
                .to_string()
        };
        (cleared_any, msg)
    }

    /// Clear cached EPG programs & channels only.
    pub fn clear_epg_cache(&self) -> (bool, String) {
        let (epg_progs, epg_chans) = self.db.clear_epg_cache().unwrap_or((0, 0));
        let cleared_any = epg_progs > 0 || epg_chans > 0;
        let msg = if cleared_any {
            format!(
                "EPG cache cleared: {} programs and {} channels removed.",
                epg_progs, epg_chans
            )
        } else {
            "No cached EPG data to clear (already clean).".to_string()
        };
        (cleared_any, msg)
    }
}

pub fn data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("couch")
}

// ---- GObject wrapper for virtualized gtk4::GridView (5,000+ channels at 60fps, R3) ----

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct ChannelItem {
        pub channel: RefCell<Option<Channel>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ChannelItem {
        const NAME: &'static str = "CouchChannelItem";
        type Type = super::ChannelItem;
    }

    impl ObjectImpl for ChannelItem {}
}

glib::wrapper! {
    pub struct ChannelItem(ObjectSubclass<imp::ChannelItem>);
}

impl ChannelItem {
    pub fn new(channel: Channel) -> Self {
        let obj: Self = glib::Object::new();
        *obj.imp().channel.borrow_mut() = Some(channel);
        obj
    }

    pub fn channel(&self) -> Option<Channel> {
        self.imp().channel.borrow().clone()
    }
}
