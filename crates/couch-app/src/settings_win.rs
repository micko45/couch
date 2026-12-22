//! Comprehensive Settings Window (R8) using `adw::PreferencesWindow`:
//! 1. Sources (M3U URL, Local M3U File, Xtream Codes, UA/Referer presets, Refresh Now)
//! 2. Playback & Video (hwdec, aspect ratio, deinterlace, cache, auto-reconnect)
//! 3. Audio & Subtitles (PipeWire device, HDMI bitstream passthrough, languages, font size)
//! 4. Recording / DVR (directory, container, pre/post padding, max concurrent, disk warning)
//! 5. EPG (refresh schedule, retention, manual URLs, global tvg-shift, Force EPG Reload)
//! 6. Interface & Couch Mode (Theme, resume last channel, OSD/cursor hide timeouts)
//! 7. Diagnostics (live scrubbed logs, active stats, database vacuum/reset)

use crate::mpv_widget::MpvGlWidget;
use crate::state::AppContext;
use couch_core::epg::parse_xmltv_bytes;
use couch_core::m3u::{filter_and_prioritize_channels, parse_m3u};
use couch_core::models::{Source, SourceKind};
use couch_core::network::{
    build_http_client, fetch_text_with_progress, test_http_proxy, USER_AGENT_PRESETS,
};
use couch_core::xtream::XtreamCredentials;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use std::rc::Rc;

pub fn open_settings_window(
    parent: &adw::ApplicationWindow,
    ctx: AppContext,
    mpv: MpvGlWidget,
    on_data_changed: Rc<dyn Fn()>,
) {
    let win = adw::PreferencesWindow::builder()
        .transient_for(parent)
        .modal(true)
        .title("Settings")
        .default_width(820)
        .default_height(640)
        .search_enabled(true)
        .build();

    win.add(&build_sources_page(&win, &ctx, on_data_changed.clone()));
    win.add(&build_proxy_page(&win, &ctx, &mpv));
    win.add(&build_playback_page(&ctx, &mpv));
    win.add(&build_audio_page(&ctx, &mpv));
    win.add(&build_dvr_page(&ctx));
    win.add(&build_epg_page(&win, &ctx, on_data_changed.clone()));
    win.add(&build_interface_page(&ctx));
    win.add(&build_diagnostics_page(&win, &ctx, &mpv, on_data_changed));

    win.present();
}

// ---- 1. Sources ----

