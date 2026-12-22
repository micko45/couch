//! Channel & Category Manager (R4):
//! - Bulk enable/disable categories, pin/unpin, create custom local groups
//! - Bulk select/hide/unhide channels, rename, move to custom group, override EPG ID

use crate::state::AppContext;
use couch_core::models::Channel;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

pub fn open_channel_manager(
    parent: &adw::ApplicationWindow,
    ctx: AppContext,
    on_changed: Rc<dyn Fn()>,
) {
    let win = adw::Window::builder()
        .transient_for(parent)
        .modal(true)
        .title("Channel & Category Manager")
        .default_width(960)
        .default_height(660)
        .build();

    let header = adw::HeaderBar::new();
    let stack = adw::ViewStack::new();
    let switcher = adw::ViewSwitcher::builder()
        .stack(&stack)
        .policy(adw::ViewSwitcherPolicy::Wide)
        .build();
    header.set_title_widget(Some(&switcher));

    // ---- Page 1: Categories ----
    let cat_page = build_categories_page(&ctx, on_changed.clone());
    stack.add_titled_with_icon(&cat_page, Some("categories"), "Categories", "folder-symbolic");

    // ---- Page 2: Channels (Bulk Editing) ----
    let ch_page = build_channels_page(&win, &ctx, on_changed.clone());
    stack.add_titled_with_icon(&ch_page, Some("channels"), "Channels", "tv-symbolic");

    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&header);
    tv.set_content(Some(&stack));
    win.set_content(Some(&tv));
    win.present();
}

fn build_categories_page(ctx: &AppContext, on_changed: Rc<dyn Fn()>) -> gtk4::Box {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(16);
    root.set_margin_end(16);

    // Top actions: Create custom group + Enable All / Disable All
    let top_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let new_entry = gtk4::Entry::builder()
        .placeholder_text("New custom category name...")
        .hexpand(true)
        .build();
    let add_btn = gtk4::Button::with_label("Create Group");
    add_btn.add_css_class("suggested-action");
    let enable_all_btn = gtk4::Button::with_label("Enable All");
    let disable_all_btn = gtk4::Button::with_label("Disable All");
    top_bar.append(&new_entry);
    top_bar.append(&add_btn);
    top_bar.append(&enable_all_btn);
    top_bar.append(&disable_all_btn);
    root.append(&top_bar);

    let list_box = gtk4::ListBox::new();
    list_box.add_css_class("boxed-list");
    list_box.set_selection_mode(gtk4::SelectionMode::None);

    let scroller = gtk4::ScrolledWindow::builder()
        .vexpand(true)
        .child(&list_box)
        .build();
    root.append(&scroller);

    let populate: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let list_box = list_box.clone();
        let on_changed = on_changed.clone();
        Rc::new(move || {
            while let Some(child) = list_box.first_child() {
                list_box.remove(&child);
            }
            let cats = ctx.db.list_categories(true).unwrap_or_default();
            for cat in cats {
                let row = adw::ActionRow::builder()
                    .title(&cat.name)
                    .subtitle(&format!(
                        "{} channels{}",
                        cat.channel_count,
                        if cat.is_custom { " • Custom Group" } else { "" }
                    ))
                    .build();

                let pin_btn = gtk4::ToggleButton::builder()
                    .icon_name("view-pin-symbolic")
                    .active(cat.pinned)
                    .valign(gtk4::Align::Center)
                    .tooltip_text("Pin category to top")
                    .build();
                {
                    let ctx = ctx.clone();
                    let name = cat.name.clone();
                    let on_changed = on_changed.clone();
                    pin_btn.connect_toggled(move |b| {
                        let _ = ctx.db.set_category_pinned(&name, b.is_active());
                        on_changed();
                    });
                }

                let sw = gtk4::Switch::builder()
                    .active(cat.enabled)
                    .valign(gtk4::Align::Center)
                    .build();
                {
                    let ctx = ctx.clone();
                    let name = cat.name.clone();
                    let on_changed = on_changed.clone();
                    sw.connect_state_set(move |_, active| {
                        let _ = ctx.db.set_category_enabled(&name, active);
                        on_changed();
                        gtk4::glib::Propagation::Proceed
                    });
                }

                row.add_suffix(&pin_btn);
                row.add_suffix(&sw);
                list_box.append(&row);
            }
        })
    };

    populate();

    {
        let ctx = ctx.clone();
        let entry = new_entry.clone();
        let populate = populate.clone();
        let on_changed = on_changed.clone();
        add_btn.connect_clicked(move |_| {
            let name = entry.text().trim().to_string();
            if !name.is_empty() {
                let _ = ctx.db.create_custom_category(&name);
                entry.set_text("");
                populate();
                on_changed();
            }
        });
    }

    {
        let ctx = ctx.clone();
        let populate = populate.clone();
        let on_changed = on_changed.clone();
        enable_all_btn.connect_clicked(move |_| {
            for cat in ctx.db.list_categories(true).unwrap_or_default() {
                let _ = ctx.db.set_category_enabled(&cat.name, true);
            }
            populate();
            on_changed();
        });
    }

    {
        let ctx = ctx.clone();
        let populate = populate.clone();
        let on_changed = on_changed.clone();
        disable_all_btn.connect_clicked(move |_| {
            for cat in ctx.db.list_categories(true).unwrap_or_default() {
                let _ = ctx.db.set_category_enabled(&cat.name, false);
            }
            populate();
            on_changed();
        });
    }

    root
}

