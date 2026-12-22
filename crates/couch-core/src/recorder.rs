//! DVR Recording Engine & Scheduler (R15).
//! Uses `ffmpeg -c copy` for near-zero CPU overhead, writing `.ts` or `.mkv` files.

use crate::db::Database;
use crate::models::{AppSettings, ProxyConfig, Recording, RecordingStatus};
use anyhow::{anyhow, Context, Result};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

struct ActiveRecording {
    rec: Recording,
    child: Child,
}

#[derive(Clone, Default)]
pub struct RecorderManager {
    active: Arc<Mutex<HashMap<String, ActiveRecording>>>,
}

impl RecorderManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_count(&self) -> usize {
        self.active.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_channel_recording(&self, channel_id: &str) -> bool {
        self.active
            .lock()
            .map(|m| m.values().any(|a| a.rec.channel_id == channel_id))
            .unwrap_or(false)
    }

    pub fn active_recording_id_for_channel(&self, channel_id: &str) -> Option<String> {
        self.active.lock().ok().and_then(|m| {
            m.values()
                .find(|a| a.rec.channel_id == channel_id)
                .map(|a| a.rec.id.clone())
        })
    }

    /// Start an instant recording immediately via `ffmpeg -c copy`.
    pub fn start_recording(
        &self,
        db: &Database,
        settings: &AppSettings,
        channel_id: &str,
        channel_name: &str,
        stream_url: &str,
        title: &str,
        scheduled_end_ts: Option<i64>,
        user_agent: Option<&str>,
        proxy: Option<&ProxyConfig>,
    ) -> Result<Recording> {
        {
            let map = self.active.lock().unwrap();
            if map.len() >= settings.max_concurrent_recordings as usize {
                return Err(anyhow!(
                    "Max concurrent recordings ({}) reached",
                    settings.max_concurrent_recordings
                ));
            }
        }

        let out_dir = PathBuf::from(&settings.recording_dir);
        fs::create_dir_all(&out_dir)
            .with_context(|| format!("creating recording directory {:?}", out_dir))?;

        let ext = if settings.recording_container.eq_ignore_ascii_case("mkv") {
            "mkv"
        } else {
            "ts"
        };
        let now = chrono::Utc::now();
        let safe_name = sanitize_filename(&format!("{}_{}", channel_name, title));
        let filename = format!("{}_{}.{}", safe_name, now.format("%Y%m%d_%H%M%S"), ext);
        let output_path = out_dir.join(filename);

        let rec = Recording {
            id: uuid::Uuid::new_v4().to_string(),
            channel_id: channel_id.to_string(),
            channel_name: channel_name.to_string(),
            stream_url: stream_url.to_string(),
            title: title.to_string(),
            output_path: output_path.to_string_lossy().to_string(),
            start_ts: now.timestamp(),
            end_ts: None,
            scheduled_end_ts,
            status: RecordingStatus::Recording,
            file_size_bytes: 0,
            error_message: None,
        };

        let child = spawn_ffmpeg_copy(stream_url, &output_path, ext, user_agent, proxy)?;
        db.upsert_recording(&rec)?;

        self.active
            .lock()
            .unwrap()
            .insert(rec.id.clone(), ActiveRecording { rec: rec.clone(), child });

        Ok(rec)
    }

    /// Schedule a future recording timer in SQLite (with pre/post padding).
    pub fn schedule_recording(
        &self,
        db: &Database,
        settings: &AppSettings,
        channel_id: &str,
        channel_name: &str,
        stream_url: &str,
        title: &str,
        prog_start_ts: i64,
        prog_end_ts: i64,
    ) -> Result<Recording> {
        let start_ts = prog_start_ts - (settings.pre_padding_mins as i64) * 60;
        let end_ts = prog_end_ts + (settings.post_padding_mins as i64) * 60;
        let ext = if settings.recording_container.eq_ignore_ascii_case("mkv") {
            "mkv"
        } else {
            "ts"
        };
        let safe_name = sanitize_filename(&format!("{}_{}", channel_name, title));
        let output_path = PathBuf::from(&settings.recording_dir)
            .join(format!("{}_{}.{}", safe_name, start_ts, ext));

        let rec = Recording {
            id: uuid::Uuid::new_v4().to_string(),
            channel_id: channel_id.to_string(),
            channel_name: channel_name.to_string(),
            stream_url: stream_url.to_string(),
            title: title.to_string(),
            output_path: output_path.to_string_lossy().to_string(),
            start_ts,
            end_ts: None,
            scheduled_end_ts: Some(end_ts),
            status: RecordingStatus::Scheduled,
            file_size_bytes: 0,
            error_message: None,
        };
        db.upsert_recording(&rec)?;
        Ok(rec)
    }

