mod epg_view;
mod manager;
mod mpv_widget;
mod settings_win;
mod state;

use couch_core::epg::EpgMatcher;
use couch_core::gamepad::{spawn_xbox_gamepad_listener, GamepadAction};
use couch_core::models::{Channel, ContentKind, Recording, RecordingStatus};
use couch_core::player::ReconnectPolicy;
use couch_core::system::spawn_resume_monitor;
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use mpv_widget::MpvGlWidget;
use state::{AppContext, ChannelItem};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const APP_ID: &str = "io.github.couch_iptv.Couch";

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Live,
    Series,
    Movies,
    Recordings,
    Search,
}

fn main() -> glib::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    let smoke_test = args.iter().any(|a| a == "--smoke-test");
    let start_big_picture = args.iter().any(|a| a == "--big-picture");

    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();

    app.connect_activate(move |app| {
        load_css();
        let ctx = match AppContext::new(smoke_test) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("Failed initializing AppContext: {}", e);
                app.quit();
                return;
            }
        };

        let init_settings = ctx.settings_snapshot();
        settings_win::apply_theme(&init_settings.theme);

        // In smoke-test mode, populate 5,000 synthetic channels in memory to verify
        // virtualized GridView + UI initialization without external network access.
        if smoke_test {
            let mut synthetic = Vec::with_capacity(5000);
            for i in 0..5000 {
                let grp = match i % 5 {
                    0 => "News",
                    1 => "Sports",
                    2 => "Entertainment",
                    3 => "Documentary",
                    _ => "Music",
                };
                let name = format!("Channel {:04} 1080p", i + 1);
                synthetic.push(Channel {
                    id: format!("smoke_{}", i),
                    source_id: "smoke".into(),
                    display_name: name.clone(),
                    display_group: grp.into(),
                    name,
                    url: format!("http://127.0.0.1/smoke/{}.ts", i),
                    group_title: grp.into(),
                    tvg_id: None,
                    tvg_name: None,
                    tvg_logo: None,
                    tvg_shift: None,
                    resolution: Some("1080p".into()),
                    content_kind: ContentKind::Live,
                    vlc_opts: vec![],
                    catchup: None,
                    catchup_days: None,
                    catchup_source: None,
                    extra_attrs: Default::default(),
                    hidden: false,
                    favorite: i % 50 == 0,
                    epg_id_override: None,
                    last_watched_at: None,
                });
            }
            let _ = ctx.db.replace_source_channels("smoke", &synthetic);
        }

        let mpv_widget = match MpvGlWidget::new(&init_settings.hwdec) {
            Ok(w) => w,
            Err(e) => {
                tracing::error!("Failed to initialize MpvGlWidget: {}", e);
                app.quit();
                return;
            }
        };
        mpv_widget.apply_settings(&init_settings, Some(&ctx.proxy_config()));
        mpv_widget.set_verbose_logging(init_settings.verbose_logging);
        let init_session = ctx.session_snapshot();
        mpv_widget.set_volume(if init_session.volume <= 0.0 {
            100.0
        } else {
            init_session.volume
        });
        mpv_widget.set_muted(init_session.muted);

        build_main_window(app, ctx, mpv_widget, smoke_test, start_big_picture);
    });

    app.run_with_args::<&str>(&[])
}