fn build_channels_page(
    parent: &adw::Window,
    ctx: &AppContext,
    on_changed: Rc<dyn Fn()>,
) -> gtk4::Box {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(16);
    root.set_margin_end(16);

    let selected_urls: Rc<RefCell<HashSet<String>>> = Rc::new(RefCell::new(HashSet::new()));

    let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let search = gtk4::SearchEntry::builder()
        .placeholder_text("Filter channels by name or group...")
        .hexpand(true)
        .build();
    let hide_sel_btn = gtk4::Button::with_label("Hide Selected");
    let unhide_sel_btn = gtk4::Button::with_label("Unhide Selected");
    bar.append(&search);
    bar.append(&hide_sel_btn);
    bar.append(&unhide_sel_btn);
    root.append(&bar);

    let list_box = gtk4::ListBox::new();
    list_box.add_css_class("boxed-list");
    list_box.set_selection_mode(gtk4::SelectionMode::None);

    let scroller = gtk4::ScrolledWindow::builder()
        .vexpand(true)
        .child(&list_box)
        .build();
    root.append(&scroller);

    let populate: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let list_box = list_box.clone();
        let search = search.clone();
        let selected_urls = selected_urls.clone();
        let on_changed = on_changed.clone();
        let parent = parent.clone();

        Rc::new(move || {
            while let Some(child) = list_box.first_child() {
                list_box.remove(&child);
            }
            let q = search.text().to_lowercase();
            let channels = ctx.db.list_channels(true).unwrap_or_default();
            // Cap rendered rows in bulk editor to 250 matches for instant responsiveness
            for ch in channels
                .into_iter()
                .filter(|c| {
                    q.is_empty()
                        || c.display_name.to_lowercase().contains(&q)
                        || c.display_group.to_lowercase().contains(&q)
                })
                .take(250)
            {
                let row = adw::ActionRow::builder()
                    .title(&ch.display_name)
                    .subtitle(&format!(
                        "{}{}",
                        ch.display_group,
                        if ch.hidden { " • HIDDEN" } else { "" }
                    ))
                    .build();

                let chk = gtk4::CheckButton::new();
                chk.set_active(selected_urls.borrow().contains(&ch.url));
                {
                    let sel = selected_urls.clone();
                    let url = ch.url.clone();
                    chk.connect_toggled(move |b| {
                        let mut s = sel.borrow_mut();
                        if b.is_active() {
                            s.insert(url.clone());
                        } else {
                            s.remove(&url);
                        }
                    });
                }
                row.add_prefix(&chk);

                let edit_btn = gtk4::Button::builder()
                    .icon_name("document-edit-symbolic")
                    .valign(gtk4::Align::Center)
                    .tooltip_text("Rename / Move / Override EPG ID")
                    .build();
                {
                    let parent = parent.clone();
                    let ctx = ctx.clone();
                    let ch_clone = ch.clone();
                    let on_changed = on_changed.clone();
                    edit_btn.connect_clicked(move |_| {
                        open_edit_channel_dialog(&parent, ctx.clone(), ch_clone.clone(), on_changed.clone());
                    });
                }

                let hide_sw = gtk4::Switch::builder()
                    .active(!ch.hidden)
                    .valign(gtk4::Align::Center)
                    .tooltip_text("Visible")
                    .build();
                {
                    let ctx = ctx.clone();
                    let url = ch.url.clone();
                    let on_changed = on_changed.clone();
                    hide_sw.connect_state_set(move |_, visible| {
                        let _ = ctx.db.set_channel_hidden(&url, !visible);
                        on_changed();
                        gtk4::glib::Propagation::Proceed
                    });
                }

                row.add_suffix(&edit_btn);
                row.add_suffix(&hide_sw);
                list_box.append(&row);
            }
        })
    };

    populate();

    {
        let populate = populate.clone();
        search.connect_search_changed(move |_| populate());
    }

    {
        let ctx = ctx.clone();
        let sel = selected_urls.clone();
        let populate = populate.clone();
        let on_changed = on_changed.clone();
        hide_sel_btn.connect_clicked(move |_| {
            let urls: Vec<String> = sel.borrow().iter().cloned().collect();
            if !urls.is_empty() {
                let _ = ctx.db.bulk_set_channels_hidden(&urls, true);
                sel.borrow_mut().clear();
                populate();
                on_changed();
            }
        });
    }

    {
        let ctx = ctx.clone();
        let sel = selected_urls.clone();
        let populate = populate.clone();
        let on_changed = on_changed.clone();
        unhide_sel_btn.connect_clicked(move |_| {
            let urls: Vec<String> = sel.borrow().iter().cloned().collect();
            if !urls.is_empty() {
                let _ = ctx.db.bulk_set_channels_hidden(&urls, false);
                sel.borrow_mut().clear();
                populate();
                on_changed();
            }
        });
    }

    root
}

