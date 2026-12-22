use couch_core::models::{AppSettings, Channel, ProxyConfig};
use couch_core::mpv_ffi::{gl_get_proc_address, MpvGlContext, MpvHandle, MPV_RENDER_UPDATE_FRAME};
use couch_core::player::{apply_channel_vlc_opts, apply_settings_to_mpv, read_playback_stats, PlaybackStats};
use gtk4::glib;
use gtk4::prelude::*;
use std::cell::RefCell;
use std::os::raw::{c_int, c_void};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const GL_FRAMEBUFFER_BINDING: u32 = 0x8CA6;

struct MpvWidgetState {
    mpv: MpvHandle,
    render_ctx: Option<MpvGlContext>,
    pending_uri: Option<String>,
    frame_dirty: Arc<AtomicBool>,
}

/// Embedded `libmpv` video surface backed by `gtk4::GLArea` (Wayland-first, X11 fallback).
#[derive(Clone)]
pub struct MpvGlWidget {
    gl_area: gtk4::GLArea,
    state: Rc<RefCell<MpvWidgetState>>,
}

impl MpvGlWidget {
    pub fn new(hwdec: &str) -> anyhow::Result<Self> {
        let mpv = MpvHandle::create()?;
        mpv.set_option_string("vo", "libmpv")?;
        mpv.set_option_string("hwdec", hwdec)?;
        mpv.set_option_string("keep-open", "yes")?;
        mpv.set_option_string("idle", "yes")?;
        mpv.set_option_string("terminal", "no")?;
        mpv.set_option_string("osc", "no")?;
        mpv.set_option_string("osd-level", "0")?;
        mpv.set_option_string("volume-max", "200")?;
        mpv.set_option_string("audio-normalize-downmix", "no")?;
        mpv.initialize()?;

        let gl_area = gtk4::GLArea::new();
        gl_area.set_hexpand(true);
        gl_area.set_vexpand(true);
        gl_area.set_auto_render(false);
        gl_area.set_has_depth_buffer(false);
        gl_area.set_has_stencil_buffer(false);

        let frame_dirty = Arc::new(AtomicBool::new(false));
        let state = Rc::new(RefCell::new(MpvWidgetState {
            mpv,
            render_ctx: None,
            pending_uri: None,
            frame_dirty: frame_dirty.clone(),
        }));

        // Realize: create mpv_render_context when GL context is current
        {
            let state = state.clone();
            gl_area.connect_realize(move |area| {
                area.make_current();
                if let Some(err) = area.error() {
                    tracing::error!("GLArea error during realize: {}", err);
                    return;
                }
                let mut st = state.borrow_mut();
                match MpvGlContext::new(&st.mpv, gl_get_proc_address) {
                    Ok(ctx) => {
                        let flag_ptr = Arc::into_raw(st.frame_dirty.clone()) as *mut c_void;
                        ctx.set_update_callback(mpv_update_cb, flag_ptr);
                        st.render_ctx = Some(ctx);
                        if let Some(uri) = st.pending_uri.take() {
                            let _ = st.mpv.command(&["loadfile", &uri, "replace"]);
                        }
                    }
                    Err(e) => {
                        tracing::error!("Failed to initialize mpv OpenGL render context: {}", e);
                    }
                }
            });
        }

        // Unrealize: destroy mpv_render_context while GL context is still current
        {
            let state = state.clone();
            gl_area.connect_unrealize(move |area| {
                area.make_current();
                let mut st = state.borrow_mut();
                if let Some(ctx) = st.render_ctx.take() {
                    ctx.clear_update_callback();
                    drop(ctx);
                }
            });
        }

        // Render: query current FBO and ask mpv to draw into it
        {
            let state = state.clone();
            gl_area.connect_render(move |area, _gl_ctx| {
                let st = state.borrow();
                if let Some(ref ctx) = st.render_ctx {
                    let scale = area.scale_factor();
                    let w = area.width() * scale;
                    let h = area.height() * scale;
                    if w > 0 && h > 0 {
                        let fbo = query_bound_fbo();
                        if let Err(e) = ctx.render_fbo(fbo, w, h) {
                            tracing::warn!("mpv render_fbo failed: {}", e);
                        }
                    }
                }
                glib::Propagation::Stop
            });
        }

        // Poll atomic dirty flag on the GTK main loop at ~60Hz to queue GLArea redraws safely
        {
            let gl_weak = gl_area.downgrade();
            let state_weak = Rc::downgrade(&state);
            glib::timeout_add_local(std::time::Duration::from_millis(16), move || {
                let (Some(area), Some(st_rc)) = (gl_weak.upgrade(), state_weak.upgrade()) else {
                    return glib::ControlFlow::Break;
                };
                let st = st_rc.borrow();
                if st.frame_dirty.swap(false, Ordering::AcqRel) {
                    if let Some(ref ctx) = st.render_ctx {
                        let flags = ctx.update();
                        if (flags & MPV_RENDER_UPDATE_FRAME) != 0 {
                            area.queue_render();
                        }
                    }
                }
                glib::ControlFlow::Continue
            });
        }

        Ok(Self { gl_area, state })
    }