fn build_sources_page(
    win: &adw::PreferencesWindow,
    ctx: &AppContext,
    on_data_changed: Rc<dyn Fn()>,
) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("Sources")
        .icon_name("network-server-symbolic")
        .build();

    // ---- Import Filter & Category Priority ----
    let filter_group = adw::PreferencesGroup::builder()
        .title("Import Filter & Category Priority")
        .description("Ignore non-English channels during playlist import and prioritize preferred categories at the top of your library.")
        .build();

    let s = ctx.settings_snapshot();
    let en_only_row = adw::SwitchRow::builder()
        .title("English Channels Only")
        .subtitle("Automatically skip non-English categories and channels (e.g. FR, DE, ES, AR, RU, CJK)")
        .active(s.import_english_only)
        .build();
    {
        let ctx = ctx.clone();
        en_only_row.connect_active_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.import_english_only = r.is_active();
            ctx.update_settings(st);
        });
    }

    let prio_row = adw::EntryRow::builder()
        .title("Priority Categories (comma-separated, e.g. UK, US, News, Sports)")
        .text(&s.priority_categories)
        .build();
    {
        let ctx = ctx.clone();
        prio_row.connect_changed(move |r| {
            let mut st = ctx.settings_snapshot();
            st.priority_categories = r.text().to_string();
            ctx.update_settings(st);
        });
    }

    let apply_filter_row = adw::ActionRow::builder()
        .title("Apply Filter & Priority to Existing Library")
        .subtitle("Immediately remove non-English channels and reorder categories without re-downloading")
        .build();
    let apply_filter_btn = gtk4::Button::with_label("Apply Now");
    apply_filter_btn.set_valign(gtk4::Align::Center);
    {
        let ctx = ctx.clone();
        let win = win.clone();
        let on_data_changed = on_data_changed.clone();
        apply_filter_btn.connect_clicked(move |_| {
            let st = ctx.settings_snapshot();
            match ctx
                .db
                .apply_import_filter(st.import_english_only, &st.priority_categories)
            {
                Ok((kept, removed)) => {
                    let msg = format!(
                        "Filter applied: {} channels kept, {} non-English removed",
                        kept, removed
                    );
                    ctx.log_info(&msg);
                    win.add_toast(adw::Toast::new(&msg));
                    on_data_changed();
                }
                Err(e) => {
                    win.add_toast(adw::Toast::new(&format!("Filter failed: {}", e)));
                }
            }
        });
    }
    apply_filter_row.add_suffix(&apply_filter_btn);

    filter_group.add(&en_only_row);
    filter_group.add(&prio_row);
    filter_group.add(&apply_filter_row);
    page.add(&filter_group);

    let add_group = adw::PreferencesGroup::builder()
        .title("Add Playlist or Xtream Source")
        .description("Supports M3U/M3U8 URLs, local .m3u files, and Xtream Codes logins.")
        .build();

    let name_row = adw::EntryRow::builder().title("Source Name").build();
    let kind_row = adw::ComboRow::builder()
        .title("Source Type")
        .model(&gtk4::StringList::new(&[
            "M3U / M3U8 URL",
            "Local .m3u File",
            "Xtream Codes",
        ]))
        .build();
    let url_row = adw::EntryRow::builder()
        .title("URL or File Path")
        .build();
    let user_row = adw::EntryRow::builder()
        .title("Username (Optional / Xtream)")
        .build();
    let pass_row = adw::PasswordEntryRow::builder()
        .title("Password (Masked — Stored in Keyring)")
        .build();

    let ua_labels: Vec<&str> = USER_AGENT_PRESETS.iter().map(|(l, _)| *l).collect();
    let ua_row = adw::ComboRow::builder()
        .title("User-Agent Preset")
        .model(&gtk4::StringList::new(&ua_labels))
        .build();
    let ref_row = adw::EntryRow::builder()
        .title("Custom Referer (Optional)")
        .build();

    let add_btn_row = adw::ActionRow::builder().title("Save & Refresh Source").build();
    let add_btn = gtk4::Button::with_label("Add & Refresh");
    add_btn.add_css_class("suggested-action");
    add_btn.set_valign(gtk4::Align::Center);
    add_btn_row.add_suffix(&add_btn);

    add_group.add(&name_row);
    add_group.add(&kind_row);
    add_group.add(&url_row);
    add_group.add(&user_row);
    add_group.add(&pass_row);
    add_group.add(&ua_row);
    add_group.add(&ref_row);
    add_group.add(&add_btn_row);
    page.add(&add_group);

    let list_group = adw::PreferencesGroup::builder()
        .title("Configured Sources")
        .build();

    // Live download / parse / save progress banner inside Sources page
    let progress_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    progress_box.set_margin_bottom(10);
    let progress_top = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let progress_spinner = gtk4::Spinner::new();
    let progress_label = gtk4::Label::builder()
        .label("")
        .xalign(0.0)
        .hexpand(true)
        .wrap(true)
        .build();
    progress_top.append(&progress_spinner);
    progress_top.append(&progress_label);
    let progress_bar = gtk4::ProgressBar::new();
    progress_box.append(&progress_top);
    progress_box.append(&progress_bar);
    progress_box.set_visible(false);
    list_group.add(&progress_box);

    // Poll shared SyncStatus at 150ms while Settings window is open
    {
        let ctx_p = ctx.clone();
        let pb_weak = progress_box.downgrade();
        let sp_weak = progress_spinner.downgrade();
        let lbl_weak = progress_label.downgrade();
        let bar_weak = progress_bar.downgrade();
        let add_btn_weak = add_btn.downgrade();
        glib::timeout_add_local(std::time::Duration::from_millis(150), move || {
            let (Some(pbox), Some(spin), Some(lbl), Some(bar)) = (
                pb_weak.upgrade(),
                sp_weak.upgrade(),
                lbl_weak.upgrade(),
                bar_weak.upgrade(),
            ) else {
                return glib::ControlFlow::Break;
            };
            let st = ctx_p.sync_status_snapshot();
            if let Some(btn) = add_btn_weak.upgrade() {
                btn.set_sensitive(!st.active);
            }
            if st.active {
                pbox.set_visible(true);
                spin.set_spinning(true);
                lbl.set_text(&st.message);
                match st.fraction {
                    Some(f) => bar.set_fraction(f.clamp(0.0, 1.0)),
                    None => bar.pulse(),
                }
            } else if !st.message.is_empty() {
                pbox.set_visible(true);
                spin.set_spinning(false);
                lbl.set_text(&st.message);
                bar.set_fraction(st.fraction.unwrap_or(1.0));
            } else {
                pbox.set_visible(false);
                spin.set_spinning(false);
            }
            glib::ControlFlow::Continue
        });
    }

    let sources_box = gtk4::ListBox::new();
    sources_box.add_css_class("boxed-list");
    sources_box.set_selection_mode(gtk4::SelectionMode::None);
    list_group.add(&sources_box);
    page.add(&list_group);

    let populate_sources: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let sources_box = sources_box.clone();
        let on_data_changed = on_data_changed.clone();
        let win = win.clone();
        Rc::new(move || {
            while let Some(c) = sources_box.first_child() {
                sources_box.remove(&c);
            }
            for src in ctx.db.list_sources().unwrap_or_default() {
                let row = adw::ActionRow::builder()
                    .title(&src.name)
                    .subtitle(&couch_core::logging::scrub_secrets(&src.url_or_path))
                    .build();

                let refresh_btn = gtk4::Button::builder()
                    .icon_name("view-refresh-symbolic")
                    .valign(gtk4::Align::Center)
                    .tooltip_text("Refresh Now")
                    .build();
                {
                    let ctx = ctx.clone();
                    let src_clone = src.clone();
                    let on_data_changed = on_data_changed.clone();
                    let win = win.clone();
                    refresh_btn.connect_clicked(move |_| {
                        trigger_source_refresh(ctx.clone(), src_clone.clone(), on_data_changed.clone(), Some(win.clone()));
                    });
                }

                let del_btn = gtk4::Button::builder()
                    .icon_name("user-trash-symbolic")
                    .valign(gtk4::Align::Center)
                    .tooltip_text("Remove Source")
                    .build();
                {
                    let ctx = ctx.clone();
                    let sid = src.id.clone();
                    let secret_key = src.secret_key.clone();
                    let on_data_changed = on_data_changed.clone();
                    let sources_box_c = sources_box.clone();
                    let row_c = row.clone();
                    let win_c = win.clone();
                    del_btn.connect_clicked(move |_| {
                        let _ = ctx.db.delete_source(&sid);
                        if let Some(ref k) = secret_key {
                            let secrets = ctx.secrets.clone();
                            let k_owned = k.clone();
                            ctx.runtime.spawn(async move {
                                let _ = secrets.delete_secret(&k_owned).await;
                            });
                        }
                        sources_box_c.remove(&row_c);
                        win_c.add_toast(adw::Toast::new("Source removed"));
                        on_data_changed();
                    });
                }

                let en_sw = gtk4::Switch::builder()
                    .active(src.enabled)
                    .valign(gtk4::Align::Center)
                    .build();
                {
                    let ctx = ctx.clone();
                    let src_clone = src.clone();
                    let on_data_changed = on_data_changed.clone();
                    en_sw.connect_state_set(move |_, active| {
                        let mut updated = src_clone.clone();
                        updated.enabled = active;
                        let _ = ctx.db.upsert_source(&updated);
                        on_data_changed();
                        glib::Propagation::Proceed
                    });
                }

                row.add_suffix(&refresh_btn);
                row.add_suffix(&del_btn);
                row.add_suffix(&en_sw);
                sources_box.append(&row);
            }
        })
    };

    populate_sources();

    {
        let ctx = ctx.clone();
        let populate_sources = populate_sources.clone();
        let on_data_changed = on_data_changed.clone();
        let win = win.clone();
        add_btn.connect_clicked(move |_| {
            let name = name_row.text().trim().to_string();
            let url = url_row.text().trim().to_string();
            if name.is_empty() || url.is_empty() {
                return;
            }
            let kind = match kind_row.selected() {
                1 => SourceKind::M3uFile,
                2 => SourceKind::Xtream,
                _ => SourceKind::M3uUrl,
            };
            let ua_idx = ua_row.selected() as usize;
            let ua = USER_AGENT_PRESETS
                .get(ua_idx)
                .map(|(_, v)| v.to_string());
            let referer = {
                let r = ref_row.text().trim().to_string();
                if r.is_empty() { None } else { Some(r) }
            };
            let username = {
                let u = user_row.text().trim().to_string();
                if u.is_empty() { None } else { Some(u) }
            };
            let password = pass_row.text().to_string();
            let id = format!("src_{}", uuid::Uuid::new_v4().simple());
            let secret_key = if !password.is_empty() {
                let key = format!("source_{}", id);
                let secrets = ctx.secrets.clone();
                let k = key.clone();
                let p = password.clone();
                ctx.runtime.spawn(async move {
                    let _ = secrets.set_secret(&k, &p).await;
                });
                Some(key)
            } else {
                None
            };

            let src = Source {
                id,
                name,
                kind,
                url_or_path: url,
                username,
                secret_key,
                enabled: true,
                user_agent: ua,
                referer,
                refresh_interval_mins: 360,
                epg_url: None,
                last_refreshed_at: None,
            };
            let _ = ctx.db.upsert_source(&src);
            name_row.set_text("");
            url_row.set_text("");
            user_row.set_text("");
            pass_row.set_text("");
            populate_sources();
            trigger_source_refresh(ctx.clone(), src, on_data_changed.clone(), Some(win.clone()));
        });
    }

    page
}