    /// Stop an active recording gracefully so ffmpeg flushes and closes the container cleanly.
    pub fn stop_recording(&self, db: &Database, recording_id: &str) -> Result<Option<Recording>> {
        let active_opt = self.active.lock().unwrap().remove(recording_id);
        let Some(mut active) = active_opt else {
            return Ok(None);
        };

        // Send SIGINT so ffmpeg finalizes the .ts/.mkv container cleanly
        unsafe {
            libc::kill(active.child.id() as libc::pid_t, libc::SIGINT);
        }
        // Wait briefly for clean exit, then force kill if needed
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            match active.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                _ => {
                    let _ = active.child.kill();
                    let _ = active.child.wait();
                    break;
                }
            }
        }

        let size = fs::metadata(&active.rec.output_path)
            .map(|m| m.len())
            .unwrap_or(0);
        active.rec.end_ts = Some(chrono::Utc::now().timestamp());
        active.rec.file_size_bytes = size;
        active.rec.status = if size > 0 {
            RecordingStatus::Completed
        } else {
            RecordingStatus::Failed
        };
        if size == 0 {
            active.rec.error_message = Some("Recording produced an empty file".into());
        }
        db.upsert_recording(&active.rec)?;
        Ok(Some(active.rec))
    }

    /// Periodic scheduler tick: starts due `Scheduled` timers and stops expired `Recording`s.
    pub fn tick_scheduler(
        &self,
        db: &Database,
        settings: &AppSettings,
        proxy: Option<&ProxyConfig>,
    ) {
        let now = chrono::Utc::now().timestamp();

        // 1. Check active recordings for natural exit or scheduled end time
        let mut to_stop = Vec::new();
        let mut exited = Vec::new();
        {
            let mut map = self.active.lock().unwrap();
            for (id, act) in map.iter_mut() {
                if let Some(end_ts) = act.rec.scheduled_end_ts {
                    if now >= end_ts {
                        to_stop.push(id.clone());
                        continue;
                    }
                }
                if let Ok(Some(status)) = act.child.try_wait() {
                    exited.push((id.clone(), status.success()));
                } else {
                    // Refresh live file size
                    if let Ok(meta) = fs::metadata(&act.rec.output_path) {
                        act.rec.file_size_bytes = meta.len();
                        let _ = db.upsert_recording(&act.rec);
                    }
                }
            }
            for (id, ok) in exited {
                if let Some(mut act) = map.remove(&id) {
                    let size = fs::metadata(&act.rec.output_path)
                        .map(|m| m.len())
                        .unwrap_or(0);
                    act.rec.end_ts = Some(now);
                    act.rec.file_size_bytes = size;
                    act.rec.status = if ok && size > 0 {
                        RecordingStatus::Completed
                    } else if size > 0 {
                        RecordingStatus::Completed
                    } else {
                        RecordingStatus::Failed
                    };
                    let _ = db.upsert_recording(&act.rec);
                }
            }
        }
        for id in to_stop {
            let _ = self.stop_recording(db, &id);
        }

        // 2. Start any scheduled recordings whose start_ts <= now
        if let Ok(recs) = db.list_recordings() {
            for mut r in recs {
                if r.status != RecordingStatus::Scheduled {
                    continue;
                }
                if let Some(end_ts) = r.scheduled_end_ts {
                    if now >= end_ts {
                        r.status = RecordingStatus::Cancelled;
                        let _ = db.upsert_recording(&r);
                        continue;
                    }
                }
                if now >= r.start_ts {
                    if self.active_count() >= settings.max_concurrent_recordings as usize {
                        continue;
                    }
                    let path = PathBuf::from(&r.output_path);
                    if let Some(p) = path.parent() {
                        let _ = fs::create_dir_all(p);
                    }
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("ts");
                    match spawn_ffmpeg_copy(&r.stream_url, &path, ext, None, proxy) {
                        Ok(child) => {
                            r.status = RecordingStatus::Recording;
                            let _ = db.upsert_recording(&r);
                            self.active
                                .lock()
                                .unwrap()
                                .insert(r.id.clone(), ActiveRecording { rec: r, child });
                        }
                        Err(e) => {
                            r.status = RecordingStatus::Failed;
                            r.error_message = Some(e.to_string());
                            let _ = db.upsert_recording(&r);
                        }
                    }
                }
            }
        }
    }

    pub fn stop_all(&self, db: &Database) {
        let ids: Vec<String> = self
            .active
            .lock()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        for id in ids {
            let _ = self.stop_recording(db, &id);
        }
    }
}