/// Modal dialog to rename a channel, move it to a custom group, or override its EPG ID (R4).
pub fn open_edit_channel_dialog(
    parent: &impl IsA<gtk4::Window>,
    ctx: AppContext,
    channel: Channel,
    on_saved: Rc<dyn Fn()>,
) {
    let win = adw::Window::builder()
        .transient_for(parent)
        .modal(true)
        .title("Edit Channel")
        .default_width(440)
        .build();

    let header = adw::HeaderBar::new();
    let save_btn = gtk4::Button::with_label("Save");
    save_btn.add_css_class("suggested-action");
    header.pack_end(&save_btn);

    let list = gtk4::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_margin_top(16);
    list.set_margin_bottom(16);
    list.set_margin_start(16);
    list.set_margin_end(16);

    let name_row = adw::EntryRow::builder()
        .title("Display Name")
        .text(&channel.display_name)
        .build();
    let group_row = adw::EntryRow::builder()
        .title("Category / Custom Group")
        .text(&channel.display_group)
        .build();
    let epg_row = adw::EntryRow::builder()
        .title("EPG ID Override")
        .text(
            channel
                .epg_id_override
                .as_deref()
                .or(channel.tvg_id.as_deref())
                .unwrap_or(""),
        )
        .build();

    list.append(&name_row);
    list.append(&group_row);
    list.append(&epg_row);

    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&header);
    tv.set_content(Some(&list));
    win.set_content(Some(&tv));

    {
        let win_clone = win.clone();
        save_btn.connect_clicked(move |_| {
            let new_name = name_row.text().to_string();
            let new_group = group_row.text().to_string();
            let new_epg = epg_row.text().to_string();
            let _ = ctx.db.update_channel_override(
                &channel.url,
                if new_name == channel.name { None } else { Some(new_name.as_str()) },
                if new_group == channel.group_title { None } else { Some(new_group.as_str()) },
                Some(new_epg.as_str()),
            );
            on_saved();
            win_clone.close();
        });
    }

    win.present();
}
