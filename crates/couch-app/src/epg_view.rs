//! EPG Guide View (R5):
//! Clean, TV-grade timeline grid with aligned channel column, wide readable program cards
//! (scaled by duration), live progress indicator, time-window stepping (`◀ -3h` / `Now` / `+3h ▶`),
//! search filter, `Enter` to play, and `R` to schedule a recording.

use crate::state::AppContext;
use couch_core::epg::EpgMatcher;
use couch_core::gamepad::GamepadAction;
use couch_core::models::{Channel, ContentKind, EpgProgram};
use gtk4::gdk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const WINDOW_HOURS: i64 = 4;
const STEP_HOURS: i64 = 3;

pub type GamepadOverlaySlot = Rc<RefCell<Option<Rc<dyn Fn(GamepadAction)>>>>;

pub fn open_epg_guide(
    parent: &adw::ApplicationWindow,
    ctx: AppContext,
    initial_category: Option<String>,
    on_play: Rc<dyn Fn(Channel)>,
    on_scheduled: Rc<dyn Fn()>,
    gamepad_overlay: Option<GamepadOverlaySlot>,
) {
    let win = adw::Window::builder()
        .transient_for(parent)
        .modal(false)
        .title("EPG Guide")
        .default_width(1240)
        .default_height(760)
        .build();

    let header = adw::HeaderBar::new();

    // Time navigation controls: ◀ -3h | Now | +3h ▶ + current window range label
    let nav_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let prev_btn = gtk4::Button::with_label("◀ -3h");
    let now_btn = gtk4::Button::with_label("Now");
    now_btn.add_css_class("suggested-action");
    let next_btn = gtk4::Button::with_label("+3h ▶");
    let range_lbl = gtk4::Label::builder()
        .css_classes(["heading"])
        .margin_start(8)
        .build();
    nav_box.append(&prev_btn);
    nav_box.append(&now_btn);
    nav_box.append(&next_btn);
    // Load all enabled Live channels & categories so user can browse any category from the EPG
    let all_live_channels: Vec<Channel> = ctx
        .db
        .list_channels(false)
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.content_kind == ContentKind::Live)
        .collect();
    let live_cats = ctx
        .db
        .list_categories_for_kind(false, Some(ContentKind::Live))
        .unwrap_or_default();

    let mut cat_labels: Vec<String> = Vec::with_capacity(live_cats.len() + 1);
    cat_labels.push("All Categories".to_string());
    let mut cat_names: Vec<Option<String>> = Vec::with_capacity(live_cats.len() + 1);
    cat_names.push(None);
    for c in &live_cats {
        cat_labels.push(format!("{} ({})", c.name, c.channel_count));
        cat_names.push(Some(c.name.clone()));
    }
    let initial_idx = initial_category
        .as_deref()
        .and_then(|init| cat_names.iter().position(|n| n.as_deref() == Some(init)))
        .unwrap_or(0);
    let selected_cat: Rc<RefCell<Option<String>>> =
        Rc::new(RefCell::new(cat_names.get(initial_idx).cloned().flatten()));

    let cat_label_refs: Vec<&str> = cat_labels.iter().map(String::as_str).collect();
    let cat_dropdown = gtk4::DropDown::from_strings(&cat_label_refs);
    cat_dropdown.set_selected(initial_idx as u32);
    cat_dropdown.set_tooltip_text(Some("Switch EPG Category"));
    nav_box.append(&cat_dropdown);
    nav_box.append(&range_lbl);
    header.pack_start(&nav_box);

    let search_entry = gtk4::SearchEntry::builder()
        .placeholder_text("Filter channels or shows...")
        .width_chars(22)
        .build();
    header.set_title_widget(Some(&search_entry));

    let status_lbl = gtk4::Label::new(Some("Enter: Watch  •  R: Schedule DVR"));
    status_lbl.add_css_class("dim-label");
    header.pack_end(&status_lbl);

    let epg_chans = ctx.db.list_epg_channels().unwrap_or_default();
    let matcher = Rc::new(EpgMatcher::new(&epg_chans));
    let channels_rc = Rc::new(all_live_channels);
    let offset_hours = Rc::new(Cell::new(0i64));
    let focused_row_idx = Rc::new(Cell::new(0usize));
    let rendered_rows: Rc<RefCell<Vec<(Channel, Option<EpgProgram>, gtk4::Box)>>> =
        Rc::new(RefCell::new(Vec::new()));

    let rows_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    rows_box.set_margin_top(12);
    rows_box.set_margin_bottom(12);
    rows_box.set_margin_start(14);
    rows_box.set_margin_end(14);

    let scroller = gtk4::ScrolledWindow::builder()
        .vexpand(true)
        .hexpand(true)
        .child(&rows_box)
        .build();

    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&header);
    tv.set_content(Some(&scroller));
    win.set_content(Some(&tv));

    let render_grid: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let matcher = matcher.clone();
        let channels_rc = channels_rc.clone();
        let selected_cat = selected_cat.clone();
        let offset_hours = offset_hours.clone();
        let focused_row_idx = focused_row_idx.clone();
        let rendered_rows = rendered_rows.clone();
        let rows_box = rows_box.clone();
        let range_lbl = range_lbl.clone();
        let search_entry = search_entry.clone();
        let status_lbl = status_lbl.clone();
        let on_play = on_play.clone();
        let on_scheduled = on_scheduled.clone();
        let win = win.clone();

        Rc::new(move || {
            while let Some(c) = rows_box.first_child() {
                rows_box.remove(&c);
            }
            rendered_rows.borrow_mut().clear();
            focused_row_idx.set(0);

            let now = chrono::Utc::now().timestamp();
            let win_start = now + offset_hours.get() * 3600;
            let win_end = win_start + WINDOW_HOURS * 3600;

            let fmt_time = |ts: i64| -> String {
                chrono::DateTime::from_timestamp(ts, 0)
                    .map(|dt| dt.with_timezone(&chrono::Local).format("%H:%M").to_string())
                    .unwrap_or_default()
            };
            range_lbl.set_text(&format!("{} – {}", fmt_time(win_start), fmt_time(win_end)));

            let q = search_entry.text().trim().to_lowercase();
            let active_cat = selected_cat.borrow().clone();
            let mut rendered = 0usize;

            for ch in channels_rc.iter() {
                if rendered >= 80 {
                    break;
                }

                if let Some(ref cat) = active_cat {
                    if &ch.display_group != cat {
                        continue;
                    }
                }

                let progs: Vec<EpgProgram> = matcher
                    .match_channel(ch)
                    .and_then(|eid| {
                        ctx.db
                            .get_epg_programs_for_channel(&eid, win_start, win_end)
                            .ok()
                    })
                    .unwrap_or_default();

                // Apply search filter against channel name OR any visible program title
                if !q.is_empty() {
                    let ch_match = ch.display_name.to_lowercase().contains(&q);
                    let prog_match = progs.iter().any(|p| p.title.to_lowercase().contains(&q));
                    if !ch_match && !prog_match {
                        continue;
                    }
                }

                // Skip channels with no EPG in this window if user hasn't searched (keeps guide clean)
                if progs.is_empty() && q.is_empty() {
                    continue;
                }

                rendered += 1;

                let row_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
                row_box.set_hexpand(true);
                if rendered == 1 {
                    row_box.add_css_class("bp-cat-focused");
                }
                let first_prog_for_dvr = progs.first().cloned();
                rendered_rows
                    .borrow_mut()
                    .push((ch.clone(), first_prog_for_dvr, row_box.clone()));

                // Fixed-width aligned channel button (230px)
                let ch_lbl = gtk4::Label::builder()
                    .label(&ch.display_name)
                    .xalign(0.0)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .max_width_chars(24)
                    .css_classes(["heading"])
                    .build();
                let ch_btn = gtk4::Button::builder()
                    .child(&ch_lbl)
                    .width_request(230)
                    .height_request(68)
                    .tooltip_text(&format!("Watch {}", ch.display_name))
                    .build();
                ch_btn.add_css_class("flat");
                {
                    let on_play = on_play.clone();
                    let ch_clone = ch.clone();
                    let win_clone = win.clone();
                    ch_btn.connect_clicked(move |_| {
                        on_play(ch_clone.clone());
                        win_clone.close();
                    });
                }
                row_box.append(&ch_btn);

                // Vertical red "now" indicator when viewing current window
                if offset_hours.get() == 0 {
                    let now_bar = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
                    now_bar.add_css_class("epg-now-line");
                    row_box.append(&now_bar);
                }

                let timeline_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
                timeline_box.set_hexpand(true);

                if progs.is_empty() {
                    let empty = gtk4::Label::new(Some("No EPG data in this time window"));
                    empty.add_css_class("dim-label");
                    empty.set_margin_start(10);
                    timeline_box.append(&empty);
                } else {
                    for prog in progs {
                        let is_now = prog.start_ts <= now && prog.end_ts >= now;
                        let dur_mins = ((prog.end_ts - prog.start_ts).max(15) / 60) as i32;
                        // Generous readable card width proportional to duration (210px to 420px)
                        let card_w = (dur_mins * 4).clamp(210, 420);

                        let card_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
                        card_box.set_valign(gtk4::Align::Center);

                        let title_lbl = gtk4::Label::builder()
                            .label(&prog.title)
                            .xalign(0.0)
                            .ellipsize(gtk4::pango::EllipsizeMode::End)
                            .css_classes(["heading"])
                            .build();

                        let time_str = format!(
                            "{} – {}{}",
                            fmt_time(prog.start_ts),
                            fmt_time(prog.end_ts),
                            if is_now { "  •  LIVE" } else { "" }
                        );
                        let time_lbl = gtk4::Label::builder()
                            .label(&time_str)
                            .xalign(0.0)
                            .css_classes(["dim-label"])
                            .build();

                        card_box.append(&title_lbl);
                        card_box.append(&time_lbl);

                        if is_now {
                            let total = (prog.end_ts - prog.start_ts).max(1) as f64;
                            let elapsed = (now - prog.start_ts).max(0) as f64;
                            let pbar = gtk4::ProgressBar::new();
                            pbar.set_fraction((elapsed / total).clamp(0.0, 1.0));
                            card_box.append(&pbar);
                        }

                        let mut tooltip = format!("{}\n{}", prog.title, time_str);
                        if let Some(ref desc) = prog.description {
                            if !desc.trim().is_empty() {
                                tooltip.push_str("\n\n");
                                tooltip.push_str(desc.trim());
                            }
                        }

                        let btn = gtk4::Button::builder()
                            .child(&card_box)
                            .width_request(card_w)
                            .height_request(68)
                            .tooltip_text(&tooltip)
                            .build();
                        btn.add_css_class("epg-prog-card");
                        if is_now {
                            btn.add_css_class("epg-prog-now");
                        }

                        // Click / Enter plays channel
                        {
                            let on_play = on_play.clone();
                            let ch_clone = ch.clone();
                            let win_clone = win.clone();
                            btn.connect_clicked(move |_| {
                                on_play(ch_clone.clone());
                                win_clone.close();
                            });
                        }

                        // Press 'R' on focused program card to schedule DVR recording
                        {
                            let key_ctrl = gtk4::EventControllerKey::new();
                            let ctx = ctx.clone();
                            let ch_clone = ch.clone();
                            let prog_clone = prog.clone();
                            let status_lbl = status_lbl.clone();
                            let on_scheduled = on_scheduled.clone();
                            key_ctrl.connect_key_pressed(move |_, key, _, _| {
                                if key == gdk::Key::r || key == gdk::Key::R {
                                    let settings = ctx.settings_snapshot();
                                    match ctx.recorder.schedule_recording(
                                        &ctx.db,
                                        &settings,
                                        &ch_clone.id,
                                        &ch_clone.display_name,
                                        &ch_clone.url,
                                        &prog_clone.title,
                                        prog_clone.start_ts,
                                        prog_clone.end_ts,
                                    ) {
                                        Ok(_) => {
                                            status_lbl.set_text(&format!(
                                                "Scheduled DVR: {} ({})",
                                                prog_clone.title, ch_clone.display_name
                                            ));
                                            on_scheduled();
                                        }
                                        Err(e) => {
                                            status_lbl.set_text(&format!("Schedule failed: {}", e));
                                        }
                                    }
                                    return gtk4::glib::Propagation::Stop;
                                }
                                gtk4::glib::Propagation::Proceed
                            });
                            btn.add_controller(key_ctrl);
                        }

                        timeline_box.append(&btn);
                    }
                }

                let row_scroll = gtk4::ScrolledWindow::builder()
                    .vscrollbar_policy(gtk4::PolicyType::Never)
                    .hscrollbar_policy(gtk4::PolicyType::Automatic)
                    .hexpand(true)
                    .child(&timeline_box)
                    .build();
                row_box.append(&row_scroll);
                rows_box.append(&row_box);
            }

            if rendered == 0 {
                let empty = gtk4::Label::builder()
                    .label("No EPG programs found for this time window. Try Reload EPG in Settings → EPG.")
                    .margin_top(40)
                    .css_classes(["dim-label"])
                    .build();
                rows_box.append(&empty);
            }
        })
    };

    render_grid();

    // Wire time navigation & search
    {
        let off = offset_hours.clone();
        let render = render_grid.clone();
        prev_btn.connect_clicked(move |_| {
            off.set((off.get() - STEP_HOURS).max(-12));
            render();
        });
    }
    {
        let off = offset_hours.clone();
        let render = render_grid.clone();
        now_btn.connect_clicked(move |_| {
            off.set(0);
            render();
        });
    }
    {
        let off = offset_hours.clone();
        let render = render_grid.clone();
        next_btn.connect_clicked(move |_| {
            off.set((off.get() + STEP_HOURS).min(48));
            render();
        });
    }
    {
        let render = render_grid.clone();
        search_entry.connect_search_changed(move |_| render());
    }
    {
        let cat_names = Rc::new(cat_names);
        let selected_cat = selected_cat.clone();
        let render = render_grid.clone();
        cat_dropdown.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            *selected_cat.borrow_mut() = cat_names.get(idx).cloned().flatten();
            render();
        });
    }

    // Wire Xbox controller handler while EPG Guide is open
    if let Some(slot) = gamepad_overlay {
        let win_gp = win.clone();
        let slot_close = slot.clone();
        win.connect_close_request(move |_| {
            if let Ok(mut g) = slot_close.try_borrow_mut() {
                *g = None;
            }
            gtk4::glib::Propagation::Proceed
        });

        let rendered_rows_gp = rendered_rows.clone();
        let focused_idx_gp = focused_row_idx.clone();
        let scroller_gp = scroller.clone();
        let prev_btn_gp = prev_btn.clone();
        let next_btn_gp = next_btn.clone();
        let cat_dropdown_gp = cat_dropdown.clone();
        let cat_count = cat_labels.len() as u32;
        let on_play_gp = on_play.clone();
        let on_sched_gp = on_scheduled.clone();
        let ctx_gp = ctx.clone();
        let status_lbl_gp = status_lbl.clone();
        let slot_for_close = slot.clone();

        let handler: Rc<dyn Fn(GamepadAction)> = Rc::new(move |act| {
            match act {
                GamepadAction::Up | GamepadAction::Down => {
                    let rows = rendered_rows_gp.borrow();
                    if rows.is_empty() {
                        return;
                    }
                    let cur = focused_idx_gp.get().min(rows.len() - 1);
                    let next = if act == GamepadAction::Up {
                        cur.saturating_sub(1)
                    } else {
                        (cur + 1).min(rows.len() - 1)
                    };
                    rows[cur].2.remove_css_class("bp-cat-focused");
                    rows[next].2.add_css_class("bp-cat-focused");
                    focused_idx_gp.set(next);
                    let vadj = scroller_gp.vadjustment();
                    let approx_y = (next as f64 / rows.len().max(1) as f64) * vadj.upper();
                    let target = (approx_y - vadj.page_size() * 0.4)
                        .clamp(0.0, (vadj.upper() - vadj.page_size()).max(0.0));
                    vadj.set_value(target);
                }
                GamepadAction::Left => prev_btn_gp.emit_clicked(),
                GamepadAction::Right => next_btn_gp.emit_clicked(),
                GamepadAction::PrevTab => {
                    if cat_count > 0 {
                        let cur = cat_dropdown_gp.selected();
                        let next = if cur == 0 { cat_count - 1 } else { cur - 1 };
                        cat_dropdown_gp.set_selected(next);
                    }
                }
                GamepadAction::NextTab => {
                    if cat_count > 0 {
                        let cur = cat_dropdown_gp.selected();
                        cat_dropdown_gp.set_selected((cur + 1) % cat_count);
                    }
                }
                GamepadAction::Select => {
                    let ch_opt = {
                        let rows = rendered_rows_gp.borrow();
                        rows.get(focused_idx_gp.get()).map(|r| r.0.clone())
                    };
                    if let Some(ch) = ch_opt {
                        if let Ok(mut g) = slot_for_close.try_borrow_mut() {
                            *g = None;
                        }
                        on_play_gp(ch);
                        win_gp.close();
                    }
                }
                GamepadAction::ActionY => {
                    let item = {
                        let rows = rendered_rows_gp.borrow();
                        rows.get(focused_idx_gp.get())
                            .map(|r| (r.0.clone(), r.1.clone()))
                    };
                    if let Some((ch, Some(prog))) = item {
                        let st = ctx_gp.settings_snapshot();
                        match ctx_gp.recorder.schedule_recording(
                            &ctx_gp.db,
                            &st,
                            &ch.id,
                            &ch.display_name,
                            &ch.url,
                            &prog.title,
                            prog.start_ts,
                            prog.end_ts,
                        ) {
                            Ok(_) => {
                                status_lbl_gp.set_text(&format!(
                                    "Scheduled DVR: {} ({})",
                                    prog.title, ch.display_name
                                ));
                                on_sched_gp();
                            }
                            Err(e) => {
                                status_lbl_gp.set_text(&format!("Schedule failed: {}", e));
                            }
                        }
                    }
                }
                GamepadAction::Back | GamepadAction::Guide => {
                    if let Ok(mut g) = slot_for_close.try_borrow_mut() {
                        *g = None;
                    }
                    win_gp.close();
                }
                _ => {}
            }
        });
        *slot.borrow_mut() = Some(handler);
    }

    // Escape closes EPG window
    let esc_ctrl = gtk4::EventControllerKey::new();
    let win_weak = win.downgrade();
    esc_ctrl.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            if let Some(w) = win_weak.upgrade() {
                w.close();
            }
            return gtk4::glib::Propagation::Stop;
        }
        gtk4::glib::Propagation::Proceed
    });
    win.add_controller(esc_ctrl);

    win.present();
}