pub fn trigger_source_refresh(
    ctx: AppContext,
    src: Source,
    on_done: Rc<dyn Fn()>,
    toast_win: Option<adw::PreferencesWindow>,
) {
    let (tx, rx) = std::sync::mpsc::channel::<Result<usize, String>>();
    let src_name = src.name.clone();
    let ctx_bg = ctx.clone();
    ctx.set_sync_progress(format!("Starting refresh for '{}'...", src_name), None);
    ctx.runtime.spawn(async move {
        let password = if let Some(ref k) = src.secret_key {
            ctx_bg.secrets.get_secret(k).await.ok().flatten()
        } else {
            None
        };

        let proxy = ctx_bg.proxy_config();
        let st = ctx_bg.settings_snapshot();
        let en_only = st.import_english_only;
        let prio_csv = st.priority_categories.clone();
        let result: Result<usize, String> = match src.kind {
            SourceKind::M3uFile => {
                ctx_bg.set_sync_progress(format!("Reading local file '{}'...", src.name), None);
                match std::fs::read_to_string(&src.url_or_path) {
                    Ok(text) => {
                        ctx_bg.set_sync_progress(format!("Parsing & filtering '{}'...", src.name), Some(0.6));
                        let parsed = parse_m3u(&text, &src.id);
                        let total_raw = parsed.channels.len();
                        let channels = filter_and_prioritize_channels(parsed.channels, en_only, &prio_csv);
                        let n = channels.len();
                        ctx_bg.set_sync_progress(
                            format!("Saving {} of {} channels from '{}'...", n, total_raw, src.name),
                            Some(0.85),
                        );
                        let _ = ctx_bg.db.replace_source_channels_with_priority(&src.id, &channels, &prio_csv);
                        Ok(n)
                    }
                    Err(e) => Err(format!("Failed reading local M3U file: {}", e)),
                }
            }
            SourceKind::M3uUrl => {
                let ctx_prog = ctx_bg.clone();
                let name_prog = src.name.clone();
                match fetch_text_with_progress(
                    &src.url_or_path,
                    src.username.as_deref(),
                    password.as_deref(),
                    src.user_agent.as_deref(),
                    src.referer.as_deref(),
                    Some(&proxy),
                    move |dl, total| {
                        let mb = (dl as f64) / (1024.0 * 1024.0);
                        match total {
                            Some(t) if t > 0 => {
                                let t_mb = (t as f64) / (1024.0 * 1024.0);
                                let frac = (dl as f64 / t as f64) * 0.7;
                                ctx_prog.set_sync_progress(
                                    format!("Downloading '{}'... {:.1} / {:.1} MB", name_prog, mb, t_mb),
                                    Some(frac),
                                );
                            }
                            _ => {
                                ctx_prog.set_sync_progress(
                                    format!("Downloading '{}'... {:.1} MB", name_prog, mb),
                                    None,
                                );
                            }
                        }
                    },
                )
                .await
                {
                    Ok(text) => {
                        ctx_bg.set_sync_progress(format!("Parsing & filtering '{}'...", src.name), Some(0.75));
                        let parsed = parse_m3u(&text, &src.id);
                        let total_raw = parsed.channels.len();
                        let channels = filter_and_prioritize_channels(parsed.channels, en_only, &prio_csv);
                        let n = channels.len();
                        ctx_bg.set_sync_progress(
                            format!("Saving {} of {} channels from '{}'...", n, total_raw, src.name),
                            Some(0.9),
                        );
                        let _ = ctx_bg.db.replace_source_channels_with_priority(&src.id, &channels, &prio_csv);
                        if let Some(epg) = parsed.epg_urls.first() {
                            let mut s2 = src.clone();
                            s2.epg_url = Some(epg.clone());
                            let _ = ctx_bg.db.upsert_source(&s2);
                        }
                        Ok(n)
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
            SourceKind::Xtream => {
                ctx_bg.set_sync_progress(
                    format!("Syncing Xtream catalog '{}' (Live, Movies, Series)...", src.name),
                    None,
                );
                let creds = XtreamCredentials {
                    base_url: src.url_or_path.clone(),
                    username: src.username.clone().unwrap_or_default(),
                    password: password.unwrap_or_default(),
                    user_agent: src.user_agent.clone(),
                    referer: src.referer.clone(),
                };
                match creds.sync_all(&src.id, Some(&proxy)).await {
                    Ok(res) => {
                        let total_raw = res.channels.len();
                        let channels = filter_and_prioritize_channels(res.channels, en_only, &prio_csv);
                        let n = channels.len();
                        ctx_bg.set_sync_progress(
                            format!("Saving {} of {} Xtream items from '{}'...", n, total_raw, src.name),
                            Some(0.9),
                        );
                        let _ = ctx_bg.db.replace_source_channels_with_priority(&src.id, &channels, &prio_csv);
                        let mut s2 = src.clone();
                        s2.epg_url = Some(res.xmltv_url);
                        let _ = ctx_bg.db.upsert_source(&s2);
                        Ok(n)
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
        };
        let _ = tx.send(result);
    });

    glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
        match rx.try_recv() {
            Ok(Ok(count)) => {
                let msg = format!("Completed '{}': {} channels loaded", src_name, count);
                ctx.finish_sync(&msg);
                ctx.log_info(&msg);
                if let Some(ref w) = toast_win {
                    w.add_toast(adw::Toast::new(&msg));
                }
                on_done();
                // Automatically fetch EPG in the background if any source has an EPG URL
                let has_epg = ctx
                    .db
                    .list_sources()
                    .unwrap_or_default()
                    .iter()
                    .any(|s| s.epg_url.is_some());
                if has_epg {
                    trigger_epg_reload(ctx.clone(), on_done.clone(), toast_win.clone());
                }
                glib::ControlFlow::Break
            }
            Ok(Err(err)) => {
                let msg = format!("Failed '{}': {}", src_name, err);
                ctx.finish_sync(&msg);
                ctx.log_info(&msg);
                if let Some(ref w) = toast_win {
                    w.add_toast(adw::Toast::new(&msg));
                }
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(_) => glib::ControlFlow::Break,
        }
    });
}

// ---- 1b. HTTP Proxy (VPN) ----

fn build_proxy_page(
    win: &adw::PreferencesWindow,
    ctx: &AppContext,
    mpv: &MpvGlWidget,
) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("Proxy")
        .icon_name("network-vpn-symbolic")
        .build();

    let group = adw::PreferencesGroup::builder()
        .title("HTTP Proxy (VPN Routing)")
        .description("Route playlist fetches, EPG downloads, live playback (libmpv), and DVR recordings (ffmpeg) through an HTTP proxy.")
        .build();

    let s = ctx.settings_snapshot();
    let existing_pw = ctx.proxy_password.lock().unwrap().clone().unwrap_or_default();

    let enable_row = adw::SwitchRow::builder()
        .title("Enable HTTP Proxy")
        .active(s.proxy_enabled)
        .build();
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        enable_row.connect_active_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.proxy_enabled = r.is_active();
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    let host_row = adw::EntryRow::builder()
        .title("Proxy Host / IP (e.g. 192.0.2.10)")
        .text(&s.proxy_host)
        .build();
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        host_row.connect_changed(move |r| {
            let mut st = ctx.settings_snapshot();
            st.proxy_host = r.text().trim().to_string();
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    let port_row = adw::SpinRow::with_range(1.0, 65535.0, 1.0);
    port_row.set_title("Proxy Port");
    port_row.set_value(s.proxy_port as f64);
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        port_row.connect_value_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.proxy_port = r.value() as u16;
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    let user_row = adw::EntryRow::builder()
        .title("Proxy Username (Optional)")
        .text(&s.proxy_username)
        .build();
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        user_row.connect_changed(move |r| {
            let mut st = ctx.settings_snapshot();
            st.proxy_username = r.text().trim().to_string();
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    let pass_row = adw::PasswordEntryRow::builder()
        .title("Proxy Password (Stored in Keyring)")
        .text(&existing_pw)
        .build();
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        pass_row.connect_changed(move |r| {
            let pw = r.text().to_string();
            ctx.set_proxy_password(if pw.is_empty() { None } else { Some(pw) });
            mpv.apply_settings(&ctx.settings_snapshot(), Some(&ctx.proxy_config()));
        });
    }

    group.add(&enable_row);
    group.add(&host_row);
    group.add(&port_row);
    group.add(&user_row);
    group.add(&pass_row);
    page.add(&group);

    // Test Proxy group
    let test_group = adw::PreferencesGroup::builder()
        .title("Test Proxy Connection")
        .build();

    let test_url_row = adw::EntryRow::builder()
        .title("Test URL")
        .text("https://iptv-org.github.io/iptv/categories/comedy.m3u")
        .build();

    let result_row = adw::ActionRow::builder()
        .title("Status")
        .subtitle("Not tested yet")
        .build();
    let test_btn = gtk4::Button::with_label("Test Proxy");
    test_btn.add_css_class("suggested-action");
    test_btn.set_valign(gtk4::Align::Center);
    result_row.add_suffix(&test_btn);

    {
        let ctx = ctx.clone();
        let win = win.clone();
        let result_row_c = result_row.clone();
        let test_url_c = test_url_row.clone();
        let test_btn_c = test_btn.clone();
        test_btn.connect_clicked(move |_| {
            let proxy = ctx.proxy_config();
            let url = test_url_c.text().trim().to_string();
            if url.is_empty() {
                return;
            }
            test_btn_c.set_sensitive(false);
            result_row_c.set_subtitle("Testing proxy connection...");
            let (tx, rx) = std::sync::mpsc::channel::<Result<couch_core::network::ProxyTestResult, String>>();
            ctx.runtime.spawn(async move {
                let res = test_http_proxy(&proxy, &url).await.map_err(|e| e.to_string());
                let _ = tx.send(res);
            });

            let result_row_cb = result_row_c.clone();
            let test_btn_cb = test_btn_c.clone();
            let win_cb = win.clone();
            let ctx_cb = ctx.clone();
            glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
                match rx.try_recv() {
                    Ok(Ok(r)) => {
                        let extra = r
                            .m3u_channels
                            .map(|c| format!(" • {} M3U channels", c))
                            .unwrap_or_default();
                        let ip_info = r
                            .exit_ip
                            .as_deref()
                            .map(|ip| format!(" • Exit IP: {}", ip))
                            .unwrap_or_default();
                        let msg = format!(
                            "OK — HTTP {} in {} ms ({} bytes{}{})",
                            r.status, r.latency_ms, r.bytes, extra, ip_info
                        );
                        result_row_cb.set_subtitle(&msg);
                        ctx_cb.log_info(&format!("Proxy test succeeded: {}", msg));
                        win_cb.add_toast(adw::Toast::new(&msg));
                        test_btn_cb.set_sensitive(true);
                        glib::ControlFlow::Break
                    }
                    Ok(Err(err)) => {
                        let msg = format!("Failed: {}", err);
                        result_row_cb.set_subtitle(&msg);
                        ctx_cb.log_info(&format!("Proxy test failed: {}", err));
                        win_cb.add_toast(adw::Toast::new(&msg));
                        test_btn_cb.set_sensitive(true);
                        glib::ControlFlow::Break
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    Err(_) => {
                        test_btn_cb.set_sensitive(true);
                        glib::ControlFlow::Break
                    }
                }
            });
        });
    }

    test_group.add(&test_url_row);
    test_group.add(&result_row);
    page.add(&test_group);

    page
}

// ---- 2. Playback & Video ----

fn build_playback_page(ctx: &AppContext, mpv: &MpvGlWidget) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("Playback")
        .icon_name("video-display-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title("Video & Hardware Decoding")
        .build();

    let s = ctx.settings_snapshot();
    let qual_keys = ["1080p", "max", "720p", "480p"];
    let qual_labels = [
        "1080p (Standard)",
        "Max / 4K (Native)",
        "720p (HD)",
        "480p (SD)",
    ];
    let qual_row = adw::ComboRow::builder()
        .title("Preferred Video Quality")
        .subtitle("Caps adaptive HLS/DASH streams; single-stream channels play natively")
        .model(&gtk4::StringList::new(&qual_labels))
        .selected(
            qual_keys
                .iter()
                .position(|&x| x == s.preferred_video_quality)
                .unwrap_or(0) as u32,
        )
        .build();
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        qual_row.connect_selected_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.preferred_video_quality = qual_keys[r.selected() as usize].to_string();
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    let hwdec_opts = ["auto-safe", "vaapi", "nvdec", "no"];
    let hwdec_row = adw::ComboRow::builder()
        .title("Hardware Decode Mode")
        .model(&gtk4::StringList::new(&hwdec_opts))
        .selected(
            hwdec_opts
                .iter()
                .position(|&x| x == s.hwdec)
                .unwrap_or(0) as u32,
        )
        .build();
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        hwdec_row.connect_selected_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.hwdec = hwdec_opts[r.selected() as usize].to_string();
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    let deint_row = adw::SwitchRow::builder()
        .title("Deinterlace")
        .active(s.deinterlace)
        .build();
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        deint_row.connect_active_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.deinterlace = r.is_active();
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    let cache_row = adw::SpinRow::with_range(1.0, 60.0, 1.0);
    cache_row.set_title("Network Cache / Buffer (seconds)");
    cache_row.set_value(s.cache_secs as f64);
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        cache_row.connect_value_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.cache_secs = r.value() as u32;
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    let reconn_row = adw::SwitchRow::builder()
        .title("Auto-Reconnect on Stall/EOF")
        .subtitle("Exponential backoff (1s, 2s, 4s, up to 3 retries)")
        .active(s.auto_reconnect)
        .build();
    {
        let ctx = ctx.clone();
        reconn_row.connect_active_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.auto_reconnect = r.is_active();
            ctx.update_settings(st);
        });
    }

    group.add(&qual_row);
    group.add(&hwdec_row);
    group.add(&deint_row);
    group.add(&cache_row);
    group.add(&reconn_row);
    page.add(&group);
    page
}

// ---- 3. Audio & Subtitles ----

fn build_audio_page(ctx: &AppContext, mpv: &MpvGlWidget) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("Audio & Subs")
        .icon_name("audio-speakers-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title("PipeWire Output & Subtitles")
        .build();

    let s = ctx.settings_snapshot();

    let dev_row = adw::EntryRow::builder()
        .title("Audio Device / PipeWire Sink")
        .text(&s.audio_device)
        .build();
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        dev_row.connect_changed(move |r| {
            let mut st = ctx.settings_snapshot();
            st.audio_device = r.text().to_string();
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    let boost_row = adw::SwitchRow::builder()
        .title("Audio Boost / Loudness Normalization")
        .subtitle("Boosts quiet TV/broadcast streams (-23 LUFS) using dynaudnorm (disabled during HDMI passthrough)")
        .active(s.audio_boost)
        .build();
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        boost_row.connect_active_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.audio_boost = r.is_active();
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    let hdmi_row = adw::SwitchRow::builder()
        .title("HDMI Bitstream Passthrough (AC-3 / EAC-3 / DTS)")
        .subtitle("Falls back to stereo LPCM when unsupported")
        .active(s.hdmi_passthrough)
        .build();
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        hdmi_row.connect_active_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.hdmi_passthrough = r.is_active();
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    let alang_row = adw::EntryRow::builder()
        .title("Preferred Audio Languages (e.g. eng,en)")
        .text(&s.preferred_audio_lang)
        .build();
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        alang_row.connect_changed(move |r| {
            let mut st = ctx.settings_snapshot();
            st.preferred_audio_lang = r.text().to_string();
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    let slang_row = adw::EntryRow::builder()
        .title("Preferred Subtitle Languages")
        .text(&s.preferred_sub_lang)
        .build();
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        slang_row.connect_changed(move |r| {
            let mut st = ctx.settings_snapshot();
            st.preferred_sub_lang = r.text().to_string();
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    let sub_size_row = adw::SpinRow::with_range(16.0, 96.0, 2.0);
    sub_size_row.set_title("Subtitle Font Size");
    sub_size_row.set_value(s.sub_font_size as f64);
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        sub_size_row.connect_value_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.sub_font_size = r.value() as u32;
            ctx.update_settings(st.clone());
            mpv.apply_settings(&st, Some(&ctx.proxy_config()));
        });
    }

    group.add(&dev_row);
    group.add(&boost_row);
    group.add(&hdmi_row);
    group.add(&alang_row);
    group.add(&slang_row);
    group.add(&sub_size_row);
    page.add(&group);
    page
}

// ---- 4. Recording (DVR) ----

fn build_dvr_page(ctx: &AppContext) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("Recording")
        .icon_name("media-record-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title("DVR Stream-Copy Settings (ffmpeg -c copy)")
        .build();

    let s = ctx.settings_snapshot();

    let dir_row = adw::EntryRow::builder()
        .title("Recording Output Directory")
        .text(&s.recording_dir)
        .build();
    {
        let ctx = ctx.clone();
        dir_row.connect_changed(move |r| {
            let mut st = ctx.settings_snapshot();
            st.recording_dir = r.text().to_string();
            ctx.update_settings(st);
        });
    }

    let fmt_opts = ["ts", "mkv"];
    let fmt_row = adw::ComboRow::builder()
        .title("Container Format")
        .model(&gtk4::StringList::new(&[".ts (MPEG-TS)", ".mkv (Matroska)"]))
        .selected(if s.recording_container == "mkv" { 1 } else { 0 })
        .build();
    {
        let ctx = ctx.clone();
        fmt_row.connect_selected_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.recording_container = fmt_opts[r.selected() as usize].to_string();
            ctx.update_settings(st);
        });
    }

    let pre_row = adw::SpinRow::with_range(0.0, 30.0, 1.0);
    pre_row.set_title("Scheduled Pre-Padding (minutes)");
    pre_row.set_value(s.pre_padding_mins as f64);
    {
        let ctx = ctx.clone();
        pre_row.connect_value_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.pre_padding_mins = r.value() as u32;
            ctx.update_settings(st);
        });
    }

    let post_row = adw::SpinRow::with_range(0.0, 60.0, 1.0);
    post_row.set_title("Scheduled Post-Padding (minutes)");
    post_row.set_value(s.post_padding_mins as f64);
    {
        let ctx = ctx.clone();
        post_row.connect_value_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.post_padding_mins = r.value() as u32;
            ctx.update_settings(st);
        });
    }

    let max_row = adw::SpinRow::with_range(1.0, 8.0, 1.0);
    max_row.set_title("Max Concurrent Recordings");
    max_row.set_value(s.max_concurrent_recordings as f64);
    {
        let ctx = ctx.clone();
        max_row.connect_value_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.max_concurrent_recordings = r.value() as u32;
            ctx.update_settings(st);
        });
    }

    group.add(&dir_row);
    group.add(&fmt_row);
    group.add(&pre_row);
    group.add(&post_row);
    group.add(&max_row);
    page.add(&group);
    page
}