fn spawn_ffmpeg_copy(
    stream_url: &str,
    output_path: &Path,
    ext: &str,
    user_agent: Option<&str>,
    proxy: Option<&ProxyConfig>,
) -> Result<Child> {
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error");

    if stream_url.starts_with("http://") || stream_url.starts_with("https://") {
        cmd.args(["-reconnect", "1", "-reconnect_streamed", "1", "-reconnect_delay_max", "5"]);
        if let Some(ua) = user_agent.filter(|s| !s.is_empty()) {
            cmd.args(["-user_agent", ua]);
        }
        if let Some(proxy_url) = proxy.and_then(|p| p.to_url()) {
            cmd.env("http_proxy", &proxy_url);
            cmd.env("https_proxy", &proxy_url);
        }
    }

    let fmt = if ext == "mkv" { "matroska" } else { "mpegts" };
    cmd.args(["-i", stream_url, "-c", "copy", "-f", fmt])
        .arg(output_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    cmd.spawn().context("spawning ffmpeg for stream-copy recording")
}

fn sanitize_filename(input: &str) -> String {
    let s: String = input
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    s.chars().take(64).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::{create_headless_mpv, read_playback_stats};
    use std::io::Write;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Serve files from a temporary directory over a minimal local HTTP server (no internet).
    async fn spawn_local_file_server(root: PathBuf) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let root = root.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path_part = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .trim_start_matches('/');
                    let file_path = root.join(path_part);
                    if let Ok(data) = tokio::fs::read(&file_path).await {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len()
                        );
                        let _ = sock.write_all(header.as_bytes()).await;
                        let _ = sock.write_all(&data).await;
                    } else {
                        let _ = sock
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                            .await;
                    }
                });
            }
        });
        format!("http://{}", addr)
    }

    #[tokio::test]
    async fn local_hls_aes128_and_mpegts_ac3_playback_and_3s_recording() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();

        // 1. Generate local MPEG-TS with H.264 video + AC-3 audio (6 seconds)
        let ts_path = root.join("test_ac3.ts");
        let st = Command::new("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=6:size=640x360:rate=25",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=6",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "ac3",
                "-f",
                "mpegts",
            ])
            .arg(&ts_path)
            .status()
            .expect("ffmpeg mpegts gen");
        assert!(st.success(), "ffmpeg failed generating local MPEG-TS");

        // 2. Generate local HLS (AES-128 encrypted) stream
        let key_path = root.join("enc.key");
        let mut kf = fs::File::create(&key_path).unwrap();
        kf.write_all(&[0x42u8; 16]).unwrap();

        let base_url = spawn_local_file_server(root.clone()).await;

        let keyinfo_path = root.join("enc.keyinfo");
        fs::write(
            &keyinfo_path,
            format!("{}/enc.key\n{}\n0123456789abcdef0123456789abcdef\n", base_url, key_path.display()),
        )
        .unwrap();

        let hls_m3u8 = root.join("index.m3u8");
        let st2 = Command::new("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
            ])
            .arg(&ts_path)
            .args([
                "-c",
                "copy",
                "-hls_time",
                "2",
                "-hls_list_size",
                "0",
                "-hls_key_info_file",
            ])
            .arg(&keyinfo_path)
            .arg(&hls_m3u8)
            .status()
            .expect("ffmpeg hls aes128 gen");
        assert!(st2.success(), "ffmpeg failed generating local AES-128 HLS");

        // 3. Play local MPEG-TS (AC-3) in libmpv & assert time-pos advances + ac3 codec reported
        let mpv = create_headless_mpv().unwrap();
        let ts_url = format!("{}/test_ac3.ts", base_url);
        mpv.command(&["loadfile", &ts_url, "replace"]).unwrap();

        let mut ts_pos = 0.0;
        let mut saw_ac3 = false;
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let stats = read_playback_stats(&mpv);
            ts_pos = stats.time_pos;
            if stats.audio_codec.as_deref() == Some("ac3") {
                saw_ac3 = true;
            }
            if ts_pos > 0.3 && saw_ac3 {
                break;
            }
        }
        assert!(ts_pos > 0.2, "Expected MPEG-TS time-pos to advance, got {}", ts_pos);
        assert!(saw_ac3, "Expected AC-3 audio codec to be reported by libmpv");

        // 4. Play local AES-128 HLS in libmpv & assert time-pos advances
        let hls_url = format!("{}/index.m3u8", base_url);
        mpv.command(&["loadfile", &hls_url, "replace"]).unwrap();
        let mut hls_pos = 0.0;
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            hls_pos = mpv.get_property_f64("time-pos").unwrap_or(0.0);
            if hls_pos > 0.3 {
                break;
            }
        }
        assert!(hls_pos > 0.2, "Expected AES-128 HLS time-pos to advance, got {}", hls_pos);

        // 5. Run a 3-second recording test via RecorderManager (ffmpeg -c copy)
        let db = Database::open_in_memory().unwrap();
        let rec_dir = root.join("recordings");
        let mut settings = AppSettings::default();
        settings.recording_dir = rec_dir.to_string_lossy().to_string();

        let recorder = RecorderManager::new();
        let rec = recorder
            .start_recording(
                &db,
                &settings,
                "ch_test",
                "Test AC3",
                &ts_url,
                "3s Integration Test",
                None,
                None,
                None,
            )
            .expect("start recording");

        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        let finished = recorder.stop_recording(&db, &rec.id).unwrap().unwrap();
        assert_eq!(finished.status, RecordingStatus::Completed);
        assert!(finished.file_size_bytes > 10_000, "Recording file too small: {}", finished.file_size_bytes);

        // Verify output is playable via ffprobe
        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "stream=codec_name", "-of", "default=noprint_wrappers=1"])
            .arg(&finished.output_path)
            .output()
            .expect("ffprobe");
        assert!(probe.status.success());
        let probe_out = String::from_utf8_lossy(&probe.stdout);
        assert!(probe_out.contains("h264"), "Expected h264 in recorded file: {}", probe_out);
        assert!(probe_out.contains("ac3"), "Expected ac3 in recorded file: {}", probe_out);
    }
}