    pub fn widget(&self) -> &gtk4::GLArea {
        &self.gl_area
    }

    pub fn load_uri(&self, uri: &str) -> anyhow::Result<()> {
        let mut st = self.state.borrow_mut();
        if st.render_ctx.is_some() {
            st.mpv.command(&["loadfile", uri, "replace"])?;
        } else {
            st.pending_uri = Some(uri.to_string());
        }
        Ok(())
    }

    pub fn load_test_pattern(&self) -> anyhow::Result<()> {
        self.load_uri("av://lavfi:smptebars=size=1280x720:rate=30")
    }

    pub fn stop(&self) {
        let st = self.state.borrow();
        let _ = st.mpv.command(&["stop"]);
    }

    pub fn set_volume(&self, vol: f64) {
        let st = self.state.borrow();
        let _ = st.mpv.set_property_f64("volume", vol.clamp(0.0, 200.0));
    }

    pub fn set_muted(&self, muted: bool) {
        let st = self.state.borrow();
        let _ = st.mpv.set_property_bool("mute", muted);
    }

    pub fn toggle_pause(&self) -> bool {
        let st = self.state.borrow();
        let paused = st.mpv.get_property_bool("pause").unwrap_or(false);
        let _ = st.mpv.set_property_bool("pause", !paused);
        !paused
    }

    #[allow(dead_code)]
    pub fn set_option_or_prop(&self, key: &str, value: &str) {
        let st = self.state.borrow();
        let _ = st.mpv.set_property_string(key, value);
    }

    pub fn get_property_string(&self, key: &str) -> Option<String> {
        let st = self.state.borrow();
        st.mpv.get_property_string(key)
    }

    #[allow(dead_code)]
    pub fn get_property_f64(&self, key: &str) -> Option<f64> {
        let st = self.state.borrow();
        st.mpv.get_property_f64(key)
    }

    pub fn load_channel(
        &self,
        ch: &Channel,
        settings: &AppSettings,
        default_ua: Option<&str>,
        proxy: Option<&ProxyConfig>,
    ) -> anyhow::Result<()> {
        let mut st = self.state.borrow_mut();
        st.mpv.drain_events();
        apply_settings_to_mpv(&st.mpv, settings, proxy);
        apply_channel_vlc_opts(&st.mpv, ch, default_ua);
        if st.render_ctx.is_some() {
            st.mpv.command(&["loadfile", &ch.url, "replace"])?;
        } else {
            st.pending_uri = Some(ch.url.clone());
        }
        Ok(())
    }

    pub fn apply_settings(&self, settings: &AppSettings, proxy: Option<&ProxyConfig>) {
        let st = self.state.borrow();
        apply_settings_to_mpv(&st.mpv, settings, proxy);
    }