// ---- 5. EPG ----

fn build_epg_page(
    win: &adw::PreferencesWindow,
    ctx: &AppContext,
    on_data_changed: Rc<dyn Fn()>,
) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("EPG")
        .icon_name("x-office-calendar-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title("Electronic Program Guide (XMLTV)")
        .build();

    let s = ctx.settings_snapshot();

    let shift_row = adw::SpinRow::with_range(-12.0, 12.0, 0.5);
    shift_row.set_title("Global Time Offset (tvg-shift, hours)");
    shift_row.set_value(s.epg_global_shift_hours);
    {
        let ctx = ctx.clone();
        shift_row.connect_value_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.epg_global_shift_hours = r.value();
            ctx.update_settings(st);
        });
    }

    let url_row = adw::EntryRow::builder()
        .title("Manual XMLTV URL (.xml / .xml.gz / .xml.xz)")
        .text(s.manual_epg_urls.first().map(String::as_str).unwrap_or(""))
        .build();
    {
        let ctx = ctx.clone();
        url_row.connect_changed(move |r| {
            let mut st = ctx.settings_snapshot();
            let u = r.text().trim().to_string();
            st.manual_epg_urls = if u.is_empty() { vec![] } else { vec![u] };
            ctx.update_settings(st);
        });
    }

    let reload_row = adw::ActionRow::builder()
        .title("Force EPG Reload")
        .subtitle("Fetch & index XMLTV from configured sources and manual URLs")
        .build();
    let reload_btn = gtk4::Button::with_label("Reload EPG");
    reload_btn.add_css_class("suggested-action");
    reload_btn.set_valign(gtk4::Align::Center);
    {
        let ctx = ctx.clone();
        let on_data_changed = on_data_changed.clone();
        let win = win.clone();
        reload_btn.connect_clicked(move |_| {
            trigger_epg_reload(ctx.clone(), on_data_changed.clone(), Some(win.clone()));
        });
    }
    reload_row.add_suffix(&reload_btn);

    group.add(&shift_row);
    group.add(&url_row);
    group.add(&reload_row);
    page.add(&group);
    page
}

