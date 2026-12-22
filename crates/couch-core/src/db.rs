//! SQLite persistence layer in WAL mode (R4, R7, R15, R16, R17).
//! Stores sources, channels, persistent channel/category overrides (keyed by stream URL / tvg-id
//! so edits survive playlist refreshes), favorites, EPG programs, recordings, settings, and session state.

use crate::models::{
    AppSettings, Category, Channel, ContentKind, EpgProgram, Recording, RecordingStatus,
    SessionState, Source, SourceKind,
};
use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

impl Database {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        if let Some(parent) = path.as_ref().parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).context("opening SQLite database")?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;

        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS sources (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                kind TEXT NOT NULL,
                url_or_path TEXT NOT NULL,
                username TEXT,
                secret_key TEXT,
                enabled INTEGER NOT NULL DEFAULT 1,
                user_agent TEXT,
                referer TEXT,
                refresh_interval_mins INTEGER NOT NULL DEFAULT 360,
                epg_url TEXT,
                last_refreshed_at INTEGER
            );

            CREATE TABLE IF NOT EXISTS channels (
                id TEXT PRIMARY KEY,
                source_id TEXT NOT NULL,
                name TEXT NOT NULL,
                url TEXT NOT NULL,
                group_title TEXT NOT NULL,
                tvg_id TEXT,
                tvg_name TEXT,
                tvg_logo TEXT,
                tvg_shift REAL,
                resolution TEXT,
                content_kind TEXT NOT NULL DEFAULT 'live',
                vlc_opts_json TEXT NOT NULL DEFAULT '[]',
                catchup TEXT,
                catchup_days INTEGER,
                catchup_source TEXT,
                extra_attrs_json TEXT NOT NULL DEFAULT '{}'
            );
            CREATE INDEX IF NOT EXISTS idx_channels_source ON channels(source_id);
            CREATE INDEX IF NOT EXISTS idx_channels_url ON channels(url);
            CREATE INDEX IF NOT EXISTS idx_channels_group ON channels(group_title);

            -- Persistent user overrides keyed by stream URL (survives playlist refreshes, R4)
            CREATE TABLE IF NOT EXISTS channel_overrides (
                stream_url TEXT PRIMARY KEY,
                tvg_id TEXT,
                custom_name TEXT,
                custom_group TEXT,
                hidden INTEGER NOT NULL DEFAULT 0,
                favorite INTEGER NOT NULL DEFAULT 0,
                epg_id_override TEXT,
                last_watched_at INTEGER
            );

            -- Persistent category visibility, pinning, ordering, and custom local groups (R4)
            CREATE TABLE IF NOT EXISTS categories (
                name TEXT PRIMARY KEY,
                is_custom INTEGER NOT NULL DEFAULT 0,
                enabled INTEGER NOT NULL DEFAULT 1,
                pinned INTEGER NOT NULL DEFAULT 0,
                sort_order INTEGER NOT NULL DEFAULT 0
            );

            -- EPG programs (R16, R17)
            CREATE TABLE IF NOT EXISTS epg_programs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                channel_epg_id TEXT NOT NULL,
                title TEXT NOT NULL,
                description TEXT,
                category TEXT,
                start_ts INTEGER NOT NULL,
                end_ts INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_epg_chan_time ON epg_programs(channel_epg_id, start_ts, end_ts);

            -- EPG channel display-name lookup table for fuzzy matching (R17)
            CREATE TABLE IF NOT EXISTS epg_channels (
                epg_id TEXT PRIMARY KEY,
                display_name TEXT NOT NULL
            );

            -- Recordings & Scheduled DVR Timers (R15)
            CREATE TABLE IF NOT EXISTS recordings (
                id TEXT PRIMARY KEY,
                channel_id TEXT NOT NULL,
                channel_name TEXT NOT NULL,
                stream_url TEXT NOT NULL,
                title TEXT NOT NULL,
                output_path TEXT NOT NULL,
                start_ts INTEGER NOT NULL,
                end_ts INTEGER,
                scheduled_end_ts INTEGER,
                status TEXT NOT NULL,
                file_size_bytes INTEGER NOT NULL DEFAULT 0,
                error_message TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_recordings_status ON recordings(status, start_ts);

            -- Key-value store for AppSettings & SessionState
            CREATE TABLE IF NOT EXISTS kv_store (
                key TEXT PRIMARY KEY,
                value_json TEXT NOT NULL
            );

            -- Clean up any orphaned non-custom categories left from deleted sources
            DELETE FROM categories
            WHERE is_custom = 0
              AND name NOT IN (SELECT DISTINCT group_title FROM channels);
            "#,
        )?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    // ---- Sources ----

    pub fn upsert_source(&self, s: &Source) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let kind = serde_json::to_string(&s.kind)?.trim_matches('"').to_string();
        conn.execute(
            r#"INSERT INTO sources (id, name, kind, url_or_path, username, secret_key, enabled, user_agent, referer, refresh_interval_mins, epg_url, last_refreshed_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
               ON CONFLICT(id) DO UPDATE SET
                 name=excluded.name, kind=excluded.kind, url_or_path=excluded.url_or_path,
                 username=excluded.username, secret_key=excluded.secret_key, enabled=excluded.enabled,
                 user_agent=excluded.user_agent, referer=excluded.referer,
                 refresh_interval_mins=excluded.refresh_interval_mins, epg_url=excluded.epg_url,
                 last_refreshed_at=excluded.last_refreshed_at"#,
            params![
                s.id,
                s.name,
                kind,
                s.url_or_path,
                s.username,
                s.secret_key,
                s.enabled as i32,
                s.user_agent,
                s.referer,
                s.refresh_interval_mins,
                s.epg_url,
                s.last_refreshed_at,
            ],
        )?;
        Ok(())
    }

    pub fn list_sources(&self) -> Result<Vec<Source>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, kind, url_or_path, username, secret_key, enabled, user_agent, referer, refresh_interval_mins, epg_url, last_refreshed_at FROM sources ORDER BY name",
        )?;
        let rows = stmt.query_map([], |r| {
            let kind_str: String = r.get(2)?;
            let kind = match kind_str.as_str() {
                "m3u_file" => SourceKind::M3uFile,
                "xtream" => SourceKind::Xtream,
                _ => SourceKind::M3uUrl,
            };
            Ok(Source {
                id: r.get(0)?,
                name: r.get(1)?,
                kind,
                url_or_path: r.get(3)?,
                username: r.get(4)?,
                secret_key: r.get(5)?,
                enabled: r.get::<_, i32>(6)? != 0,
                user_agent: r.get(7)?,
                referer: r.get(8)?,
                refresh_interval_mins: r.get(9)?,
                epg_url: r.get(10)?,
                last_refreshed_at: r.get(11)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn delete_source(&self, source_id: &str) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM channels WHERE source_id = ?1", params![source_id])?;
        tx.execute("DELETE FROM sources WHERE id = ?1", params![source_id])?;
        tx.execute(
            "DELETE FROM categories WHERE is_custom = 0 AND name NOT IN (SELECT DISTINCT group_title FROM channels)",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    // ---- Channels & Playlist Refresh ----

    /// Replace all channels for a given source while preserving all user overrides
    /// (`channel_overrides` and `categories`), and apply category priority ordering.
    pub fn replace_source_channels(&self, source_id: &str, channels: &[Channel]) -> Result<()> {
        self.replace_source_channels_with_priority(source_id, channels, "")
    }

    pub fn replace_source_channels_with_priority(
        &self,
        source_id: &str,
        channels: &[Channel],
        priority_csv: &str,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM channels WHERE source_id = ?1", params![source_id])?;

        {
            let mut stmt = tx.prepare(
                r#"INSERT OR REPLACE INTO channels (
                    id, source_id, name, url, group_title, tvg_id, tvg_name, tvg_logo, tvg_shift,
                    resolution, content_kind, vlc_opts_json, catchup, catchup_days, catchup_source, extra_attrs_json
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)"#,
            )?;
            let mut cat_stmt = tx.prepare(
                r#"INSERT INTO categories (name, is_custom, enabled, pinned, sort_order)
                   VALUES (?1, 0, 1, 0, ?2)
                   ON CONFLICT(name) DO UPDATE SET sort_order = excluded.sort_order"#,
            )?;

            for ch in channels {
                let kind_str = match ch.content_kind {
                    ContentKind::Live => "live",
                    ContentKind::Movie => "movie",
                    ContentKind::Series => "series",
                };
                let vlc_json = serde_json::to_string(&ch.vlc_opts)?;
                let extra_json = serde_json::to_string(&ch.extra_attrs)?;
                stmt.execute(params![
                    ch.id,
                    source_id,
                    ch.name,
                    ch.url,
                    ch.group_title,
                    ch.tvg_id,
                    ch.tvg_name,
                    ch.tvg_logo,
                    ch.tvg_shift,
                    ch.resolution,
                    kind_str,
                    vlc_json,
                    ch.catchup,
                    ch.catchup_days,
                    ch.catchup_source,
                    extra_json,
                ])?;
                let order = crate::m3u::category_priority_order(&ch.group_title, priority_csv);
                cat_stmt.execute(params![ch.group_title, order])?;
            }
        }

        tx.execute(
            "DELETE FROM categories WHERE is_custom = 0 AND name NOT IN (SELECT DISTINCT group_title FROM channels)",
            [],
        )?;
        tx.execute(
            "UPDATE sources SET last_refreshed_at = ?1 WHERE id = ?2",
            params![chrono::Utc::now().timestamp(), source_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Apply English-only filtering and category priority ordering to all currently stored channels.
    /// Returns `(kept_count, removed_count)`.
    pub fn apply_import_filter(&self, english_only: bool, priority_csv: &str) -> Result<(usize, usize)> {
        let all = self.list_channels(true)?;
        let mut to_delete = Vec::new();
        let mut kept = 0usize;
        for ch in &all {
            if english_only && !crate::m3u::is_english_channel(ch) {
                to_delete.push(ch.id.clone());
            } else {
                kept += 1;
            }
        }
        let removed = to_delete.len();

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        if !to_delete.is_empty() {
            let mut del_stmt = tx.prepare("DELETE FROM channels WHERE id = ?1")?;
            for id in &to_delete {
                del_stmt.execute(params![id])?;
            }
        }
        tx.execute(
            "DELETE FROM categories WHERE is_custom = 0 AND name NOT IN (SELECT DISTINCT group_title FROM channels)",
            [],
        )?;
        // Update sort_order for all remaining non-custom categories
        let cat_names: Vec<String> = {
            let mut s = tx.prepare("SELECT name FROM categories WHERE is_custom = 0")?;
            let rows = s.query_map([], |r| r.get::<_, String>(0))?;
            rows.filter_map(Result::ok).collect()
        };
        {
            let mut upd = tx.prepare("UPDATE categories SET sort_order = ?2 WHERE name = ?1")?;
            for name in cat_names {
                let order = crate::m3u::category_priority_order(&name, priority_csv);
                upd.execute(params![name, order])?;
            }
        }
        tx.commit()?;
        Ok((kept, removed))
    }

    /// Query all channels merged with `channel_overrides` and `categories` visibility.
    pub fn list_channels(&self, include_hidden: bool) -> Result<Vec<Channel>> {
        let conn = self.conn.lock().unwrap();
        let sql = r#"
            SELECT
                c.id, c.source_id, c.name, c.url, c.group_title, c.tvg_id, c.tvg_name,
                c.tvg_logo, c.tvg_shift, c.resolution, c.content_kind, c.vlc_opts_json,
                c.catchup, c.catchup_days, c.catchup_source, c.extra_attrs_json,
                COALESCE(o.custom_name, c.name) AS display_name,
                COALESCE(o.custom_group, c.group_title) AS display_group,
                COALESCE(o.hidden, 0) AS hidden,
                COALESCE(o.favorite, 0) AS favorite,
                o.epg_id_override,
                o.last_watched_at,
                COALESCE(cat.enabled, 1) AS cat_enabled
            FROM channels c
            LEFT JOIN sources s ON s.id = c.source_id
            LEFT JOIN channel_overrides o ON o.stream_url = c.url
            LEFT JOIN categories cat ON cat.name = COALESCE(o.custom_group, c.group_title)
            WHERE COALESCE(s.enabled, 1) = 1
        "#;

        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], |r| {
            let hidden = r.get::<_, i32>(18)? != 0;
            let cat_enabled = r.get::<_, i32>(22)? != 0;
            let effective_hidden = hidden || !cat_enabled;
            let kind_str: String = r.get(10)?;
            let content_kind = match kind_str.as_str() {
                "movie" => ContentKind::Movie,
                "series" => ContentKind::Series,
                _ => ContentKind::Live,
            };
            let vlc_json: String = r.get(11)?;
            let extra_json: String = r.get(15)?;
            let vlc_opts: Vec<(String, String)> = serde_json::from_str(&vlc_json).unwrap_or_default();
            let extra_attrs: BTreeMap<String, String> =
                serde_json::from_str(&extra_json).unwrap_or_default();

            Ok((
                effective_hidden,
                Channel {
                    id: r.get(0)?,
                    source_id: r.get(1)?,
                    name: r.get(2)?,
                    url: r.get(3)?,
                    group_title: r.get(4)?,
                    tvg_id: r.get(5)?,
                    tvg_name: r.get(6)?,
                    tvg_logo: r.get(7)?,
                    tvg_shift: r.get(8)?,
                    resolution: r.get(9)?,
                    content_kind,
                    vlc_opts,
                    catchup: r.get(12)?,
                    catchup_days: r.get(13)?,
                    catchup_source: r.get(14)?,
                    extra_attrs,
                    display_name: r.get(16)?,
                    display_group: r.get(17)?,
                    hidden,
                    favorite: r.get::<_, i32>(19)? != 0,
                    epg_id_override: r.get(20)?,
                    last_watched_at: r.get(21)?,
                },
            ))
        })?;

        let mut out = Vec::new();
        for item in rows.flatten() {
            if include_hidden || !item.0 {
                out.push(item.1);
            }
        }
        Ok(out)
    }

    // ---- Channel & Category Overrides (R4) ----

    pub fn set_channel_hidden(&self, stream_url: &str, hidden: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"INSERT INTO channel_overrides (stream_url, hidden) VALUES (?1, ?2)
               ON CONFLICT(stream_url) DO UPDATE SET hidden = excluded.hidden"#,
            params![stream_url, hidden as i32],
        )?;
        Ok(())
    }

    pub fn bulk_set_channels_hidden(&self, stream_urls: &[String], hidden: bool) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                r#"INSERT INTO channel_overrides (stream_url, hidden) VALUES (?1, ?2)
                   ON CONFLICT(stream_url) DO UPDATE SET hidden = excluded.hidden"#,
            )?;
            for u in stream_urls {
                stmt.execute(params![u, hidden as i32])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_channel_favorite(&self, stream_url: &str, favorite: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"INSERT INTO channel_overrides (stream_url, favorite) VALUES (?1, ?2)
               ON CONFLICT(stream_url) DO UPDATE SET favorite = excluded.favorite"#,
            params![stream_url, favorite as i32],
        )?;
        Ok(())
    }

    pub fn update_channel_override(
        &self,
        stream_url: &str,
        custom_name: Option<&str>,
        custom_group: Option<&str>,
        epg_id_override: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        if let Some(grp) = custom_group.filter(|g| !g.trim().is_empty()) {
            conn.execute(
                "INSERT OR IGNORE INTO categories (name, is_custom, enabled, pinned, sort_order) VALUES (?1, 1, 1, 0, 0)",
                params![grp],
            )?;
        }
        conn.execute(
            r#"INSERT INTO channel_overrides (stream_url, custom_name, custom_group, epg_id_override)
               VALUES (?1, ?2, ?3, ?4)
               ON CONFLICT(stream_url) DO UPDATE SET
                 custom_name = excluded.custom_name,
                 custom_group = excluded.custom_group,
                 epg_id_override = excluded.epg_id_override"#,
            params![
                stream_url,
                custom_name.filter(|s| !s.trim().is_empty()),
                custom_group.filter(|s| !s.trim().is_empty()),
                epg_id_override.filter(|s| !s.trim().is_empty()),
            ],
        )?;
        Ok(())
    }

    pub fn record_channel_watched(&self, stream_url: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = chrono::Utc::now().timestamp();
        conn.execute(
            r#"INSERT INTO channel_overrides (stream_url, last_watched_at) VALUES (?1, ?2)
               ON CONFLICT(stream_url) DO UPDATE SET last_watched_at = excluded.last_watched_at"#,
            params![stream_url, now],
        )?;
        Ok(())
    }

    pub fn list_categories(&self, include_disabled: bool) -> Result<Vec<Category>> {
        self.list_categories_for_kind(include_disabled, None)
    }

    pub fn list_categories_for_kind(
        &self,
        include_disabled: bool,
        kind: Option<ContentKind>,
    ) -> Result<Vec<Category>> {
        let conn = self.conn.lock().unwrap();
        let kind_str: Option<&str> = kind.map(|k| match k {
            ContentKind::Live => "live",
            ContentKind::Movie => "movie",
            ContentKind::Series => "series",
        });
        let sql = r#"
            SELECT cat.name, cat.is_custom, cat.enabled, cat.pinned, cat.sort_order,
                   COUNT(CASE WHEN COALESCE(s.enabled, 1) = 1
                                   AND (?2 IS NULL OR c.content_kind = ?2)
                              THEN c.id END) AS ch_count
            FROM categories cat
            LEFT JOIN channels c ON c.group_title = cat.name
            LEFT JOIN sources s ON s.id = c.source_id
            LEFT JOIN channel_overrides o ON o.stream_url = c.url
            WHERE (?1 = 1 OR cat.enabled = 1)
            GROUP BY cat.name
            HAVING (?1 = 1 OR cat.is_custom = 1 OR ch_count > 0)
            ORDER BY cat.pinned DESC, cat.sort_order ASC, cat.name ASC
        "#;
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(params![include_disabled as i32, kind_str], |r| {
            Ok(Category {
                name: r.get(0)?,
                is_custom: r.get::<_, i32>(1)? != 0,
                enabled: r.get::<_, i32>(2)? != 0,
                pinned: r.get::<_, i32>(3)? != 0,
                sort_order: r.get(4)?,
                channel_count: r.get::<_, i64>(5)? as usize,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn set_category_enabled(&self, name: &str, enabled: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"INSERT INTO categories (name, is_custom, enabled, pinned, sort_order) VALUES (?1, 0, ?2, 0, 0)
               ON CONFLICT(name) DO UPDATE SET enabled = excluded.enabled"#,
            params![name, enabled as i32],
        )?;
        Ok(())
    }

    pub fn set_category_pinned(&self, name: &str, pinned: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE categories SET pinned = ?2 WHERE name = ?1",
            params![name, pinned as i32],
        )?;
        Ok(())
    }

    pub fn create_custom_category(&self, name: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO categories (name, is_custom, enabled, pinned, sort_order) VALUES (?1, 1, 1, 1, -10)",
            params![name.trim()],
        )?;
        Ok(())
    }

    // ---- EPG ----

    pub fn replace_epg_data(
        &self,
        epg_channels: &[(String, String)],
        programs: &[EpgProgram],
        retain_past_days: u32,
        retain_future_days: u32,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let now = chrono::Utc::now().timestamp();
        let min_ts = now - (retain_past_days as i64) * 86_400;
        let max_ts = now + (retain_future_days as i64) * 86_400;

        let tx = conn.transaction()?;
        {
            let mut ch_stmt = tx.prepare(
                "INSERT OR REPLACE INTO epg_channels (epg_id, display_name) VALUES (?1, ?2)",
            )?;
            for (id, name) in epg_channels {
                ch_stmt.execute(params![id, name])?;
            }

            let mut prog_stmt = tx.prepare(
                "INSERT INTO epg_programs (channel_epg_id, title, description, category, start_ts, end_ts) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for p in programs {
                if p.end_ts >= min_ts && p.start_ts <= max_ts {
                    prog_stmt.execute(params![
                        p.channel_epg_id,
                        p.title,
                        p.description,
                        p.category,
                        p.start_ts,
                        p.end_ts,
                    ])?;
                }
            }
        }
        tx.execute(
            "DELETE FROM epg_programs WHERE end_ts < ?1 OR start_ts > ?2",
            params![min_ts, max_ts],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_epg_channels(&self) -> Result<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT epg_id, display_name FROM epg_channels")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn get_epg_programs_for_channel(
        &self,
        channel_epg_id: &str,
        from_ts: i64,
        to_ts: i64,
    ) -> Result<Vec<EpgProgram>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            r#"SELECT id, channel_epg_id, title, description, category, start_ts, end_ts
               FROM epg_programs
               WHERE channel_epg_id = ?1 AND end_ts > ?2 AND start_ts < ?3
               ORDER BY start_ts ASC"#,
        )?;
        let rows = stmt.query_map(params![channel_epg_id, from_ts, to_ts], |r| {
            Ok(EpgProgram {
                id: r.get(0)?,
                channel_epg_id: r.get(1)?,
                title: r.get(2)?,
                description: r.get(3)?,
                category: r.get(4)?,
                start_ts: r.get(5)?,
                end_ts: r.get(6)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    // ---- Recordings (R15) ----

    pub fn upsert_recording(&self, rec: &Recording) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let status = match rec.status {
            RecordingStatus::Scheduled => "scheduled",
            RecordingStatus::Recording => "recording",
            RecordingStatus::Completed => "completed",
            RecordingStatus::Failed => "failed",
            RecordingStatus::Cancelled => "cancelled",
        };
        conn.execute(
            r#"INSERT INTO recordings (
                id, channel_id, channel_name, stream_url, title, output_path,
                start_ts, end_ts, scheduled_end_ts, status, file_size_bytes, error_message
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
            ON CONFLICT(id) DO UPDATE SET
                end_ts=excluded.end_ts, status=excluded.status,
                file_size_bytes=excluded.file_size_bytes, error_message=excluded.error_message"#,
            params![
                rec.id,
                rec.channel_id,
                rec.channel_name,
                rec.stream_url,
                rec.title,
                rec.output_path,
                rec.start_ts,
                rec.end_ts,
                rec.scheduled_end_ts,
                status,
                rec.file_size_bytes as i64,
                rec.error_message,
            ],
        )?;
        Ok(())
    }

    pub fn list_recordings(&self) -> Result<Vec<Recording>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            r#"SELECT id, channel_id, channel_name, stream_url, title, output_path,
                      start_ts, end_ts, scheduled_end_ts, status, file_size_bytes, error_message
               FROM recordings ORDER BY start_ts DESC"#,
        )?;
        let rows = stmt.query_map([], |r| {
            let st: String = r.get(9)?;
            let status = match st.as_str() {
                "scheduled" => RecordingStatus::Scheduled,
                "recording" => RecordingStatus::Recording,
                "completed" => RecordingStatus::Completed,
                "failed" => RecordingStatus::Failed,
                _ => RecordingStatus::Cancelled,
            };
            Ok(Recording {
                id: r.get(0)?,
                channel_id: r.get(1)?,
                channel_name: r.get(2)?,
                stream_url: r.get(3)?,
                title: r.get(4)?,
                output_path: r.get(5)?,
                start_ts: r.get(6)?,
                end_ts: r.get(7)?,
                scheduled_end_ts: r.get(8)?,
                status,
                file_size_bytes: r.get::<_, i64>(10)? as u64,
                error_message: r.get(11)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn delete_recording(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM recordings WHERE id = ?1", params![id])?;
        Ok(())
    }

    // ---- Settings & Session State ----

    pub fn load_settings(&self) -> AppSettings {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT value_json FROM kv_store WHERE key = 'app_settings'",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default()
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let json = serde_json::to_string(settings)?;
        conn.execute(
            "INSERT INTO kv_store (key, value_json) VALUES ('app_settings', ?1) ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![json],
        )?;
        Ok(())
    }

    pub fn load_session(&self) -> SessionState {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT value_json FROM kv_store WHERE key = 'session_state'",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or(SessionState {
            volume: 100.0,
            ..Default::default()
        })
    }

    pub fn save_session(&self, session: &SessionState) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let json = serde_json::to_string(session)?;
        conn.execute(
            "INSERT INTO kv_store (key, value_json) VALUES ('session_state', ?1) ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![json],
        )?;
        Ok(())
    }

    pub fn vacuum(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch("VACUUM;")?;
        Ok(())
    }

    /// Flush and truncate the SQLite WAL journal without touching EPG, sources, or channels.
    pub fn checkpoint_wal(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        Ok(())
    }

    /// Clear cached EPG tables only (`epg_programs`, `epg_channels`).
    /// Returns `(epg_programs_removed, epg_channels_removed)`.
    pub fn clear_epg_cache(&self) -> Result<(usize, usize)> {
        let conn = self.conn.lock().unwrap();
        let prog_del = conn.execute("DELETE FROM epg_programs", [])?;
        let chan_del = conn.execute("DELETE FROM epg_channels", [])?;
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        Ok((prog_del, chan_del))
    }

    pub fn reset_all(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            "DELETE FROM channels; DELETE FROM channel_overrides; DELETE FROM categories; DELETE FROM epg_programs; DELETE FROM epg_channels; DELETE FROM recordings; DELETE FROM sources; VACUUM;",
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::m3u::parse_m3u;

    #[test]
    fn channel_and_category_overrides_survive_playlist_refresh() {
        let db = Database::open_in_memory().unwrap();
        let src = Source {
            id: "s1".into(),
            name: "Test".into(),
            kind: SourceKind::M3uUrl,
            url_or_path: "http://example.com/list.m3u".into(),
            username: None,
            secret_key: None,
            enabled: true,
            user_agent: None,
            referer: None,
            refresh_interval_mins: 60,
            epg_url: None,
            last_refreshed_at: None,
        };
        db.upsert_source(&src).unwrap();

        let m3u_v1 = r#"#EXTM3U
#EXTINF:-1 tvg-id="c1" group-title="News",News One
http://ex/news1.ts
#EXTINF:-1 tvg-id="c2" group-title="Junk",Spam Channel
http://ex/spam.ts
#EXTINF:-1 tvg-id="c3" group-title="Sports",Sports One
http://ex/sports1.ts
"#;
        let p1 = parse_m3u(m3u_v1, "s1");
        db.replace_source_channels("s1", &p1.channels).unwrap();

        // Apply R4 edits: rename News One, move to custom group, hide Spam category, favorite Sports One
        db.create_custom_category("My Top Picks").unwrap();
        db.update_channel_override(
            "http://ex/news1.ts",
            Some("My Custom News"),
            Some("My Top Picks"),
            Some("override.epg.id"),
        )
        .unwrap();
        db.set_category_enabled("Junk", false).unwrap();
        db.set_channel_favorite("http://ex/sports1.ts", true).unwrap();

        // Simulate playlist refresh with updated upstream names/extra channels
        let m3u_v2 = r#"#EXTM3U
#EXTINF:-1 tvg-id="c1" group-title="News",News One Upstream Renamed
http://ex/news1.ts
#EXTINF:-1 tvg-id="c2" group-title="Junk",Spam Channel Still Here
http://ex/spam.ts
#EXTINF:-1 tvg-id="c3" group-title="Sports",Sports One
http://ex/sports1.ts
"#;
        let p2 = parse_m3u(m3u_v2, "s1");
        db.replace_source_channels("s1", &p2.channels).unwrap();

        // Visible channels should exclude disabled "Junk" category and keep rename + custom group + favorite
        let visible = db.list_channels(false).unwrap();
        assert_eq!(visible.len(), 2);
        let news = visible.iter().find(|c| c.url == "http://ex/news1.ts").unwrap();
        assert_eq!(news.display_name, "My Custom News");
        assert_eq!(news.display_group, "My Top Picks");
        assert_eq!(news.epg_id_override.as_deref(), Some("override.epg.id"));
        let sports = visible.iter().find(|c| c.url == "http://ex/sports1.ts").unwrap();
        assert!(sports.favorite);
    }

    #[test]
    fn deleting_source_prunes_orphaned_categories_but_keeps_custom_groups() {
        let db = Database::open_in_memory().unwrap();
        let src = Source {
            id: "s_del".into(),
            name: "Temp".into(),
            kind: SourceKind::M3uUrl,
            url_or_path: "http://example.com/temp.m3u".into(),
            username: None,
            secret_key: None,
            enabled: true,
            user_agent: None,
            referer: None,
            refresh_interval_mins: 60,
            epg_url: None,
            last_refreshed_at: None,
        };
        db.upsert_source(&src).unwrap();
        let m3u = "#EXTM3U\n#EXTINF:-1 group-title=\"EphemeralNews\",Ch 1\nhttp://ex/1.ts\n";
        let parsed = parse_m3u(m3u, "s_del");
        db.replace_source_channels("s_del", &parsed.channels).unwrap();
        db.create_custom_category("My Custom Group").unwrap();

        assert!(db.list_categories(true).unwrap().iter().any(|c| c.name == "EphemeralNews"));

        db.delete_source("s_del").unwrap();

        let cats = db.list_categories(true).unwrap();
        assert!(!cats.iter().any(|c| c.name == "EphemeralNews"));
        assert!(cats.iter().any(|c| c.name == "My Custom Group"));
    }

    #[test]
    fn clear_cache_removes_epg_only_and_reports_counts() {
        let db = Database::open_in_memory().unwrap();
        let now = chrono::Utc::now().timestamp();
        let progs = vec![EpgProgram {
            id: 0,
            channel_epg_id: "ch1".into(),
            title: "Show".into(),
            description: None,
            category: None,
            start_ts: now,
            end_ts: now + 3600,
        }];
        db.replace_epg_data(&[("ch1".into(), "Channel 1".into())], &progs, 7, 14)
            .unwrap();

        let (p1, c1) = db.clear_epg_cache().unwrap();
        assert_eq!((p1, c1), (1, 1));

        // Second call reports 0, 0 (already clean)
        let (p2, c2) = db.clear_epg_cache().unwrap();
        assert_eq!((p2, c2), (0, 0));
    }
}