fn load_css() {
    let provider = gtk4::CssProvider::new();
    provider.load_from_string(include_str!("style.css"));
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

fn build_main_window(
    app: &adw::Application,
    ctx: AppContext,
    mpv: MpvGlWidget,
    smoke_test: bool,
    start_big_picture: bool,
) {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Couch")
        .default_width(1360)
        .default_height(840)
        .build();

    // Shared UI filter & playback state
    let active_tab = Rc::new(Cell::new(ActiveTab::Live));
    let selected_category: Rc<RefCell<Option<String>>> =
        Rc::new(RefCell::new(ctx.session_snapshot().last_category));
    let sort_az = Rc::new(Cell::new(false));
    let fav_only = Rc::new(Cell::new(false));
    let current_channel: Rc<RefCell<Option<Channel>>> = Rc::new(RefCell::new(None));
    let visible_channels: Rc<RefCell<Vec<Channel>>> = Rc::new(RefCell::new(Vec::new()));
    let reconnect_policy = Rc::new(RefCell::new(ReconnectPolicy::default()));
    let osd_visible_until = Rc::new(Cell::new(0i64));
    let frozen_ticks = Rc::new(Cell::new(0u32));
    let reconnect_banner_msg: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let active_mpv_rec: Rc<RefCell<Option<Recording>>> = Rc::new(RefCell::new(None));
    let gamepad_overlay: epg_view::GamepadOverlaySlot = Rc::new(RefCell::new(None));

    // Root stack switches between "browse" and "player"
    let root_stack = gtk4::Stack::new();
    root_stack.set_transition_type(gtk4::StackTransitionType::Crossfade);

    // =========================================================================
    // BROWSE SHELL (R1 Top Pill Nav + R2 Filter Toolbar + R3 Two-Pane + Recordings)
    // =========================================================================
    let browse_root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);

    // ---- R1: Top Navigation Bar (Pill-style tabs) ----
    let header = adw::HeaderBar::new();
    let pill_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    pill_box.add_css_class("pill-nav-bar");

    let tab_live = make_pill_tab("TV Live", true);
    let tab_series = make_pill_tab("Series", false);
    let tab_movies = make_pill_tab("Movies", false);
    let tab_recordings = make_pill_tab("Recordings", false);
    let tab_search = make_pill_tab("Search", false);
    let menu_btn = gtk4::MenuButton::builder()
        .label("Menu")
        .icon_name("open-menu-symbolic")
        .build();
    menu_btn.add_css_class("pill-tab");

    pill_box.append(&tab_live);
    pill_box.append(&tab_series);
    pill_box.append(&tab_movies);
    pill_box.append(&tab_recordings);
    pill_box.append(&tab_search);

    let epg_top_btn = gtk4::Button::builder()
        .label("EPG Guide")
        .tooltip_text("Open 24h EPG Guide (G)")
        .build();
    epg_top_btn.add_css_class("pill-tab");

    let bp_top_btn = gtk4::ToggleButton::builder()
        .label("🎮 Big Picture")
        .tooltip_text("Toggle Big Picture TV Mode (F10 or Xbox Start)")
        .build();
    bp_top_btn.add_css_class("pill-tab");

    // Live sync indicator in main header bar (visible even after closing Settings)
    let header_sync_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    header_sync_box.set_visible(false);
    let header_sync_spinner = gtk4::Spinner::new();
    let header_sync_lbl = gtk4::Label::builder()
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .max_width_chars(34)
        .css_classes(["dim-label"])
        .build();
    header_sync_box.append(&header_sync_spinner);
    header_sync_box.append(&header_sync_lbl);

    header.pack_start(&header_sync_box);
    header.set_title_widget(Some(&pill_box));
    header.pack_end(&menu_btn);
    header.pack_end(&bp_top_btn);
    header.pack_end(&epg_top_btn);
    browse_root.append(&header);

    // Menu popover with Settings & Channel Manager
    let menu_popover_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    menu_popover_box.set_margin_top(6);
    menu_popover_box.set_margin_bottom(6);
    menu_popover_box.set_margin_start(6);
    menu_popover_box.set_margin_end(6);
    let open_mgr_item = gtk4::Button::with_label("Channel & Category Manager");
    open_mgr_item.add_css_class("flat");
    let open_settings_item = gtk4::Button::with_label("Settings & Sources");
    open_settings_item.add_css_class("flat");
    let open_epg_item = gtk4::Button::with_label("EPG Guide (G)");
    open_epg_item.add_css_class("flat");
    menu_popover_box.append(&open_mgr_item);
    menu_popover_box.append(&open_settings_item);
    menu_popover_box.append(&open_epg_item);
    let menu_popover = gtk4::Popover::builder().child(&menu_popover_box).build();
    menu_btn.set_popover(Some(&menu_popover));

    // ---- R2: Filter Toolbar ----
    let filter_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    filter_bar.add_css_class("filter-toolbar");

    let cat_toggle_btn = gtk4::ToggleButton::builder()
        .label("Categories")
        .active(true)
        .build();
    cat_toggle_btn.add_css_class("chip-btn");

    let search_entry = gtk4::SearchEntry::builder()
        .placeholder_text("Search channels...")
        .width_chars(24)
        .build();

    let az_btn = gtk4::ToggleButton::with_label("A–Z");
    az_btn.add_css_class("chip-btn");

    let fav_btn = gtk4::ToggleButton::with_label("♥ Favorites");
    fav_btn.add_css_class("chip-btn");

    let chips_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let chips_scroll = gtk4::ScrolledWindow::builder()
        .vscrollbar_policy(gtk4::PolicyType::Never)
        .hexpand(true)
        .child(&chips_box)
        .build();

    filter_bar.append(&cat_toggle_btn);
    filter_bar.append(&search_entry);
    filter_bar.append(&az_btn);
    filter_bar.append(&fav_btn);
    filter_bar.append(&chips_scroll);
    browse_root.append(&filter_bar);

    // Content stack: "channels" (two-pane) vs "recordings"
    let content_stack = gtk4::Stack::new();
    content_stack.set_vexpand(true);
    browse_root.append(&content_stack);

    // ---- R3: Two-Pane Browse View ----
    let two_pane = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    two_pane.set_vexpand(true);

    // Left Sidebar
    let sidebar_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    sidebar_box.add_css_class("sidebar-pane");
    let sidebar_list = gtk4::ListBox::new();
    sidebar_list.set_selection_mode(gtk4::SelectionMode::None);
    let sidebar_scroll = gtk4::ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .child(&sidebar_list)
        .build();
    sidebar_box.append(&sidebar_scroll);
    two_pane.append(&sidebar_box);

    // Main Content Area (Recently Watched strip + Virtualized Channels GridView)
    let main_area = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    main_area.set_hexpand(true);
    main_area.set_vexpand(true);
    main_area.set_margin_top(12);
    main_area.set_margin_start(14);
    main_area.set_margin_end(14);

    let recent_header = gtk4::Label::builder()
        .label("Recently Watched")
        .xalign(0.0)
        .css_classes(["title-4"])
        .build();
    let recent_strip = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    let recent_scroll = gtk4::ScrolledWindow::builder()
        .vscrollbar_policy(gtk4::PolicyType::Never)
        .min_content_height(100)
        .child(&recent_strip)
        .build();
    let recent_section = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    recent_section.append(&recent_header);
    recent_section.append(&recent_scroll);
    main_area.append(&recent_section);

    let grid_header_lbl = gtk4::Label::builder()
        .label("Channels")
        .xalign(0.0)
        .css_classes(["title-4"])
        .build();
    main_area.append(&grid_header_lbl);

    // Virtualized ListStore + SignalListItemFactory + GridView (60fps for 5,000+ channels)
    let grid_store = gio::ListStore::new::<ChannelItem>();
    let selection_model = gtk4::SingleSelection::new(Some(grid_store.clone()));
    let factory = gtk4::SignalListItemFactory::new();

    let grid_view = gtk4::GridView::builder()
        .model(&selection_model)
        .factory(&factory)
        .min_columns(2)
        .max_columns(6)
        .enable_rubberband(false)
        .build();
    let grid_scroll = gtk4::ScrolledWindow::builder()
        .vexpand(true)
        .hexpand(true)
        .child(&grid_view)
        .build();
    main_area.append(&grid_scroll);

    two_pane.append(&main_area);
    content_stack.add_named(&two_pane, Some("channels"));

    // ---- R15: Recordings Library Tab ----
    let recordings_list = gtk4::ListBox::new();
    recordings_list.add_css_class("boxed-list");
    recordings_list.set_selection_mode(gtk4::SelectionMode::None);
    recordings_list.set_margin_top(16);
    recordings_list.set_margin_bottom(16);
    recordings_list.set_margin_start(16);
    recordings_list.set_margin_end(16);
    let rec_scroll = gtk4::ScrolledWindow::builder()
        .vexpand(true)
        .child(&recordings_list)
        .build();
    content_stack.add_named(&rec_scroll, Some("recordings"));

    // Steam Big Picture-style bottom Xbox controller hint bar
    let bp_hint_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
    bp_hint_bar.add_css_class("bp-hint-bar");
    bp_hint_bar.set_visible(false);
    let add_hint = |bar: &gtk4::Box, badge: &str, css: &str, text: &str| {
        let item = gtk4::Box::new(gtk4::Orientation::Horizontal, 5);
        let b = gtk4::Label::new(Some(badge));
        b.add_css_class("xb-btn");
        b.add_css_class(css);
        let l = gtk4::Label::new(Some(text));
        item.append(&b);
        item.append(&l);
        bar.append(&item);
    };
    add_hint(&bp_hint_bar, "A", "xb-a", "Watch / Open");
    add_hint(&bp_hint_bar, "B", "xb-b", "Back");
    add_hint(&bp_hint_bar, "X", "xb-x", "EPG Guide");
    add_hint(&bp_hint_bar, "Y", "xb-y", "Favorite / Rec");
    add_hint(&bp_hint_bar, "LB / RB", "xb-bumper", "Tab / Ch");
    add_hint(&bp_hint_bar, "View", "xb-bumper", "Categories");
    add_hint(&bp_hint_bar, "Start", "xb-bumper", "Big Picture");
    let bp_spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    bp_spacer.set_hexpand(true);
    let gamepad_status_lbl = gtk4::Label::new(Some("🎮 No Controller"));
    gamepad_status_lbl.add_css_class("dim-label");
    bp_hint_bar.append(&bp_spacer);
    bp_hint_bar.append(&gamepad_status_lbl);
    browse_root.append(&bp_hint_bar);

    root_stack.add_named(&browse_root, Some("browse"));

    // =========================================================================
    // R6: PLAYER VIEW (Embedded libmpv GLArea + Top Window HeaderBar + Bottom OSD)
    // =========================================================================
    let player_overlay = gtk4::Overlay::new();
    player_overlay.set_child(Some(mpv.widget()));

    // Top draggable HeaderBar with native min/max/close controls (auto-hides in fullscreen)
    let player_header = adw::HeaderBar::new();
    player_header.add_css_class("player-top-osd");
    player_header.add_css_class("flat");
    player_header.set_valign(gtk4::Align::Start);
    player_header.set_hexpand(true);
    let player_top_back = gtk4::Button::builder()
        .icon_name("go-previous-symbolic")
        .label("Channels")
        .tooltip_text("Back to Channels (Esc)")
        .build();
    player_header.pack_start(&player_top_back);
    let player_top_title = gtk4::Label::builder()
        .label("Couch Player")
        .css_classes(["title"])
        .build();
    player_header.set_title_widget(Some(&player_top_title));
    player_overlay.add_overlay(&player_header);

    // Live buffering / stall / frame-drop / reconnect diagnostic banner (auto-hidden when smooth)
    let stall_banner = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    stall_banner.add_css_class("player-stall-banner");
    stall_banner.set_halign(gtk4::Align::Center);
    stall_banner.set_valign(gtk4::Align::Center);
    stall_banner.set_visible(false);
    let stall_spinner = gtk4::Spinner::new();
    let stall_text_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    let stall_title = gtk4::Label::builder()
        .label("Buffering...")
        .xalign(0.0)
        .css_classes(["heading"])
        .build();
    let stall_detail = gtk4::Label::builder()
        .label("")
        .xalign(0.0)
        .css_classes(["dim-label"])
        .build();
    stall_text_box.append(&stall_title);
    stall_text_box.append(&stall_detail);
    stall_banner.append(&stall_spinner);
    stall_banner.append(&stall_text_box);
    player_overlay.add_overlay(&stall_banner);

    let osd_bar = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    osd_bar.add_css_class("player-osd");
    osd_bar.set_valign(gtk4::Align::End);
    osd_bar.set_hexpand(true);

    let osd_controls_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    osd_controls_row.set_hexpand(true);

    let osd_back_btn = gtk4::Button::builder()
        .icon_name("go-previous-symbolic")
        .tooltip_text("Back to Channels (Esc)")
        .build();
    let osd_title_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    osd_title_box.set_hexpand(true);
    let osd_chan_lbl = gtk4::Label::builder()
        .label("No Channel")
        .xalign(0.0)
        .css_classes(["title-3"])
        .build();
    let osd_epg_lbl = gtk4::Label::builder()
        .label("EPG: —")
        .xalign(0.0)
        .build();
    osd_title_box.append(&osd_chan_lbl);
    osd_title_box.append(&osd_epg_lbl);

    let osd_codec_badge = gtk4::Label::new(Some("hwdec: auto-safe"));
    osd_codec_badge.add_css_class("player-osd-pill");

    let osd_rec_btn = gtk4::Button::with_label("● REC");
    osd_rec_btn.add_css_class("player-osd-pill");

    let osd_epg_btn = gtk4::Button::builder()
        .label("EPG Guide")
        .tooltip_text("Browse EPG Guide while watching (G)")
        .build();
    osd_epg_btn.add_css_class("player-osd-pill");

    let osd_audio_btn = gtk4::Button::with_label("Audio");
    osd_audio_btn.add_css_class("player-osd-pill");

    let osd_sub_btn = gtk4::Button::with_label("Subs");
    osd_sub_btn.add_css_class("player-osd-pill");

    let osd_mute_btn = gtk4::Button::builder()
        .icon_name(if ctx.session_snapshot().muted {
            "audio-volume-muted-symbolic"
        } else {
            "audio-volume-high-symbolic"
        })
        .tooltip_text("Mute / Unmute (M)")
        .build();

    let osd_vol_scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 200.0, 5.0);
    osd_vol_scale.set_width_request(130);
    osd_vol_scale.set_draw_value(true);
    osd_vol_scale.set_value_pos(gtk4::PositionType::Right);
    osd_vol_scale.set_value(if ctx.session_snapshot().volume <= 0.0 {
        100.0
    } else {
        ctx.session_snapshot().volume
    });

    let osd_fs_btn = gtk4::Button::builder()
        .icon_name("view-fullscreen-symbolic")
        .tooltip_text("Fullscreen (F / F11)")
        .build();

    osd_controls_row.append(&osd_back_btn);
    osd_controls_row.append(&osd_title_box);
    osd_controls_row.append(&osd_codec_badge);
    osd_controls_row.append(&osd_epg_btn);
    osd_controls_row.append(&osd_rec_btn);
    osd_controls_row.append(&osd_audio_btn);
    osd_controls_row.append(&osd_sub_btn);
    osd_controls_row.append(&osd_mute_btn);
    osd_controls_row.append(&osd_vol_scale);
    osd_controls_row.append(&osd_fs_btn);
    osd_bar.append(&osd_controls_row);

    // Compact Xbox controller hints inside Player OSD
    let player_xb_hint = gtk4::Label::new(Some(
        "🎮  [A] Select/Pause   [B] Back   [X] EPG Guide   [Y] Record   [◀/▶] Controls   [▲/▼ or LT/RT] Volume   [LB/RB] Prev/Next Ch   [View] OSD",
    ));
    player_xb_hint.set_xalign(0.0);
    player_xb_hint.add_css_class("dim-label");
    player_xb_hint.set_visible(false);
    osd_bar.append(&player_xb_hint);

    player_overlay.add_overlay(&osd_bar);
    root_stack.add_named(&player_overlay, Some("player"));

    window.set_content(Some(&root_stack));

    // =========================================================================
    // CALLBACKS & ACTIONS
    // =========================================================================

    let refresh_recordings: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let recordings_list = recordings_list.clone();
        let mpv = mpv.clone();
        let root_stack = root_stack.clone();
        let osd_chan_lbl = osd_chan_lbl.clone();
        Rc::new(move || {
            while let Some(c) = recordings_list.first_child() {
                recordings_list.remove(&c);
            }
            let recs = ctx.db.list_recordings().unwrap_or_default();
            if recs.is_empty() {
                let row = adw::ActionRow::builder()
                    .title("No Recordings Yet")
                    .subtitle("Press R while watching a channel or in the EPG Guide to record.")
                    .build();
                recordings_list.append(&row);
                return;
            }
            for rec in recs {
                let dur = rec
                    .end_ts
                    .map(|e| format!("{}m {}s", (e - rec.start_ts).max(0) / 60, (e - rec.start_ts).max(0) % 60))
                    .unwrap_or_else(|| "In Progress / Scheduled".into());
                let mb = (rec.file_size_bytes as f64) / (1024.0 * 1024.0);
                let row = adw::ActionRow::builder()
                    .title(&format!("{} — {}", rec.channel_name, rec.title))
                    .subtitle(&format!("{:?} • {} • {:.1} MB", rec.status, dur, mb))
                    .build();

                if rec.status == RecordingStatus::Recording {
                    let stop_btn = gtk4::Button::with_label("Stop");
                    stop_btn.add_css_class("destructive-action");
                    stop_btn.set_valign(gtk4::Align::Center);
                    let ctx = ctx.clone();
                    let rid = rec.id.clone();
                    stop_btn.connect_clicked(move |_| {
                        let _ = ctx.recorder.stop_recording(&ctx.db, &rid);
                    });
                    row.add_suffix(&stop_btn);
                } else if rec.status == RecordingStatus::Completed {
                    let play_btn = gtk4::Button::builder()
                        .icon_name("media-playback-start-symbolic")
                        .valign(gtk4::Align::Center)
                        .tooltip_text("Play Recording")
                        .build();
                    let mpv = mpv.clone();
                    let root_stack = root_stack.clone();
                    let path = rec.output_path.clone();
                    let title = rec.title.clone();
                    let osd_chan_lbl = osd_chan_lbl.clone();
                    play_btn.connect_clicked(move |_| {
                        let _ = mpv.load_uri(&path);
                        osd_chan_lbl.set_text(&format!("Recording: {}", title));
                        root_stack.set_visible_child_name("player");
                    });
                    row.add_suffix(&play_btn);
                }

                let del_btn = gtk4::Button::builder()
                    .icon_name("user-trash-symbolic")
                    .valign(gtk4::Align::Center)
                    .tooltip_text("Delete Recording")
                    .build();
                {
                    let ctx = ctx.clone();
                    let rid = rec.id.clone();
                    let path = rec.output_path.clone();
                    del_btn.connect_clicked(move |_| {
                        let _ = ctx.recorder.stop_recording(&ctx.db, &rid);
                        let _ = std::fs::remove_file(&path);
                        let _ = ctx.db.delete_recording(&rid);
                    });
                }
                row.add_suffix(&del_btn);
                recordings_list.append(&row);
            }
        })
    };

    // Play a channel helper
    let play_channel: Rc<dyn Fn(Channel)> = {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        let root_stack = root_stack.clone();
        let current_channel = current_channel.clone();
        let osd_chan_lbl = osd_chan_lbl.clone();
        let player_top_title = player_top_title.clone();
        let osd_epg_lbl = osd_epg_lbl.clone();
        let osd_bar = osd_bar.clone();
        let osd_visible_until = osd_visible_until.clone();
        let reconnect_policy = reconnect_policy.clone();
        let frozen_ticks = frozen_ticks.clone();
        let reconnect_banner_msg = reconnect_banner_msg.clone();

        Rc::new(move |ch: Channel| {
            let settings = ctx.settings_snapshot();
            ctx.log_info(&format!("Playing channel: {}", ch.display_name));
            let _ = ctx.db.record_channel_watched(&ch.url);
            ctx.update_session(|s| s.last_channel_id = Some(ch.id.clone()));
            reconnect_policy.borrow_mut().reset();
            frozen_ticks.set(0);
            *reconnect_banner_msg.borrow_mut() = None;

            let source_ua = ctx
                .db
                .list_sources()
                .ok()
                .and_then(|srcs| srcs.into_iter().find(|s| s.id == ch.source_id))
                .and_then(|s| s.user_agent);

            let proxy_cfg = ctx.proxy_config();
            ctx.log_verbose(&format!(
                "Loading channel '{}' url={} ua={:?} proxy_enabled={} proxy_host={}:{}",
                ch.display_name,
                ch.url,
                source_ua,
                proxy_cfg.enabled,
                proxy_cfg.host,
                proxy_cfg.port
            ));

            if let Err(e) = mpv.load_channel(
                &ch,
                &settings,
                source_ua.as_deref(),
                Some(&proxy_cfg),
            ) {
                ctx.log_info(&format!("Failed to load stream: {}", e));
            }

            osd_chan_lbl.set_text(&ch.display_name);
            player_top_title.set_text(&ch.display_name);
            // Lookup EPG Now/Next
            let epg_chans = ctx.db.list_epg_channels().unwrap_or_default();
            let matcher = EpgMatcher::new(&epg_chans);
            let now = chrono::Utc::now().timestamp();
            let epg_text = matcher
                .match_channel(&ch)
                .and_then(|eid| {
                    ctx.db
                        .get_epg_programs_for_channel(&eid, now, now + 6 * 3600)
                        .ok()
                })
                .map(|progs| {
                    let cur = progs.first().map(|p| p.title.as_str()).unwrap_or("—");
                    let next = progs.get(1).map(|p| p.title.as_str()).unwrap_or("—");
                    format!("Now: {}  •  Next: {}", cur, next)
                })
                .unwrap_or_else(|| format!("Group: {}", ch.display_group));
            osd_epg_lbl.set_text(&epg_text);

            *current_channel.borrow_mut() = Some(ch);
            root_stack.set_visible_child_name("player");
            osd_bar.set_visible(true);
            osd_visible_until.set(now + settings.osd_hide_secs as i64);

            // R18: Acquire idle/sleep inhibitor during playback
            let inhib = ctx.inhibitor.clone();
            ctx.runtime.spawn(async move {
                let _ = inhib.acquire("Playing live IPTV stream").await;
            });
        })
    };

    // Helper to finalize any active single-connection libmpv stream-record
    let finalize_mpv_rec: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        let active_mpv_rec = active_mpv_rec.clone();
        let osd_rec_btn = osd_rec_btn.clone();
        let refresh_recordings = refresh_recordings.clone();
        Rc::new(move || {
            if let Some(mut rec) = active_mpv_rec.borrow_mut().take() {
                mpv.stop_stream_record();
                let size = std::fs::metadata(&rec.output_path)
                    .map(|m| m.len())
                    .unwrap_or(0);
                rec.end_ts = Some(chrono::Utc::now().timestamp());
                rec.file_size_bytes = size;
                rec.status = if size > 0 {
                    RecordingStatus::Completed
                } else {
                    RecordingStatus::Failed
                };
                if size == 0 {
                    rec.error_message = Some("Stream-record produced an empty file".into());
                }
                let _ = ctx.db.upsert_recording(&rec);
                osd_rec_btn.remove_css_class("rec-badge");
                osd_rec_btn.set_label("● REC");
                ctx.log_info(&format!(
                    "Stopped recording '{}' ({:.1} MB)",
                    rec.channel_name,
                    (size as f64) / (1024.0 * 1024.0)
                ));
                refresh_recordings();
            }
        })
    };

    // Toggle instant recording for active channel using libmpv `stream-record` (single connection!)
    let toggle_record_active: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        let current_channel = current_channel.clone();
        let active_mpv_rec = active_mpv_rec.clone();
        let finalize_mpv_rec = finalize_mpv_rec.clone();
        let osd_rec_btn = osd_rec_btn.clone();
        let refresh_recordings = refresh_recordings.clone();
        Rc::new(move || {
            if active_mpv_rec.borrow().is_some() {
                finalize_mpv_rec();
                return;
            }
            let Some(ch) = current_channel.borrow().clone() else {
                return;
            };
            let settings = ctx.settings_snapshot();
            let out_dir = std::path::PathBuf::from(&settings.recording_dir);
            if let Err(e) = std::fs::create_dir_all(&out_dir) {
                ctx.log_info(&format!("Recording dir error: {}", e));
                return;
            }
            let ext = if settings.recording_container.eq_ignore_ascii_case("mkv") {
                "mkv"
            } else {
                "ts"
            };
            let now = chrono::Utc::now();
            let safe: String = ch
                .display_name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
                .take(48)
                .collect();
            let output_path = out_dir.join(format!("{}_{}.{}", safe, now.format("%Y%m%d_%H%M%S"), ext));
            let output_str = output_path.to_string_lossy().to_string();

            match mpv.start_stream_record(&output_str) {
                Ok(()) => {
                    let rec = Recording {
                        id: uuid::Uuid::new_v4().to_string(),
                        channel_id: ch.id.clone(),
                        channel_name: ch.display_name.clone(),
                        stream_url: ch.url.clone(),
                        title: "Instant Recording".to_string(),
                        output_path: output_str,
                        start_ts: now.timestamp(),
                        end_ts: None,
                        scheduled_end_ts: None,
                        status: RecordingStatus::Recording,
                        file_size_bytes: 0,
                        error_message: None,
                    };
                    let _ = ctx.db.upsert_recording(&rec);
                    *active_mpv_rec.borrow_mut() = Some(rec);
                    osd_rec_btn.add_css_class("rec-badge");
                    osd_rec_btn.set_label("■ REC LIVE");
                    ctx.log_info(&format!(
                        "Started single-connection recording for {}",
                        ch.display_name
                    ));
                    refresh_recordings();
                }
                Err(e) => {
                    ctx.log_info(&format!("Failed to start stream-record: {}", e));
                }
            }
        })
    };

    // Populate browse grid + sidebar + chips + recently watched
    let refresh_browse: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let active_tab = active_tab.clone();
        let selected_category = selected_category.clone();
        let sort_az = sort_az.clone();
        let fav_only = fav_only.clone();
        let search_entry = search_entry.clone();
        let grid_store = grid_store.clone();
        let visible_channels = visible_channels.clone();
        let grid_header_lbl = grid_header_lbl.clone();
        let recent_strip = recent_strip.clone();
        let recent_section = recent_section.clone();
        let play_channel = play_channel.clone();

        Rc::new(move || {
            let mut all = ctx.db.list_channels(false).unwrap_or_default();

            // Recently watched strip (top 10)
            while let Some(c) = recent_strip.first_child() {
                recent_strip.remove(&c);
            }
            let mut recents: Vec<Channel> = all
                .iter()
                .filter(|c| c.last_watched_at.is_some())
                .cloned()
                .collect();
            recents.sort_by(|a, b| b.last_watched_at.cmp(&a.last_watched_at));
            recent_section.set_visible(!recents.is_empty());
            for rch in recents.into_iter().take(10) {
                let b = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
                let initials: String = rch.display_name.chars().take(3).collect();
                let logo = gtk4::Label::new(Some(&initials.to_uppercase()));
                logo.add_css_class("channel-logo-box");
                let lbl = gtk4::Label::new(Some(&rch.display_name));
                lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                lbl.set_max_width_chars(12);
                b.append(&logo);
                b.append(&lbl);
                let btn = gtk4::Button::builder().child(&b).build();
                btn.add_css_class("recent-card");
                let play = play_channel.clone();
                btn.connect_clicked(move |_| play(rch.clone()));
                recent_strip.append(&btn);
            }

            // Filter by active top pill tab
            let tab = active_tab.get();
            all.retain(|c| match tab {
                ActiveTab::Live => c.content_kind == ContentKind::Live,
                ActiveTab::Movies => c.content_kind == ContentKind::Movie,
                ActiveTab::Series => c.content_kind == ContentKind::Series,
                ActiveTab::Search | ActiveTab::Recordings => true,
            });

            // Filter by category
            if let Some(ref cat) = *selected_category.borrow() {
                all.retain(|c| &c.display_group == cat);
            }

            // Filter by favorites
            if fav_only.get() {
                all.retain(|c| c.favorite);
            }

            // Filter by search query
            let q = search_entry.text().trim().to_lowercase();
            if !q.is_empty() {
                all.retain(|c| {
                    c.display_name.to_lowercase().contains(&q)
                        || c.display_group.to_lowercase().contains(&q)
                });
            }

            // Sort A-Z if toggled
            if sort_az.get() {
                all.sort_by(|a, b| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()));
            }

            grid_header_lbl.set_text(&format!(
                "{} ({} channels)",
                selected_category
                    .borrow()
                    .as_deref()
                    .unwrap_or("All Channels"),
                all.len()
            ));

            *visible_channels.borrow_mut() = all.clone();

            // Batch splice into virtualized gio::ListStore (fast even for 5,000+ channels!)
            let items: Vec<ChannelItem> = all.into_iter().map(ChannelItem::new).collect();
            grid_store.splice(0, grid_store.n_items(), &items);
        })
    };

    // Populate sidebar categories & quick-filter chips (scoped to active tab: Live / Movies / Series)
    let refresh_sidebar: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let active_tab = active_tab.clone();
        let sidebar_list = sidebar_list.clone();
        let chips_box = chips_box.clone();
        let selected_category = selected_category.clone();
        let refresh_browse = refresh_browse.clone();
        let window = window.clone();
        let mpv_unused = mpv.clone();

        Rc::new(move || {
            let _ = &mpv_unused;
            while let Some(c) = sidebar_list.first_child() {
                sidebar_list.remove(&c);
            }
            while let Some(c) = chips_box.first_child() {
                chips_box.remove(&c);
            }

            // "All" row with gear icon opening Channel & Category Manager (R3, R4)
            let all_row_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            all_row_box.add_css_class("category-row");
            let all_btn = gtk4::Button::builder()
                .label("All")
                .hexpand(true)
                .build();
            all_btn.add_css_class("flat");
            {
                let selected_category = selected_category.clone();
                let refresh_browse = refresh_browse.clone();
                let ctx = ctx.clone();
                all_btn.connect_clicked(move |_| {
                    *selected_category.borrow_mut() = None;
                    ctx.update_session(|s| s.last_category = None);
                    refresh_browse();
                });
            }
            let gear_btn = gtk4::Button::builder()
                .icon_name("emblem-system-symbolic")
                .tooltip_text("Manage Categories & Channels")
                .build();
            gear_btn.add_css_class("flat");
            {
                let window = window.clone();
                let ctx = ctx.clone();
                let refresh_browse = refresh_browse.clone();
                gear_btn.connect_clicked(move |_| {
                    manager::open_channel_manager(&window, ctx.clone(), refresh_browse.clone());
                });
            }
            all_row_box.append(&all_btn);
            all_row_box.append(&gear_btn);
            sidebar_list.append(&all_row_box);

            let kind_filter = match active_tab.get() {
                ActiveTab::Live => Some(ContentKind::Live),
                ActiveTab::Movies => Some(ContentKind::Movie),
                ActiveTab::Series => Some(ContentKind::Series),
                ActiveTab::Search | ActiveTab::Recordings => None,
            };
            let cats = ctx
                .db
                .list_categories_for_kind(false, kind_filter)
                .unwrap_or_default();
            for (idx, cat) in cats.into_iter().enumerate() {
                let row_btn = gtk4::Button::builder()
                    .label(&format!("{} ({})", cat.name, cat.channel_count))
                    .build();
                row_btn.add_css_class("flat");
                row_btn.add_css_class("category-row");
                {
                    let selected_category = selected_category.clone();
                    let refresh_browse = refresh_browse.clone();
                    let cname = cat.name.clone();
                    let ctx = ctx.clone();
                    row_btn.connect_clicked(move |_| {
                        *selected_category.borrow_mut() = Some(cname.clone());
                        ctx.update_session(|s| s.last_category = Some(cname.clone()));
                        refresh_browse();
                    });
                }
                sidebar_list.append(&row_btn);

                // Quick-filter group chips (first 10)
                if idx < 10 {
                    let chip = gtk4::Button::with_label(&cat.name);
                    chip.add_css_class("chip-btn");
                    let selected_category = selected_category.clone();
                    let refresh_browse = refresh_browse.clone();
                    let cname = cat.name.clone();
                    chip.connect_clicked(move |_| {
                        *selected_category.borrow_mut() = Some(cname.clone());
                        refresh_browse();
                    });
                    chips_box.append(&chip);
                }
            }
        })
    };

    let refresh_all: Rc<dyn Fn()> = {
        let rs = refresh_sidebar.clone();
        let rb = refresh_browse.clone();
        let rr = refresh_recordings.clone();
        Rc::new(move || {
            rs();
            rb();
            rr();
        })
    };

    // ---- Virtualized GridView Card Factory (R3) ----
    factory.connect_setup(move |_, list_item| {
        let Some(item) = list_item.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        let card = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        card.add_css_class("channel-card");
        card.set_size_request(190, 148);

        let top = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let logo = gtk4::Label::new(Some("TV"));
        logo.add_css_class("channel-logo-box");
        let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        let fav_btn = gtk4::Button::with_label("♡");
        fav_btn.add_css_class("flat");
        let more_btn = gtk4::MenuButton::builder().label("⋯").build();
        more_btn.add_css_class("flat");

        top.append(&logo);
        top.append(&spacer);
        top.append(&fav_btn);
        top.append(&more_btn);

        let name_lbl = gtk4::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .max_width_chars(20)
            .css_classes(["heading"])
            .build();

        let bottom = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let grp_lbl = gtk4::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["dim-label"])
            .build();
        let res_lbl = gtk4::Label::new(None);
        res_lbl.add_css_class("res-badge");
        bottom.append(&grp_lbl);
        bottom.append(&res_lbl);

        card.append(&top);
        card.append(&name_lbl);
        card.append(&bottom);
        item.set_child(Some(&card));
    });

    {
        let ctx = ctx.clone();
        let play_channel = play_channel.clone();
        let refresh_all = refresh_all.clone();
        let window = window.clone();
        let gamepad_overlay = gamepad_overlay.clone();

        factory.connect_bind(move |_, list_item| {
            let Some(item) = list_item.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let Some(ch_obj) = item.item().and_then(|o| o.downcast::<ChannelItem>().ok()) else {
                return;
            };
            let Some(ch) = ch_obj.channel() else {
                return;
            };
            let Some(card) = item.child().and_then(|w| w.downcast::<gtk4::Box>().ok()) else {
                return;
            };

            let top = card.first_child().and_then(|w| w.downcast::<gtk4::Box>().ok()).unwrap();
            let logo = top.first_child().and_then(|w| w.downcast::<gtk4::Label>().ok()).unwrap();
            let spacer = logo.next_sibling().unwrap();
            let fav_btn = spacer.next_sibling().and_then(|w| w.downcast::<gtk4::Button>().ok()).unwrap();
            let more_btn = fav_btn.next_sibling().and_then(|w| w.downcast::<gtk4::MenuButton>().ok()).unwrap();

            let name_lbl = top.next_sibling().and_then(|w| w.downcast::<gtk4::Label>().ok()).unwrap();
            let bottom = name_lbl.next_sibling().and_then(|w| w.downcast::<gtk4::Box>().ok()).unwrap();
            let grp_lbl = bottom.first_child().and_then(|w| w.downcast::<gtk4::Label>().ok()).unwrap();
            let res_lbl = grp_lbl.next_sibling().and_then(|w| w.downcast::<gtk4::Label>().ok()).unwrap();

            let initials: String = ch.display_name.chars().take(3).collect();
            logo.set_text(&initials.to_uppercase());
            name_lbl.set_text(&ch.display_name);
            grp_lbl.set_text(&ch.display_group);
            if let Some(ref res) = ch.resolution {
                res_lbl.set_text(res);
                res_lbl.set_visible(true);
            } else {
                res_lbl.set_visible(false);
            }
            fav_btn.set_label(if ch.favorite { "♥" } else { "♡" });

            // Favorite toggle handler (replace popover/click cleanly)
            let pop_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
            let m_play = gtk4::Button::with_label("Play");
            let m_rec = gtk4::Button::with_label("Record Now");
            let m_epg = gtk4::Button::with_label("EPG Info");
            let m_edit = gtk4::Button::with_label("Edit Channel");
            let m_hide = gtk4::Button::with_label("Hide Channel");
            for b in [&m_play, &m_rec, &m_epg, &m_edit, &m_hide] {
                b.add_css_class("flat");
                pop_box.append(b);
            }
            let pop = gtk4::Popover::builder().child(&pop_box).build();
            more_btn.set_popover(Some(&pop));

            {
                let play = play_channel.clone();
                let ch_c = ch.clone();
                let pop_c = pop.clone();
                m_play.connect_clicked(move |_| {
                    pop_c.popdown();
                    play(ch_c.clone());
                });
            }
            {
                let ctx = ctx.clone();
                let ch_c = ch.clone();
                let pop_c = pop.clone();
                let refresh_all = refresh_all.clone();
                m_rec.connect_clicked(move |_| {
                    pop_c.popdown();
                    let st = ctx.settings_snapshot();
                    let _ = ctx.recorder.start_recording(
                        &ctx.db,
                        &st,
                        &ch_c.id,
                        &ch_c.display_name,
                        &ch_c.url,
                        "Instant Recording",
                        None,
                        None,
                        Some(&ctx.proxy_config()),
                    );
                    refresh_all();
                });
            }
            {
                let window = window.clone();
                let ctx = ctx.clone();
                let play = play_channel.clone();
                let refresh_all = refresh_all.clone();
                let ch_group = ch.display_group.clone();
                let pop_c = pop.clone();
                let gp_ov = gamepad_overlay.clone();
                m_epg.connect_clicked(move |_| {
                    pop_c.popdown();
                    epg_view::open_epg_guide(
                        &window,
                        ctx.clone(),
                        Some(ch_group.clone()),
                        play.clone(),
                        refresh_all.clone(),
                        Some(gp_ov.clone()),
                    );
                });
            }
            {
                let window = window.clone();
                let ctx = ctx.clone();
                let ch_c = ch.clone();
                let refresh_all = refresh_all.clone();
                let pop_c = pop.clone();
                m_edit.connect_clicked(move |_| {
                    pop_c.popdown();
                    manager::open_edit_channel_dialog(&window, ctx.clone(), ch_c.clone(), refresh_all.clone());
                });
            }
            {
                let ctx = ctx.clone();
                let url = ch.url.clone();
                let refresh_all = refresh_all.clone();
                let pop_c = pop.clone();
                m_hide.connect_clicked(move |_| {
                    pop_c.popdown();
                    let _ = ctx.db.set_channel_hidden(&url, true);
                    refresh_all();
                });
            }
            {
                let ctx = ctx.clone();
                let url = ch.url.clone();
                let new_fav = !ch.favorite;
                let refresh_all = refresh_all.clone();
                fav_btn.connect_clicked(move |_| {
                    let _ = ctx.db.set_channel_favorite(&url, new_fav);
                    refresh_all();
                });
            }
        });
    }

    // Activate (click / Enter) on GridView item plays channel
    {
        let grid_store = grid_store.clone();
        let play_channel = play_channel.clone();
        grid_view.connect_activate(move |_, pos| {
            if let Some(obj) = grid_store.item(pos).and_then(|o| o.downcast::<ChannelItem>().ok()) {
                if let Some(ch) = obj.channel() {
                    play_channel(ch);
                }
            }
        });
    }

    // ---- Wire Top Navigation Pill Tabs (R1) ----
    let all_tabs = [
        (tab_live.clone(), ActiveTab::Live),
        (tab_series.clone(), ActiveTab::Series),
        (tab_movies.clone(), ActiveTab::Movies),
        (tab_recordings.clone(), ActiveTab::Recordings),
        (tab_search.clone(), ActiveTab::Search),
    ];
    for (btn, tab_kind) in &all_tabs {
        let all_tabs = all_tabs.clone();
        let active_tab = active_tab.clone();
        let selected_category = selected_category.clone();
        let content_stack = content_stack.clone();
        let search_entry = search_entry.clone();
        let refresh_sidebar = refresh_sidebar.clone();
        let refresh_browse = refresh_browse.clone();
        let refresh_recordings = refresh_recordings.clone();
        let tab_kind = *tab_kind;
        btn.connect_clicked(move |_| {
            active_tab.set(tab_kind);
            *selected_category.borrow_mut() = None;
            for (b, k) in &all_tabs {
                if *k == tab_kind {
                    b.add_css_class("active-pill");
                } else {
                    b.remove_css_class("active-pill");
                }
            }
            if tab_kind == ActiveTab::Recordings {
                content_stack.set_visible_child_name("recordings");
                refresh_recordings();
            } else {
                content_stack.set_visible_child_name("channels");
                if tab_kind == ActiveTab::Search {
                    search_entry.grab_focus();
                }
                refresh_sidebar();
                refresh_browse();
            }
        });
    }

    // ---- Wire Filter Toolbar (R2) ----
    {
        let sidebar_box = sidebar_box.clone();
        cat_toggle_btn.connect_toggled(move |b| {
            sidebar_box.set_visible(b.is_active());
        });
    }
    {
        let refresh_browse = refresh_browse.clone();
        search_entry.connect_search_changed(move |_| refresh_browse());
    }
    {
        let sort_az = sort_az.clone();
        let refresh_browse = refresh_browse.clone();
        az_btn.connect_toggled(move |b| {
            sort_az.set(b.is_active());
            refresh_browse();
        });
    }
    {
        let fav_only = fav_only.clone();
        let refresh_browse = refresh_browse.clone();
        fav_btn.connect_toggled(move |b| {
            fav_only.set(b.is_active());
            refresh_browse();
        });
    }

    // ---- Wire Menu Items & EPG Button ----
    {
        let window = window.clone();
        let ctx = ctx.clone();
        let refresh_all = refresh_all.clone();
        let menu_popover = menu_popover.clone();
        open_mgr_item.connect_clicked(move |_| {
            menu_popover.popdown();
            manager::open_channel_manager(&window, ctx.clone(), refresh_all.clone());
        });
    }
    {
        let window = window.clone();
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        let refresh_all = refresh_all.clone();
        let menu_popover = menu_popover.clone();
        open_settings_item.connect_clicked(move |_| {
            menu_popover.popdown();
            settings_win::open_settings_window(&window, ctx.clone(), mpv.clone(), refresh_all.clone());
        });
    }
    {
        let window = window.clone();
        let ctx = ctx.clone();
        let selected_category = selected_category.clone();
        let play_channel = play_channel.clone();
        let refresh_all = refresh_all.clone();
        let menu_popover = menu_popover.clone();
        let gp_ov = gamepad_overlay.clone();
        let open_epg = Rc::new(move || {
            menu_popover.popdown();
            epg_view::open_epg_guide(
                &window,
                ctx.clone(),
                selected_category.borrow().clone(),
                play_channel.clone(),
                refresh_all.clone(),
                Some(gp_ov.clone()),
            );
        });
        let oe1 = open_epg.clone();
        open_epg_item.connect_clicked(move |_| oe1());
        let oe2 = open_epg.clone();
        epg_top_btn.connect_clicked(move |_| oe2());
    }

    // ---- Wire Player OSD Controls (R6) ----
    {
        let root_stack = root_stack.clone();
        let mpv = mpv.clone();
        let ctx = ctx.clone();
        let window = window.clone();
        let finalize_mpv_rec = finalize_mpv_rec.clone();
        let exit_player = Rc::new(move || {
            finalize_mpv_rec();
            mpv.stop();
            window.unfullscreen();
            root_stack.set_visible_child_name("browse");
            if ctx.recorder.active_count() == 0 {
                ctx.inhibitor.release();
            }
        });
        let ep1 = exit_player.clone();
        osd_back_btn.connect_clicked(move |_| ep1());
        let ep2 = exit_player.clone();
        player_top_back.connect_clicked(move |_| ep2());
    }
    {
        let window = window.clone();
        let ctx = ctx.clone();
        let current_channel = current_channel.clone();
        let selected_category = selected_category.clone();
        let play_channel = play_channel.clone();
        let refresh_all = refresh_all.clone();
        let gp_ov = gamepad_overlay.clone();
        osd_epg_btn.connect_clicked(move |_| {
            let init_cat = current_channel
                .borrow()
                .as_ref()
                .map(|c| c.display_group.clone())
                .or_else(|| selected_category.borrow().clone());
            epg_view::open_epg_guide(
                &window,
                ctx.clone(),
                init_cat,
                play_channel.clone(),
                refresh_all.clone(),
                Some(gp_ov.clone()),
            );
        });
    }
    {
        let toggle_rec = toggle_record_active.clone();
        osd_rec_btn.connect_clicked(move |_| toggle_rec());
    }
    {
        let mpv = mpv.clone();
        let osd_audio_btn_c = osd_audio_btn.clone();
        osd_audio_btn.connect_clicked(move |_| {
            let label = mpv.cycle_audio_track();
            osd_audio_btn_c.set_label(&label);
        });
    }
    {
        let mpv = mpv.clone();
        let ctx = ctx.clone();
        let osd_mute_btn_c = osd_mute_btn.clone();
        osd_mute_btn.connect_clicked(move |_| {
            let muted = !ctx.session_snapshot().muted;
            mpv.set_muted(muted);
            ctx.update_session(|s| s.muted = muted);
            osd_mute_btn_c.set_icon_name(if muted {
                "audio-volume-muted-symbolic"
            } else {
                "audio-volume-high-symbolic"
            });
        });
    }
    {
        let mpv = mpv.clone();
        osd_sub_btn.connect_clicked(move |_| mpv.cycle_sub_track());
    }
    {
        let mpv = mpv.clone();
        let ctx = ctx.clone();
        osd_vol_scale.connect_value_changed(move |s| {
            let v = s.value();
            mpv.set_volume(v);
            ctx.update_session(|sess| sess.volume = v);
        });
    }
    {
        let window = window.clone();
        osd_fs_btn.connect_clicked(move |_| {
            if window.is_fullscreen() {
                window.unfullscreen();
            } else {
                window.fullscreen();
            }
        });
    }

    // Mouse motion over player reveals OSD + top header + cursor and resets auto-hide timer
    {
        let motion = gtk4::EventControllerMotion::new();
        let osd_bar = osd_bar.clone();
        let player_header = player_header.clone();
        let osd_visible_until = osd_visible_until.clone();
        let ctx = ctx.clone();
        let player_overlay_weak = player_overlay.downgrade();
        motion.connect_motion(move |_, _, _| {
            let now = chrono::Utc::now().timestamp();
            let st = ctx.settings_snapshot();
            osd_bar.set_visible(true);
            player_header.set_visible(true);
            osd_visible_until.set(now + st.osd_hide_secs as i64);
            if let Some(ov) = player_overlay_weak.upgrade() {
                ov.set_cursor_from_name(Some("default"));
            }
        });
        player_overlay.add_controller(motion);
    }

    // ---- Full Keyboard Control (R6) ----
    {
        let key_ctrl = gtk4::EventControllerKey::new();
        let root_stack = root_stack.clone();
        let window_c = window.clone();
        let mpv = mpv.clone();
        let ctx = ctx.clone();
        let osd_bar = osd_bar.clone();
        let osd_visible_until = osd_visible_until.clone();
        let toggle_rec = toggle_record_active.clone();
        let visible_channels = visible_channels.clone();
        let current_channel = current_channel.clone();
        let selected_category = selected_category.clone();
        let play_channel = play_channel.clone();
        let refresh_all = refresh_all.clone();
        let bp_top_btn_key = bp_top_btn.clone();
        let gp_ov_key = gamepad_overlay.clone();

        key_ctrl.connect_key_pressed(move |_, key, _, _| {
            let in_player = root_stack.visible_child_name().as_deref() == Some("player");
            match key {
                gdk::Key::F10 => {
                    bp_top_btn_key.set_active(!bp_top_btn_key.is_active());
                    return glib::Propagation::Stop;
                }
                gdk::Key::g | gdk::Key::G => {
                    let init_cat = current_channel
                        .borrow()
                        .as_ref()
                        .map(|c| c.display_group.clone())
                        .or_else(|| selected_category.borrow().clone());
                    epg_view::open_epg_guide(
                        &window_c,
                        ctx.clone(),
                        init_cat,
                        play_channel.clone(),
                        refresh_all.clone(),
                        Some(gp_ov_key.clone()),
                    );
                    return glib::Propagation::Stop;
                }
                gdk::Key::f | gdk::Key::F | gdk::Key::F11 => {
                    if window_c.is_fullscreen() {
                        window_c.unfullscreen();
                    } else {
                        window_c.fullscreen();
                    }
                    return glib::Propagation::Stop;
                }
                _ => {}
            }

            if !in_player {
                return glib::Propagation::Proceed;
            }

            match key {
                gdk::Key::Escape => {
                    if window_c.is_fullscreen() {
                        window_c.unfullscreen();
                    } else {
                        mpv.stop();
                        root_stack.set_visible_child_name("browse");
                        if ctx.recorder.active_count() == 0 {
                            ctx.inhibitor.release();
                        }
                    }
                    glib::Propagation::Stop
                }
                gdk::Key::i | gdk::Key::I => {
                    let vis = !osd_bar.is_visible();
                    osd_bar.set_visible(vis);
                    if vis {
                        let now = chrono::Utc::now().timestamp();
                        osd_visible_until.set(now + ctx.settings_snapshot().osd_hide_secs as i64);
                    }
                    glib::Propagation::Stop
                }
                gdk::Key::r | gdk::Key::R => {
                    toggle_rec();
                    glib::Propagation::Stop
                }
                gdk::Key::m | gdk::Key::M => {
                    let muted = !ctx.session_snapshot().muted;
                    mpv.set_muted(muted);
                    ctx.update_session(|s| s.muted = muted);
                    glib::Propagation::Stop
                }
                gdk::Key::space => {
                    mpv.toggle_pause();
                    glib::Propagation::Stop
                }
                gdk::Key::Page_Up | gdk::Key::Page_Down => {
                    let list = visible_channels.borrow().clone();
                    if let Some(cur) = current_channel.borrow().clone() {
                        if let Some(idx) = list.iter().position(|c| c.id == cur.id) {
                            let next_idx = if key == gdk::Key::Page_Up {
                                (idx + list.len() - 1) % list.len()
                            } else {
                                (idx + 1) % list.len()
                            };
                            play_channel(list[next_idx].clone());
                        }
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        window.add_controller(key_ctrl);
    }

    // ---- R19: Suspend/Resume monitor ----
    let resume_flag = Arc::new(AtomicBool::new(false));
    {
        let flag = resume_flag.clone();
        ctx.runtime.spawn(async move {
            spawn_resume_monitor(move || {
                flag.store(true, Ordering::Release);
            });
        });
    }

    // ---- Background UI Ticker (1 Hz): OSD/cursor auto-hide, codec stats, DVR scheduler, reconnect ----
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        let osd_bar = osd_bar.clone();
        let player_header = player_header.clone();
        let window_tick = window.clone();
        let osd_codec_badge = osd_codec_badge.clone();
        let osd_visible_until = osd_visible_until.clone();
        let root_stack = root_stack.clone();
        let player_overlay_weak = player_overlay.downgrade();
        let current_channel = current_channel.clone();
        let reconnect_policy = reconnect_policy.clone();
        let resume_flag = resume_flag.clone();
        let header_sync_box = header_sync_box.clone();
        let header_sync_spinner = header_sync_spinner.clone();
        let header_sync_lbl = header_sync_lbl.clone();
        let stall_banner = stall_banner.clone();
        let stall_spinner = stall_spinner.clone();
        let stall_title = stall_title.clone();
        let stall_detail = stall_detail.clone();

        // Track previous playback position & dropped frames across 500ms ticks to detect freezes
        let last_time_pos = Rc::new(Cell::new(-1.0_f64));
        let frozen_ticks = frozen_ticks.clone();
        let last_dropped = Rc::new(Cell::new(0i64));
        let reconnect_banner_msg = reconnect_banner_msg.clone();

        glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
            // Update main-window sync indicator pill
            let sync = ctx.sync_status_snapshot();
            let now_ts = chrono::Utc::now().timestamp();
            if sync.active {
                header_sync_box.set_visible(true);
                header_sync_spinner.set_spinning(true);
                header_sync_lbl.set_text(&sync.message);
            } else if !sync.message.is_empty()
                && sync.clear_after_ts.map(|t| now_ts <= t).unwrap_or(true)
            {
                header_sync_box.set_visible(true);
                header_sync_spinner.set_spinning(false);
                header_sync_lbl.set_text(&sync.message);
            } else {
                header_sync_box.set_visible(false);
                header_sync_spinner.set_spinning(false);
            }

            let st = ctx.settings_snapshot();
            // Tick DVR scheduler (R15)
            let proxy = ctx.proxy_config();
            ctx.recorder.tick_scheduler(&ctx.db, &st, Some(&proxy));

            let in_player = root_stack.visible_child_name().as_deref() == Some("player");
            if in_player {
                let now = chrono::Utc::now().timestamp();
                let is_fs = window_tick.is_fullscreen();
                if !is_fs {
                    // Always keep top header visible in windowed mode so user can drag/min/max/close
                    player_header.set_visible(true);
                }
                if osd_bar.is_visible() && now >= osd_visible_until.get() {
                    osd_bar.set_visible(false);
                    if is_fs {
                        player_header.set_visible(false);
                        if let Some(ov) = player_overlay_weak.upgrade() {
                            ov.set_cursor_from_name(Some("none"));
                        }
                    }
                }

                let stats = mpv.stats();
                let buf_str = stats
                    .cache_duration_secs
                    .map(|d| format!(" • buf {:.1}s", d))
                    .unwrap_or_default();
                osd_codec_badge.set_text(&format!(
                    "{} • {} • hw:{}{}",
                    stats.video_codec.as_deref().unwrap_or("—"),
                    stats.audio_codec.as_deref().unwrap_or("—"),
                    stats.hwdec_current.as_deref().unwrap_or("sw"),
                    buf_str,
                ));

                // Live stall / buffering / frame-drop diagnostics
                let speed_kbps = stats.cache_speed_bps.unwrap_or(0.0) / 1024.0;
                let speed_txt = if speed_kbps >= 1024.0 {
                    format!("{:.1} MB/s", speed_kbps / 1024.0)
                } else {
                    format!("{:.0} KB/s", speed_kbps)
                };
                let buf_secs = stats.cache_duration_secs.unwrap_or(0.0);
                let prev_pos = last_time_pos.get();
                let pos_advanced = (stats.time_pos - prev_pos).abs() > 0.01;
                last_time_pos.set(stats.time_pos);

                if pos_advanced {
                    frozen_ticks.set(0);
                    *reconnect_banner_msg.borrow_mut() = None;
                } else if !stats.paused {
                    frozen_ticks.set(frozen_ticks.get().saturating_add(1));
                } else {
                    frozen_ticks.set(0);
                }

                let drop_delta = stats.dropped_frames - last_dropped.get();
                last_dropped.set(stats.dropped_frames);

                let proxy_note = if st.proxy_enabled {
                    " (check VPN proxy / upstream server)"
                } else {
                    " (slow upstream server or network)"
                };

                if let Some(ref rmsg) = *reconnect_banner_msg.borrow() {
                    stall_banner.set_visible(true);
                    stall_spinner.set_spinning(true);
                    stall_title.set_text("Reconnecting Stream");
                    stall_detail.set_text(rmsg);
                } else if stats.paused_for_cache {
                    let pct = stats.cache_buffering_pct.unwrap_or(0.0);
                    stall_banner.set_visible(true);
                    stall_spinner.set_spinning(true);
                    stall_title.set_text(&format!("Buffering {:.0}%", pct));
                    stall_detail.set_text(&format!(
                        "Speed: {} • Buffer: {:.1}s{}",
                        speed_txt, buf_secs, proxy_note
                    ));
                } else if !stats.paused && frozen_ticks.get() >= 5 {
                    stall_banner.set_visible(true);
                    stall_spinner.set_spinning(true);
                    if stats.core_idle && stats.time_pos <= 0.01 {
                        stall_title.set_text("Connecting to Stream...");
                        stall_detail.set_text(&format!("Waiting for server response • {}", speed_txt));
                    } else if buf_secs < 0.5 && speed_kbps < 50.0 {
                        stall_title.set_text("Stream Stalled — No Data Received");
                        stall_detail.set_text(&format!(
                            "Speed: {} • Buffer: {:.1}s{}",
                            speed_txt, buf_secs, proxy_note
                        ));
                    } else {
                        stall_title.set_text("Playback Frozen");
                        stall_detail.set_text(&format!(
                            "Speed: {} • Buffer: {:.1}s • hw:{}",
                            speed_txt,
                            buf_secs,
                            stats.hwdec_current.as_deref().unwrap_or("sw")
                        ));
                    }
                } else if !stats.paused && drop_delta >= 15 {
                    stall_banner.set_visible(true);
                    stall_spinner.set_spinning(false);
                    stall_title.set_text("Dropping Video Frames");
                    stall_detail.set_text(&format!(
                        "Decoder overloaded (hw: {}) — try VA-API/NVDEC or 720p in Settings",
                        stats.hwdec_current.as_deref().unwrap_or("sw")
                    ));
                } else {
                    stall_banner.set_visible(false);
                    stall_spinner.set_spinning(false);
                }

                // Check mpv events (forwarding libmpv logs when verbose!) or system wake
                let woke = resume_flag.swap(false, Ordering::AcqRel);
                let unexpected_err = mpv.poll_unexpected_end_with_logs(|line| {
                    ctx.log_info(line);
                });
                if (unexpected_err.is_some() || woke) && st.auto_reconnect {
                    if let Some(ch) = current_channel.borrow().clone() {
                        let reason_str = unexpected_err
                            .as_deref()
                            .unwrap_or("System resumed from suspend");
                        let attempt_next = reconnect_policy.borrow().attempts + 1;
                        let max_r = reconnect_policy.borrow().max_retries;
                        if let Some(delay) = reconnect_policy.borrow_mut().next_delay() {
                            let rmsg = format!(
                                "{} — retry {}/{} in {}s...",
                                reason_str,
                                attempt_next,
                                max_r,
                                delay.as_secs()
                            );
                            *reconnect_banner_msg.borrow_mut() = Some(rmsg.clone());
                            ctx.log_info(&format!(
                                "Stream dropped ({}) — reconnecting {} in {}s",
                                reason_str,
                                ch.display_name,
                                delay.as_secs()
                            ));
                            let mpv_c = mpv.clone();
                            let st_c = st.clone();
                            let proxy_c = proxy.clone();
                            glib::timeout_add_local_once(delay, move || {
                                let _ = mpv_c.load_channel(&ch, &st_c, None, Some(&proxy_c));
                            });
                        } else {
                            *reconnect_banner_msg.borrow_mut() = Some(format!(
                                "Playback failed ({}) — max retries reached.",
                                reason_str
                            ));
                        }
                    }
                }
            }
            glib::ControlFlow::Continue
        });
    }

    // Initial data load
    refresh_all();

    // First-run legal notice (Mission & Guardrails)
    if !smoke_test && !ctx.settings_snapshot().legal_notice_accepted {
        let dialog = adw::AlertDialog::builder()
            .heading("Welcome to Couch")
            .body("Couch is a player for user-owned IPTV subscriptions (M3U/M3U8, Xtream Codes, XMLTV). It ships with zero bundled channels or playlists. Add your own sources in Menu → Settings.")
            .build();
        dialog.add_response("ok", "I Understand");
        dialog.set_default_response(Some("ok"));
        let ctx_c = ctx.clone();
        dialog.connect_response(None, move |_, _| {
            let mut s = ctx_c.settings_snapshot();
            s.legal_notice_accepted = true;
            ctx_c.update_settings(s);
        });
        dialog.present(Some(&window));
    }

    // R7: Optional resume last played channel on startup
    if !smoke_test && ctx.settings_snapshot().resume_last_channel {
        if let Some(last_id) = ctx.session_snapshot().last_channel_id {
            if let Some(ch) = visible_channels.borrow().iter().find(|c| c.id == last_id).cloned() {
                play_channel(ch);
            }
        }
    }

    // ---- Big Picture TV Mode Toggle & USB Xbox Controller Listener ----
    let big_picture_active = Rc::new(Cell::new(false));
    let gamepad_connected = Rc::new(Cell::new(false));
    {
        let window_bp = window.clone();
        let bp_hint_bar = bp_hint_bar.clone();
        let big_picture_active = big_picture_active.clone();
        let gamepad_connected = gamepad_connected.clone();
        let grid_view_bp = grid_view.clone();
        bp_top_btn.connect_toggled(move |btn| {
            let on = btn.is_active();
            big_picture_active.set(on);
            if on {
                window_bp.add_css_class("big-picture");
                window_bp.fullscreen();
                bp_hint_bar.set_visible(true);
                grid_view_bp.set_max_columns(4);
                grid_view_bp.grab_focus();
            } else {
                window_bp.remove_css_class("big-picture");
                window_bp.unfullscreen();
                bp_hint_bar.set_visible(gamepad_connected.get());
                grid_view_bp.set_max_columns(6);
            }
        });
    }
    if start_big_picture && !smoke_test {
        bp_top_btn.set_active(true);
    }

    let gamepad_stop = Arc::new(AtomicBool::new(false));
    if !smoke_test {
        let (gp_tx, gp_rx) = std::sync::mpsc::channel::<GamepadAction>();
        spawn_xbox_gamepad_listener(gp_tx, gamepad_stop.clone());

        let ctx_gp = ctx.clone();
        let mpv_gp = mpv.clone();
        let window_gp = window.clone();
        let root_stack_gp = root_stack.clone();
        let bp_btn_gp = bp_top_btn.clone();
        let bp_hint_bar_gp = bp_hint_bar.clone();
        let gamepad_status_lbl_gp = gamepad_status_lbl.clone();
        let gamepad_connected_gp = gamepad_connected.clone();
        let big_picture_active_gp = big_picture_active.clone();
        let selection_model_gp = selection_model.clone();
        let grid_store_gp = grid_store.clone();
        let grid_view_gp = grid_view.clone();
        let play_channel_gp = play_channel.clone();
        let toggle_rec_gp = toggle_record_active.clone();
        let finalize_rec_gp = finalize_mpv_rec.clone();
        let visible_channels_gp = visible_channels.clone();
        let current_channel_gp = current_channel.clone();
        let selected_category_gp = selected_category.clone();
        let refresh_all_gp = refresh_all.clone();
        let refresh_browse_gp = refresh_browse.clone();
        let cat_toggle_gp = cat_toggle_btn.clone();
        let sidebar_list_gp = sidebar_list.clone();
        let sidebar_scroll_gp = sidebar_scroll.clone();
        let osd_bar_gp = osd_bar.clone();
        let osd_visible_until_gp = osd_visible_until.clone();
        let osd_vol_scale_gp = osd_vol_scale.clone();
        let player_xb_hint_gp = player_xb_hint.clone();
        let gamepad_overlay_gp = gamepad_overlay.clone();
        let osd_buttons_gp = vec![
            osd_back_btn.clone(),
            osd_epg_btn.clone(),
            osd_rec_btn.clone(),
            osd_audio_btn.clone(),
            osd_sub_btn.clone(),
            osd_mute_btn.clone(),
            osd_fs_btn.clone(),
        ];
        let osd_focus_idx = Rc::new(Cell::new(1usize)); // defaults to EPG Guide button
        let osd_nav_active = Rc::new(Cell::new(false));
        let nav_tabs_gp = [
            tab_live.clone(),
            tab_series.clone(),
            tab_movies.clone(),
            tab_recordings.clone(),
        ];
        let active_tab_gp = active_tab.clone();
        let focus_in_categories = Rc::new(Cell::new(false));
        let cat_focus_idx = Rc::new(Cell::new(0i32));

        let highlight_sidebar_row = {
            let sidebar_list = sidebar_list_gp.clone();
            let sidebar_scroll = sidebar_scroll_gp.clone();
            move |target_idx: i32, active: bool| {
                let mut i = 0i32;
                while let Some(row) = sidebar_list.row_at_index(i) {
                    if active && i == target_idx {
                        row.add_css_class("bp-cat-focused");
                        row.grab_focus();
                        // Scroll sidebar smoothly to keep highlighted category in view
                        let vadj = sidebar_scroll.vadjustment();
                        let total_rows = {
                            let mut c = 0;
                            while sidebar_list.row_at_index(c).is_some() {
                                c += 1;
                            }
                            c.max(1) as f64
                        };
                        let approx_y = (i as f64 / total_rows) * vadj.upper();
                        let target_scroll = (approx_y - vadj.page_size() * 0.4)
                            .clamp(0.0, (vadj.upper() - vadj.page_size()).max(0.0));
                        vadj.set_value(target_scroll);
                    } else {
                        row.remove_css_class("bp-cat-focused");
                    }
                    i += 1;
                }
            }
        };

        glib::timeout_add_local(std::time::Duration::from_millis(25), move || {
            while let Ok(act) = gp_rx.try_recv() {
                // If an overlay (like EPG Guide) is open, route gamepad input straight to it!
                // Bind outside `if let` so the RefCell borrow is dropped BEFORE invoking the callback.
                let overlay_cb = gamepad_overlay_gp.borrow().clone();
                if let Some(cb) = overlay_cb {
                    if !matches!(act, GamepadAction::Connected | GamepadAction::Disconnected) {
                        cb(act);
                        continue;
                    }
                }

                let reveal_osd = || {
                    osd_bar_gp.set_visible(true);
                    let now = chrono::Utc::now().timestamp();
                    osd_visible_until_gp
                        .set(now + ctx_gp.settings_snapshot().osd_hide_secs.max(5) as i64);
                };

                let highlight_osd_btn = |idx: usize, active: bool| {
                    for (i, b) in osd_buttons_gp.iter().enumerate() {
                        if active && i == idx {
                            b.add_css_class("bp-cat-focused");
                            b.grab_focus();
                        } else {
                            b.remove_css_class("bp-cat-focused");
                        }
                    }
                };

                let in_player = root_stack_gp.visible_child_name().as_deref() == Some("player");
                match act {
                    GamepadAction::Connected => {
                        gamepad_connected_gp.set(true);
                        gamepad_status_lbl_gp.set_text("🎮 Xbox Controller Connected");
                        gamepad_status_lbl_gp.remove_css_class("dim-label");
                        gamepad_status_lbl_gp.add_css_class("gamepad-pill");
                        bp_hint_bar_gp.set_visible(true);
                        player_xb_hint_gp.set_visible(true);
                        ctx_gp.log_info("USB Xbox controller connected");
                    }
                    GamepadAction::Disconnected => {
                        gamepad_connected_gp.set(false);
                        gamepad_status_lbl_gp.set_text("🎮 No Controller");
                        gamepad_status_lbl_gp.remove_css_class("gamepad-pill");
                        gamepad_status_lbl_gp.add_css_class("dim-label");
                        bp_hint_bar_gp.set_visible(big_picture_active_gp.get());
                        player_xb_hint_gp.set_visible(big_picture_active_gp.get());
                        ctx_gp.log_info("USB Xbox controller disconnected");
                    }
                    GamepadAction::BigPicture => {
                        bp_btn_gp.set_active(!bp_btn_gp.is_active());
                    }
                    GamepadAction::Up | GamepadAction::Down | GamepadAction::Left | GamepadAction::Right => {
                        if in_player {
                            match act {
                                GamepadAction::Left | GamepadAction::Right => {
                                    reveal_osd();
                                    let len = osd_buttons_gp.len();
                                    let cur = osd_focus_idx.get();
                                    let next = if !osd_nav_active.get() {
                                        osd_nav_active.set(true);
                                        cur
                                    } else if act == GamepadAction::Left {
                                        (cur + len - 1) % len
                                    } else {
                                        (cur + 1) % len
                                    };
                                    osd_focus_idx.set(next);
                                    highlight_osd_btn(next, true);
                                }
                                GamepadAction::Up | GamepadAction::Down => {
                                    let delta = if act == GamepadAction::Up { 10.0 } else { -10.0 };
                                    let new_v = (osd_vol_scale_gp.value() + delta).clamp(0.0, 200.0);
                                    osd_vol_scale_gp.set_value(new_v);
                                    reveal_osd();
                                }
                                _ => {}
                            }
                        } else {
                            if focus_in_categories.get() {
                                // Navigate the left Categories sidebar
                                let mut row_count = 0i32;
                                while sidebar_list_gp.row_at_index(row_count).is_some() {
                                    row_count += 1;
                                }
                                if row_count > 0 {
                                    match act {
                                        GamepadAction::Up => {
                                            let next = (cat_focus_idx.get() - 1).max(0);
                                            cat_focus_idx.set(next);
                                            highlight_sidebar_row(next, true);
                                        }
                                        GamepadAction::Down => {
                                            let next = (cat_focus_idx.get() + 1).min(row_count - 1);
                                            cat_focus_idx.set(next);
                                            highlight_sidebar_row(next, true);
                                        }
                                        GamepadAction::Right => {
                                            // Activate focused category and jump right into the Channels Grid
                                            if let Some(row) = sidebar_list_gp.row_at_index(cat_focus_idx.get()) {
                                                if let Some(child) = row.child() {
                                                    if let Ok(btn) = child.clone().downcast::<gtk4::Button>() {
                                                        btn.emit_clicked();
                                                    } else if let Ok(bx) = child.downcast::<gtk4::Box>() {
                                                        if let Some(first_btn) = bx.first_child().and_then(|w| w.downcast::<gtk4::Button>().ok()) {
                                                            first_btn.emit_clicked();
                                                        }
                                                    }
                                                }
                                            }
                                            focus_in_categories.set(false);
                                            highlight_sidebar_row(-1, false);
                                            if grid_store_gp.n_items() > 0 {
                                                selection_model_gp.set_selected(0);
                                                grid_view_gp.scroll_to(
                                                    0,
                                                    gtk4::ListScrollFlags::FOCUS | gtk4::ListScrollFlags::SELECT,
                                                    None,
                                                );
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            } else {
                                // Navigate the Channels Grid; pressing Left from column 0 jumps into Categories!
                                let n = grid_store_gp.n_items();
                                let cols: u32 = if big_picture_active_gp.get() { 4 } else { 4 };
                                let cur = selection_model_gp.selected();
                                let cur_i = if cur == gtk4::INVALID_LIST_POSITION { 0 } else { cur };

                                if act == GamepadAction::Left && (n == 0 || cur_i % cols == 0) {
                                    cat_toggle_gp.set_active(true);
                                    focus_in_categories.set(true);
                                    highlight_sidebar_row(cat_focus_idx.get(), true);
                                } else if n > 0 {
                                    let next = match act {
                                        GamepadAction::Left => cur_i.saturating_sub(1),
                                        GamepadAction::Right => (cur_i + 1).min(n - 1),
                                        GamepadAction::Up => cur_i.saturating_sub(cols),
                                        GamepadAction::Down => (cur_i + cols).min(n - 1),
                                        _ => cur_i,
                                    };
                                    selection_model_gp.set_selected(next);
                                    grid_view_gp.scroll_to(
                                        next,
                                        gtk4::ListScrollFlags::FOCUS | gtk4::ListScrollFlags::SELECT,
                                        None,
                                    );
                                }
                            }
                        }
                    }
                    GamepadAction::Select => {
                        if in_player {
                            if osd_bar_gp.is_visible() && osd_nav_active.get() {
                                let idx = osd_focus_idx.get();
                                if let Some(btn) = osd_buttons_gp.get(idx) {
                                    btn.emit_clicked();
                                }
                                reveal_osd();
                            } else {
                                mpv_gp.toggle_pause();
                                reveal_osd();
                            }
                        } else if focus_in_categories.get() {
                            // Select the highlighted category and move focus into its channels
                            if let Some(row) = sidebar_list_gp.row_at_index(cat_focus_idx.get()) {
                                if let Some(child) = row.child() {
                                    if let Ok(btn) = child.clone().downcast::<gtk4::Button>() {
                                        btn.emit_clicked();
                                    } else if let Ok(bx) = child.downcast::<gtk4::Box>() {
                                        if let Some(first_btn) = bx.first_child().and_then(|w| w.downcast::<gtk4::Button>().ok()) {
                                            first_btn.emit_clicked();
                                        }
                                    }
                                }
                            }
                            focus_in_categories.set(false);
                            highlight_sidebar_row(-1, false);
                            if grid_store_gp.n_items() > 0 {
                                selection_model_gp.set_selected(0);
                                grid_view_gp.scroll_to(
                                    0,
                                    gtk4::ListScrollFlags::FOCUS | gtk4::ListScrollFlags::SELECT,
                                    None,
                                );
                            }
                        } else {
                            let pos = selection_model_gp.selected();
                            let idx = if pos == gtk4::INVALID_LIST_POSITION { 0 } else { pos };
                            if let Some(ch) = grid_store_gp
                                .item(idx)
                                .and_then(|o| o.downcast::<ChannelItem>().ok())
                                .and_then(|ci| ci.channel())
                            {
                                play_channel_gp(ch);
                            }
                        }
                    }
                    GamepadAction::Back => {
                        if in_player {
                            osd_nav_active.set(false);
                            highlight_osd_btn(0, false);
                            finalize_rec_gp();
                            mpv_gp.stop();
                            root_stack_gp.set_visible_child_name("browse");
                            if !big_picture_active_gp.get() {
                                window_gp.unfullscreen();
                            }
                            if ctx_gp.recorder.active_count() == 0 {
                                ctx_gp.inhibitor.release();
                            }
                        } else if focus_in_categories.get() {
                            focus_in_categories.set(false);
                            highlight_sidebar_row(-1, false);
                            grid_view_gp.grab_focus();
                        } else if selected_category_gp.borrow().is_some() {
                            *selected_category_gp.borrow_mut() = None;
                            refresh_browse_gp();
                        } else if big_picture_active_gp.get() {
                            bp_btn_gp.set_active(false);
                        }
                    }
                    GamepadAction::Guide => {
                        let init_cat = current_channel_gp
                            .borrow()
                            .as_ref()
                            .map(|c| c.display_group.clone())
                            .or_else(|| selected_category_gp.borrow().clone());
                        epg_view::open_epg_guide(
                            &window_gp,
                            ctx_gp.clone(),
                            init_cat,
                            play_channel_gp.clone(),
                            refresh_all_gp.clone(),
                            Some(gamepad_overlay_gp.clone()),
                        );
                    }
                    GamepadAction::ActionY => {
                        if in_player {
                            toggle_rec_gp();
                            reveal_osd();
                        } else {
                            let pos = selection_model_gp.selected();
                            if pos != gtk4::INVALID_LIST_POSITION {
                                if let Some(ch) = grid_store_gp
                                    .item(pos)
                                    .and_then(|o| o.downcast::<ChannelItem>().ok())
                                    .and_then(|ci| ci.channel())
                                {
                                    let _ = ctx_gp.db.set_channel_favorite(&ch.url, !ch.favorite);
                                    refresh_all_gp();
                                }
                            }
                        }
                    }
                    GamepadAction::PrevTab | GamepadAction::NextTab => {
                        if in_player {
                            let list = visible_channels_gp.borrow().clone();
                            if let Some(cur) = current_channel_gp.borrow().clone() {
                                if let Some(idx) = list.iter().position(|c| c.id == cur.id) {
                                    let next_idx = if act == GamepadAction::PrevTab {
                                        (idx + list.len() - 1) % list.len()
                                    } else {
                                        (idx + 1) % list.len()
                                    };
                                    play_channel_gp(list[next_idx].clone());
                                }
                            }
                        } else {
                            let cur_idx = match active_tab_gp.get() {
                                ActiveTab::Live => 0,
                                ActiveTab::Series => 1,
                                ActiveTab::Movies => 2,
                                ActiveTab::Recordings | ActiveTab::Search => 3,
                            };
                            let next_idx = if act == GamepadAction::PrevTab {
                                (cur_idx + nav_tabs_gp.len() - 1) % nav_tabs_gp.len()
                            } else {
                                (cur_idx + 1) % nav_tabs_gp.len()
                            };
                            nav_tabs_gp[next_idx].emit_clicked();
                        }
                    }
                    GamepadAction::ToggleInfo => {
                        if in_player {
                            let vis = !osd_bar_gp.is_visible();
                            osd_bar_gp.set_visible(vis);
                            if vis {
                                osd_nav_active.set(true);
                                highlight_osd_btn(osd_focus_idx.get(), true);
                                reveal_osd();
                            } else {
                                osd_nav_active.set(false);
                                highlight_osd_btn(0, false);
                            }
                        } else {
                            // Jump straight into/out of Categories sidebar with the View button
                            let entering = !focus_in_categories.get();
                            if entering {
                                cat_toggle_gp.set_active(true);
                                focus_in_categories.set(true);
                                highlight_sidebar_row(cat_focus_idx.get(), true);
                            } else {
                                focus_in_categories.set(false);
                                highlight_sidebar_row(-1, false);
                                grid_view_gp.grab_focus();
                            }
                        }
                    }
                    GamepadAction::VolumeDown | GamepadAction::VolumeUp => {
                        if in_player {
                            let delta = if act == GamepadAction::VolumeUp { 10.0 } else { -10.0 };
                            let new_v = (osd_vol_scale_gp.value() + delta).clamp(0.0, 200.0);
                            osd_vol_scale_gp.set_value(new_v);
                            osd_bar_gp.set_visible(true);
                            let now = chrono::Utc::now().timestamp();
                            osd_visible_until_gp
                                .set(now + ctx_gp.settings_snapshot().osd_hide_secs as i64);
                        }
                    }
                }
            }
            glib::ControlFlow::Continue
        });
    }

    // Stop active recordings & release inhibitor cleanly on window close
    {
        let ctx = ctx.clone();
        let mpv = mpv.clone();
        let finalize_mpv_rec = finalize_mpv_rec.clone();
        let gamepad_stop = gamepad_stop.clone();
        window.connect_close_request(move |_| {
            gamepad_stop.store(true, Ordering::Release);
            finalize_mpv_rec();
            mpv.stop();
            ctx.recorder.stop_all(&ctx.db);
            ctx.inhibitor.release();
            glib::Propagation::Proceed
        });
    }

    window.present();

    // Section 6.5: Headless/Automated Smoke Test (`couch --smoke-test`)
    if smoke_test {
        let app_c = app.clone();
        let grid_count = grid_store.n_items();
        let mpv_c = mpv.clone();
        let _ = mpv_c.load_test_pattern();
        glib::timeout_add_local_once(std::time::Duration::from_millis(600), move || {
            let ver = mpv_c
                .get_property_string("mpv-version")
                .unwrap_or_else(|| "unknown".into());
            println!(
                "SMOKE_TEST_OK channels_loaded={} mpv_version=\"{}\"",
                grid_count, ver
            );
            mpv_c.stop();
            app_c.quit();
        });
    }
}

fn make_pill_tab(label: &str, active: bool) -> gtk4::Button {
    let btn = gtk4::Button::with_label(label);
    btn.add_css_class("pill-tab");
    btn.add_css_class("flat");
    if active {
        btn.add_css_class("active-pill");
    }
    btn
}