pub fn trigger_epg_reload(
    ctx: AppContext,
    on_done: Rc<dyn Fn()>,
    toast_win: Option<adw::PreferencesWindow>,
) {
    let (tx, rx) = std::sync::mpsc::channel::<Result<(usize, usize), String>>();
    let ctx_bg = ctx.clone();
    ctx.set_sync_progress("Starting EPG download...", None);
    ctx.runtime.spawn(async move {
        let st = ctx_bg.settings_snapshot();
        let mut urls: Vec<(String, Option<String>)> = st
            .manual_epg_urls
            .iter()
            .cloned()
            .map(|u| (u, None))
            .collect();
        for src in ctx_bg.db.list_sources().unwrap_or_default() {
            if src.enabled {
                if let Some(u) = src.epg_url {
                    if !urls.iter().any(|(existing, _)| existing == &u) {
                        urls.push((u, src.user_agent));
                    }
                }
            }
        }
        if urls.is_empty() {
            let _ = tx.send(Err("No EPG URLs configured or discovered from sources".into()));
            return;
        }

        let proxy = ctx_bg.proxy_config();
        let mut total_ch = 0usize;
        let mut total_prog = 0usize;
        let mut last_err: Option<String> = None;

        for (u, ua) in urls {
            let client = match build_http_client(ua.as_deref(), None, 180, Some(&proxy)) {
                Ok(c) => c,
                Err(e) => {
                    last_err = Some(e.to_string());
                    continue;
                }
            };
            ctx_bg.set_sync_progress("Downloading EPG guide...", None);
            match client.get(&u).send().await {
                Ok(mut resp) => {
                    if !resp.status().is_success() {
                        last_err = Some(format!("EPG HTTP {}", resp.status().as_u16()));
                        continue;
                    }
                    let total_len = resp.content_length();
                    let mut raw = Vec::new();
                    let mut dl: u64 = 0;
                    let mut chunk_err = false;
                    while let Some(res) = resp.chunk().await.transpose() {
                        match res {
                            Ok(chunk) => {
                                raw.extend_from_slice(&chunk);
                                dl += chunk.len() as u64;
                                let mb = (dl as f64) / (1024.0 * 1024.0);
                                let frac = total_len.filter(|&t| t > 0).map(|t| (dl as f64 / t as f64) * 0.7);
                                ctx_bg.set_sync_progress(format!("Downloading EPG... {:.1} MB", mb), frac);
                            }
                            Err(e) => {
                                last_err = Some(couch_core::logging::scrub_secrets(&e.to_string()));
                                chunk_err = true;
                                break;
                            }
                        }
                    }
                    if chunk_err || raw.is_empty() {
                        continue;
                    }
                    ctx_bg.set_sync_progress(
                        format!("Parsing EPG ({:.1} MB)...", (raw.len() as f64) / (1024.0 * 1024.0)),
                        Some(0.75),
                    );
                    match parse_xmltv_bytes(&raw, &u, st.epg_global_shift_hours) {
                        Ok(parsed) => {
                            let c_n = parsed.channels.len();
                            let p_n = parsed.programs.len();
                            ctx_bg.set_sync_progress(
                                format!("Indexing {} EPG programs...", p_n),
                                Some(0.9),
                            );
                            if let Err(e) = ctx_bg.db.replace_epg_data(
                                &parsed.channels,
                                &parsed.programs,
                                st.epg_retain_past_days,
                                st.epg_retain_future_days,
                            ) {
                                last_err = Some(e.to_string());
                            } else {
                                total_ch += c_n;
                                total_prog += p_n;
                            }
                        }
                        Err(e) => {
                            last_err = Some(e.to_string());
                        }
                    }
                }
                Err(e) => {
                    last_err = Some(couch_core::logging::scrub_secrets(&e.to_string()));
                }
            }
        }

        if total_prog > 0 || total_ch > 0 {
            let _ = tx.send(Ok((total_ch, total_prog)));
        } else {
            let _ = tx.send(Err(
                last_err.unwrap_or_else(|| "EPG download returned 0 programs".into())
            ));
        }
    });

    glib::timeout_add_local(std::time::Duration::from_millis(150), move || {
        match rx.try_recv() {
            Ok(Ok((ch, prog))) => {
                let msg = format!("EPG loaded: {} channels, {} programs", ch, prog);
                ctx.finish_sync(&msg);
                ctx.log_info(&msg);
                if let Some(ref w) = toast_win {
                    w.add_toast(adw::Toast::new(&msg));
                }
                on_done();
                glib::ControlFlow::Break
            }
            Ok(Err(err)) => {
                let msg = format!("EPG reload failed: {}", err);
                ctx.finish_sync(&msg);
                ctx.log_info(&msg);
                if let Some(ref w) = toast_win {
                    w.add_toast(adw::Toast::new(&msg));
                }
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(_) => glib::ControlFlow::Break,
        }
    });
}

// ---- 6. Interface & Couch Mode ----

fn build_interface_page(ctx: &AppContext) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("Interface")
        .icon_name("preferences-desktop-appearance-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title("Theme & Couch Mode")
        .build();

    let s = ctx.settings_snapshot();
    let themes = ["system", "light", "dark"];
    let theme_row = adw::ComboRow::builder()
        .title("Theme")
        .model(&gtk4::StringList::new(&["System", "Light", "Dark"]))
        .selected(themes.iter().position(|&t| t == s.theme).unwrap_or(0) as u32)
        .build();
    {
        let ctx = ctx.clone();
        theme_row.connect_selected_notify(move |r| {
            let choice = themes[r.selected() as usize];
            let mut st = ctx.settings_snapshot();
            st.theme = choice.to_string();
            ctx.update_settings(st);
            apply_theme(choice);
        });
    }

    let resume_row = adw::SwitchRow::builder()
        .title("Resume Last Channel on Startup")
        .active(s.resume_last_channel)
        .build();
    {
        let ctx = ctx.clone();
        resume_row.connect_active_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.resume_last_channel = r.is_active();
            ctx.update_settings(st);
        });
    }

    let osd_row = adw::SpinRow::with_range(1.0, 15.0, 1.0);
    osd_row.set_title("OSD Auto-Hide Timeout (seconds)");
    osd_row.set_value(s.osd_hide_secs as f64);
    {
        let ctx = ctx.clone();
        osd_row.connect_value_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.osd_hide_secs = r.value() as u32;
            ctx.update_settings(st);
        });
    }

    let cursor_row = adw::SpinRow::with_range(1.0, 15.0, 1.0);
    cursor_row.set_title("Cursor Hide Timeout (seconds)");
    cursor_row.set_value(s.cursor_hide_secs as f64);
    {
        let ctx = ctx.clone();
        cursor_row.connect_value_notify(move |r| {
            let mut st = ctx.settings_snapshot();
            st.cursor_hide_secs = r.value() as u32;
            ctx.update_settings(st);
        });
    }

    group.add(&theme_row);
    group.add(&resume_row);
    group.add(&osd_row);
    group.add(&cursor_row);
    page.add(&group);
    page
}