    /// Stop active playback, clear mpv's playlist/cache, and re-apply current proxy/playback settings
    /// so no stale routing or demuxer state remains.
    pub fn reset_network_state(&self, settings: &AppSettings, proxy: Option<&ProxyConfig>) {
        let mut st = self.state.borrow_mut();
        st.pending_uri = None;
        let _ = st.mpv.command(&["stop"]);
        let _ = st.mpv.command(&["playlist-clear"]);
        st.mpv.drain_events();
        let _ = st.mpv.set_property_string("http-proxy", "");
        apply_settings_to_mpv(&st.mpv, settings, proxy);
    }

    /// Cycle only between available audio tracks (never cycling to `aid=no` which mutes audio).
    /// Returns a short display label for the OSD button (e.g. `Audio: eng (1/2)`).
    pub fn cycle_audio_track(&self) -> String {
        let st = self.state.borrow();
        let tracks_json = st.mpv.get_property_string("track-list").unwrap_or_default();
        let tracks: Vec<serde_json::Value> =
            serde_json::from_str(&tracks_json).unwrap_or_default();
        let audio_tracks: Vec<(i64, String)> = tracks
            .iter()
            .filter(|t| t.get("type").and_then(|v| v.as_str()) == Some("audio"))
            .filter_map(|t| {
                let id = t.get("id").and_then(|v| v.as_i64())?;
                let lang = t
                    .get("lang")
                    .and_then(|v| v.as_str())
                    .or_else(|| t.get("title").and_then(|v| v.as_str()))
                    .unwrap_or("trk");
                Some((id, lang.to_string()))
            })
            .collect();

        if audio_tracks.is_empty() {
            return "Audio: —".to_string();
        }

        let current_aid = st
            .mpv
            .get_property_string("aid")
            .and_then(|s| s.parse::<i64>().ok());

        let next_idx = match current_aid
            .and_then(|cur| audio_tracks.iter().position(|(id, _)| *id == cur))
        {
            Some(idx) => (idx + 1) % audio_tracks.len(),
            None => 0,
        };

        let (next_id, ref label) = audio_tracks[next_idx];
        let _ = st.mpv.set_property_string("aid", &next_id.to_string());
        format!("Audio: {} ({}/{})", label, next_idx + 1, audio_tracks.len())
    }

    pub fn cycle_sub_track(&self) {
        let st = self.state.borrow();
        let _ = st.mpv.command(&["cycle", "sub"]);
    }

    pub fn stats(&self) -> PlaybackStats {
        let st = self.state.borrow();
        read_playback_stats(&st.mpv)
    }

    pub fn set_verbose_logging(&self, verbose: bool) {
        let st = self.state.borrow();
        let level = if verbose { "v" } else { "error" };
        let _ = st.mpv.request_log_messages(level);
    }

    /// Record the currently playing stream directly from libmpv's existing single connection
    /// (avoids opening a 2nd connection that kicks single-connection IPTV subscriptions).
    pub fn start_stream_record(&self, output_path: &str) -> anyhow::Result<()> {
        let st = self.state.borrow();
        st.mpv.set_property_string("stream-record", output_path)
    }

    pub fn stop_stream_record(&self) {
        let st = self.state.borrow();
        let _ = st.mpv.set_property_string("stream-record", "");
    }

    pub fn poll_unexpected_end_with_logs<F: FnMut(&str)>(&self, on_log: F) -> Option<String> {
        let st = self.state.borrow();
        st.mpv.poll_unexpected_end_with_logs(on_log)
    }
}

unsafe extern "C" fn mpv_update_cb(ctx: *mut c_void) {
    if !ctx.is_null() {
        let flag = &*(ctx as *const AtomicBool);
        flag.store(true, Ordering::Release);
    }
}

fn query_bound_fbo() -> i32 {
    unsafe {
        let sym = gl_get_proc_address(std::ptr::null_mut(), c"glGetIntegerv".as_ptr());
        if sym.is_null() {
            return 0;
        }
        type GlGetIntegerv = unsafe extern "C" fn(u32, *mut c_int);
        let f: GlGetIntegerv = std::mem::transmute(sym);
        let mut fbo: c_int = 0;
        f(GL_FRAMEBUFFER_BINDING, &mut fbo);
        fbo
    }
}