pub fn apply_theme(theme: &str) {
    let sm = adw::StyleManager::default();
    match theme {
        "light" => sm.set_color_scheme(adw::ColorScheme::ForceLight),
        "dark" => sm.set_color_scheme(adw::ColorScheme::ForceDark),
        _ => sm.set_color_scheme(adw::ColorScheme::Default),
    }
}

// ---- 7. Diagnostics ----

fn build_diagnostics_page(
    win: &adw::PreferencesWindow,
    ctx: &AppContext,
    mpv: &MpvGlWidget,
    on_data_changed: Rc<dyn Fn()>,
) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("Diagnostics")
        .icon_name("utilities-system-monitor-symbolic")
        .build();

    let stats_group = adw::PreferencesGroup::builder()
        .title("Active Stream & Engine Stats")
        .build();
    let st = mpv.stats();
    let stats_row = adw::ActionRow::builder()
        .title("Codec / Hardware Decode")
        .subtitle(&format!(
            "Video: {} | Audio: {} | hwdec: {} | Res: {}",
            st.video_codec.as_deref().unwrap_or("idle"),
            st.audio_codec.as_deref().unwrap_or("idle"),
            st.hwdec_current.as_deref().unwrap_or("none"),
            st.resolution.as_deref().unwrap_or("-")
        ))
        .build();
    stats_group.add(&stats_row);

    let log_file_hint = ctx
        .logs
        .log_file_path()
        .map(|p| format!("Also written (scrubbed) to {}", p.display()))
        .unwrap_or_else(|| "In-memory ring buffer".to_string());
    let verbose_row = adw::SwitchRow::builder()
        .title("Verbose Troubleshooting Logs")
        .subtitle(&format!("Captures detailed libmpv/ffmpeg HTTP, proxy, and codec logs. {}", log_file_hint))
        .active(ctx.settings_snapshot().verbose_logging)
        .build();
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        verbose_row.connect_active_notify(move |r| {
            let enabled = r.is_active();
            let mut st = ctx.settings_snapshot();
            st.verbose_logging = enabled;
            ctx.update_settings(st);
            ctx.logs.set_verbose(enabled);
            mpv.set_verbose_logging(enabled);
            ctx.log_info(if enabled {
                "Verbose logging ENABLED (libmpv level=v + scrubbed file logging)"
            } else {
                "Verbose logging disabled (libmpv level=error)"
            });
        });
    }
    stats_group.add(&verbose_row);

    let cache_row = adw::ActionRow::builder()
        .title("Clear App Cache & Reset Routing")
        .subtitle("Wipes disk cache, logs, and stale mpv/proxy routing state (keeps EPG, sources, settings & favorites)")
        .build();
    let clear_cache_btn = gtk4::Button::with_label("Clear Cache");
    clear_cache_btn.set_valign(gtk4::Align::Center);
    cache_row.add_suffix(&clear_cache_btn);
    stats_group.add(&cache_row);

    let epg_cache_row = adw::ActionRow::builder()
        .title("Clear EPG Cache")
        .subtitle("Removes cached EPG guide programs and channels only")
        .build();
    let clear_epg_btn = gtk4::Button::with_label("Clear EPG");
    clear_epg_btn.set_valign(gtk4::Align::Center);
    epg_cache_row.add_suffix(&clear_epg_btn);
    stats_group.add(&epg_cache_row);

    let db_row = adw::ActionRow::builder()
        .title("Database Maintenance")
        .subtitle("Compact SQLite WAL database or reset all local data")
        .build();
    let vac_btn = gtk4::Button::with_label("Vacuum DB");
    vac_btn.set_valign(gtk4::Align::Center);
    {
        let ctx = ctx.clone();
        vac_btn.connect_clicked(move |_| {
            let _ = ctx.db.vacuum();
            ctx.log_info("SQLite database vacuumed");
        });
    }
    let reset_btn = gtk4::Button::with_label("Reset All");
    reset_btn.add_css_class("destructive-action");
    reset_btn.set_valign(gtk4::Align::Center);
    {
        let ctx = ctx.clone();
        let on_data_changed = on_data_changed.clone();
        reset_btn.connect_clicked(move |_| {
            let _ = ctx.db.reset_all();
            ctx.log_info("Database reset complete");
            on_data_changed();
        });
    }
    db_row.add_suffix(&vac_btn);
    db_row.add_suffix(&reset_btn);
    stats_group.add(&db_row);
    page.add(&stats_group);

    let log_group = adw::PreferencesGroup::builder()
        .title("Scrubbed Application Logs")
        .description("All passwords, tokens, and Xtream credentials are automatically redacted.")
        .build();
    let log_actions = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    log_actions.set_margin_bottom(8);
    let refresh_logs_btn = gtk4::Button::with_label("Refresh Logs");
    let copy_logs_btn = gtk4::Button::with_label("Copy to Clipboard");
    log_actions.append(&refresh_logs_btn);
    log_actions.append(&copy_logs_btn);
    log_group.add(&log_actions);

    let tv = gtk4::TextView::builder()
        .editable(false)
        .monospace(true)
        .wrap_mode(gtk4::WrapMode::WordChar)
        .build();
    let lines = ctx.logs.snapshot().join("\n");
    tv.buffer().set_text(&lines);
    let scroller = gtk4::ScrolledWindow::builder()
        .min_content_height(260)
        .child(&tv)
        .build();
    log_group.add(&scroller);
    page.add(&log_group);

    {
        let ctx = ctx.clone();
        let tv_c = tv.clone();
        refresh_logs_btn.connect_clicked(move |_| {
            tv_c.buffer().set_text(&ctx.logs.snapshot().join("\n"));
        });
    }
    {
        let ctx = ctx.clone();
        let win = win.clone();
        copy_logs_btn.connect_clicked(move |_| {
            let text = ctx.logs.snapshot().join("\n");
            if let Some(display) = gtk4::gdk::Display::default() {
                display.clipboard().set_text(&text);
                win.add_toast(adw::Toast::new("Scrubbed logs copied to clipboard"));
            }
        });
    }

    // Wire Clear App Cache button (keeps EPG intact)
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        let win = win.clone();
        let cache_row_c = cache_row.clone();
        let tv_c = tv.clone();
        let on_data_changed = on_data_changed.clone();
        clear_cache_btn.connect_clicked(move |_| {
            let st = ctx.settings_snapshot();
            let proxy = ctx.proxy_config();
            mpv.reset_network_state(&st, Some(&proxy));
            let (cleared_any, summary) = ctx.clear_app_cache();
            let prefix = if cleared_any { "Cleared — " } else { "Already Clean — " };
            cache_row_c.set_subtitle(&format!("{}{}", prefix, summary));
            tv_c.buffer().set_text(&summary);
            ctx.log_info(&summary);
            win.add_toast(adw::Toast::new(&summary));
            on_data_changed();
        });
    }

    // Wire separate Clear EPG Cache button
    {
        let ctx = ctx.clone();
        let win = win.clone();
        let epg_row_c = epg_cache_row.clone();
        let on_data_changed = on_data_changed.clone();
        clear_epg_btn.connect_clicked(move |_| {
            let (cleared_any, summary) = ctx.clear_epg_cache();
            let prefix = if cleared_any { "Cleared — " } else { "Already Clean — " };
            epg_row_c.set_subtitle(&format!("{}{}", prefix, summary));
            ctx.log_info(&summary);
            win.add_toast(adw::Toast::new(&summary));
            on_data_changed();
        });
    }

    page
}
