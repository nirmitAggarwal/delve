//! Icon view: a virtualised, responsive grid with thumbnails.
//!
//! The grid is a `GtkGridView` over a `ListStore`, so only the cells near the
//! viewport exist: a folder with thousands of entries builds a few dozen
//! widgets instead of one per file. Selection, keyboard navigation, activation
//! and rubber-band selection come from GTK's list framework; the custom
//! gestures here add context menus, blank-space clearing, drag-out and drop
//! targets.
//!
//! Because GTK recycles those cells, nothing caches a path-to-cell mapping.
//! The instantiated cells already carry their entry path in a tooltip, so a
//! preview update simply looks there — at most a few dozen widgets to walk.

use super::{entry_icon, format_size};
use crate::app::App;
use crate::fs::Entry;
use gtk4 as gtk;
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::glib::variant::ToVariant;
use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub struct IconView {
    pub scroller: gtk::ScrolledWindow,
    pub list: gtk::GridView,
    pub overlay: gtk::Overlay,
    pub empty: gtk::Box,
    empty_label: gtk::Label,
    store: gio::ListStore,
    selection: gtk::MultiSelection,
    entries: Rc<RefCell<Vec<Entry>>>,
    /// Path → position for the current listing, so a cell's tooltip can be
    /// turned back into an index without scanning the entries.
    index_of: Rc<RefCell<HashMap<PathBuf, usize>>>,
    syncing: Rc<Cell<bool>>,
}

impl IconView {
    pub fn new(app: &Rc<App>, tab_id: u64) -> IconView {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::MultiSelection::new(Some(store.clone()));
        let list = gtk::GridView::builder()
            .model(&selection)
            .single_click_activate(false)
            .min_columns(1)
            .max_columns(32)
            .build();
        list.add_css_class("delve-icon-grid");
        // GTK's rubber band understands the same Ctrl/Shift combinations the
        // old flow box did, and it autoscrolls while dragging.
        list.set_enable_rubberband(true);

        let scroller = gtk::ScrolledWindow::builder()
            .child(&list)
            .vexpand(true)
            .hexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        scroller.add_css_class("delve-canvas");

        let empty = gtk::Box::new(gtk::Orientation::Vertical, 8);
        // The placeholder is decoration only: clicks must fall through to the
        // canvas so an empty folder still answers right-click.
        empty.set_can_target(false);
        empty.set_valign(gtk::Align::Center);
        empty.set_halign(gtk::Align::Center);
        empty.add_css_class("delve-empty");
        empty.set_visible(false);
        let empty_icon = gtk::Image::from_icon_name("folder-open-symbolic");
        empty_icon.set_pixel_size(40);
        empty_icon.set_opacity(0.55);
        empty_icon.set_can_target(false);
        empty.append(&empty_icon);
        let empty_label = gtk::Label::new(Some("This folder is empty"));
        empty_label.add_css_class("delve-empty");
        empty_label.set_can_target(false);
        empty.append(&empty_label);
        let empty_label_for_state = empty_label.clone();

        let overlay = gtk::Overlay::builder().child(&scroller).build();
        overlay.add_overlay(&empty);

        let entries: Rc<RefCell<Vec<Entry>>> = Rc::new(RefCell::new(Vec::new()));
        let index_of: Rc<RefCell<HashMap<PathBuf, usize>>> =
            Rc::new(RefCell::new(HashMap::new()));
        let syncing = Rc::new(Cell::new(false));

        list.set_factory(Some(&icon_factory(app, tab_id)));

        // --- Selection sync -------------------------------------------------
        {
            let paths_entries = entries.clone();
            let strong = Rc::downgrade(app);
            let syncing = syncing.clone();
            selection.connect_selection_changed(move |model, _, _| {
                if syncing.get() {
                    return;
                }
                let mut selected = Vec::new();
                let list = paths_entries.borrow();
                for idx in super::bitset_indices(&model.selection()) {
                    if let Some(entry) = list.get(idx as usize) {
                        selected.push(entry.path.clone());
                    }
                }
                drop(list);
                let anchor = selected.last().cloned();
                if let Some(app) = strong.upgrade() {
                    syncing.set(true);
                    app.set_selection(tab_id, selected, anchor);
                    // Nested main-loop calls must not re-enter the handler.
                    let syncing = syncing.clone();
                    glib::idle_add_local_once(move || syncing.set(false));
                }
            });
        }

        // --- Activation -----------------------------------------------------
        {
            let paths_entries = entries.clone();
            let strong = Rc::downgrade(app);
            list.connect_activate(move |_, position| {
                // Copy the entry out first: opening a folder re-enters the UI
                // and replaces the model.
                let entry = paths_entries.borrow().get(position as usize).cloned();
                let Some(entry) = entry else { return };
                if let Some(app) = strong.upgrade() {
                    app.open_entry(tab_id, &entry);
                }
            });
        }

        // --- Context menus --------------------------------------------------
        // The gesture lives on the scroller rather than the grid: a GtkGridView
        // is only as tall as its rows, so right-clicking the canvas below the
        // last row never reached a gesture attached to the grid itself.
        {
            let gesture = gtk::GestureClick::new();
            gesture.set_button(3);
            let list_ref = list.clone();
            let scroller_ref = scroller.clone();
            let strong = Rc::downgrade(app);
            gesture.connect_pressed(move |_, _, x, y| {
                let Some(app) = strong.upgrade() else { return };
                let path = list_point(&list_ref, &scroller_ref, x, y)
                    .and_then(|(lx, ly)| list_ref.pick(lx, ly, gtk::PickFlags::DEFAULT))
                    .and_then(|widget| tooltip_path(&widget));
                if let Some(path) = &path {
                    if !app.tab_selection(tab_id).contains(path) {
                        app.set_selection(tab_id, vec![path.clone()], Some(path.clone()));
                    }
                } else {
                    // Blank canvas: offer folder actions instead of a menu for
                    // a selection the user did not right-click on.
                    app.set_selection(tab_id, Vec::new(), None);
                }
                let anchor: gtk::Widget = scroller_ref.clone().upcast();
                app.show_context_menu(tab_id, &anchor, path, x, y);
            });
            scroller.add_controller(gesture);
        }

        // --- Click on empty space clears the selection ----------------------
        {
            let strong = Rc::downgrade(app);
            let list_probe = list.clone();
            let scroller_probe = scroller.clone();
            let gesture = gtk::GestureClick::new();
            gesture.set_button(1);
            gesture.connect_pressed(move |_, n_press, x, y| {
                if n_press > 1 {
                    return;
                }
                let Some(app) = strong.upgrade() else { return };
                let on_item = list_point(&list_probe, &scroller_probe, x, y)
                    .and_then(|(lx, ly)| list_probe.pick(lx, ly, gtk::PickFlags::DEFAULT))
                    .and_then(|widget| tooltip_path(&widget))
                    .is_some();
                if !on_item {
                    app.set_selection(tab_id, Vec::new(), None);
                }
            });
            scroller.add_controller(gesture);
        }

        // --- Drag out -------------------------------------------------------
        {
            let source = gtk::DragSource::new();
            source.set_actions(gdk_actions());
            let list_ref = list.clone();
            let strong = Rc::downgrade(app);
            source.connect_prepare(move |_, x, y| {
                let app = strong.upgrade()?;
                let mut paths: Vec<PathBuf> = app.tab_selection(tab_id).into_iter().collect();
                if let Some(path) = list_ref
                    .pick(x, y, gtk::PickFlags::DEFAULT)
                    .and_then(|widget| tooltip_path(&widget))
                {
                    if !paths.contains(&path) {
                        paths = vec![path.clone()];
                        app.set_selection(tab_id, paths.clone(), Some(path));
                    }
                }
                if paths.is_empty() {
                    return None;
                }
                Some(app.begin_drag(tab_id, paths))
            });
            let strong = Rc::downgrade(app);
            source.connect_drag_end(move |_, _, _| {
                if let Some(app) = strong.upgrade() {
                    app.end_drag();
                }
            });
            list.add_controller(source);
        }

        // Scrolling reveals new cells; queue their previews as they appear so
        // the visible screenful is never behind the rest of the folder.
        {
            let strong = Rc::downgrade(app);
            let list_ref = list.clone();
            let entries_ref = entries.clone();
            let index_ref = index_of.clone();
            let scheduled = Rc::new(Cell::new(false));
            let request_scan = {
                let scheduled = scheduled.clone();
                let strong = strong.clone();
                let list = list_ref.clone();
                let entries = entries_ref.clone();
                let index_of = index_ref.clone();
                Rc::new(move || {
                    if scheduled.replace(true) {
                        return;
                    }
                    let scheduled = scheduled.clone();
                    let strong = strong.clone();
                    let list = list.clone();
                    let entries = entries.clone();
                    let index_of = index_of.clone();
                    glib::timeout_add_local_once(
                        std::time::Duration::from_millis(60),
                        move || {
                            scheduled.set(false);
                            if let Some(app) = strong.upgrade() {
                                queue_visible_thumbnails(&app, &list, &index_of, &entries);
                            }
                        },
                    );
                })
            };
            let vadj = scroller.vadjustment();
            {
                let scan = request_scan.clone();
                vadj.connect_value_changed(move |_| scan());
            }
            {
                // Fires when the viewport size (and therefore the visible set)
                // changes, for example after the first allocation or a resize.
                let scan = request_scan.clone();
                vadj.connect_changed(move |_| scan());
            }
        }

        IconView {
            scroller,
            list,
            overlay,
            empty,
            empty_label: empty_label_for_state,
            store,
            selection,
            entries,
            index_of,
            syncing,
        }
    }

    /// Bring a path into view after a quick-select jump.
    pub fn reveal(&self, path: &Path) {
        let index = self.index_of.borrow().get(path).copied();
        let Some(index) = index else { return };
        // `scroll_to` is a 4.12 API; the built-in action exists since GTK 4.0.
        let _ = self
            .list
            .activate_action("list.scroll-to-item", Some(&(index as u32).to_variant()));
        self.syncing.set(true);
        self.selection.select_item(index as u32, false);
        self.syncing.set(false);
        self.list.grab_focus();
    }

    /// Rebuild the grid from the tab's current state.
    pub fn sync(&self, app: &Rc<App>, tab_id: u64) {
        let (entries, selection) = {
            let tabs = app.tabs.borrow();
            let Some(tab) = tabs.iter().find(|t| t.id == tab_id) else { return };
            let state = tab.state.borrow();
            (state.visible_entries(), state.selection.clone())
        };
        self.entries.replace(entries.clone());
        self.index_of.replace(
            entries
                .iter()
                .enumerate()
                .map(|(index, entry)| (entry.path.clone(), index))
                .collect(),
        );

        let items: Vec<glib::BoxedAnyObject> = entries
            .iter()
            .map(|entry| glib::BoxedAnyObject::new(entry.clone()))
            .collect();
        self.syncing.set(true);
        self.store.splice(0, self.store.n_items(), &items);
        self.syncing.set(false);

        let no_entries = entries.is_empty();
        self.empty.set_visible(no_entries);
        if no_entries {
            let title = {
                let tabs = app.tabs.borrow();
                let status = tabs.iter().find(|t| t.id == tab_id).map(|t| {
                    let s = t.state.borrow();
                    (s.loading, s.filter_text.trim().is_empty())
                });
                match status {
                    Some((true, _)) => "Loading…",
                    Some((_, true)) => "This folder is empty",
                    _ => "No items match the current filter",
                }
            };
            self.empty_label.set_label(title);
        }

        // Apply selection state.
        self.syncing.set(true);
        self.selection.unselect_all();
        for (index, entry) in entries.iter().enumerate() {
            if selection.contains(&entry.path) {
                self.selection.select_item(index as u32, false);
            }
        }
        self.syncing.set(false);

        // Thumbnails: apply cached images immediately, then generate previews
        // only for the cells the user can actually see.
        self.apply_thumbnails(app);
        let list = self.list.clone();
        let paths = self.entries.clone();
        let index_of = self.index_of.clone();
        let strong = Rc::downgrade(app);
        glib::idle_add_local_once(move || {
            if let Some(app) = strong.upgrade() {
                queue_visible_thumbnails(&app, &list, &index_of, &paths);
            }
        });
    }

    /// Apply previews that are already cached for the cells on screen.
    ///
    /// Only the visible range is visited, and only its few instantiated cells
    /// are walked, so a folder of thousands of images costs no more than one
    /// screenful.
    pub fn apply_thumbnails(&self, app: &Rc<App>) {
        let entries = self.entries.borrow();
        let index_of = self.index_of.borrow();
        let Some((start, end)) = visible_index_range(&self.list, &index_of, entries.len()) else {
            return;
        };
        let holders = cell_holders(&self.list);
        self.apply_cached(app, &entries[start..end], &holders);
    }

    /// Show a preview that a worker just finished.
    pub fn apply_thumbnail(&self, app: &Rc<App>, path: &Path, bucket: u32) {
        if bucket != app.thumbnail_bucket() {
            // Rendered for an icon size the user has since changed.
            return;
        }
        let holders = cell_holders(&self.list);
        let Some(holder) = holders.get(path).cloned() else {
            return;
        };
        if showing_thumbnail(&holder) {
            return;
        }
        let Some(texture) = app
            .thumb_textures
            .borrow()
            .get(&(path.to_path_buf(), bucket))
        else {
            return;
        };
        show_thumbnail(&holder, &texture, app.effective_icon_size().max(24), true);
    }

    /// Paint the previews for this slice that are already decoded in memory.
    ///
    /// Anything cached on disk but not yet in memory is handed to the worker
    /// pool, so the UI thread never decodes an image.
    fn apply_cached(
        &self,
        app: &Rc<App>,
        entries: &[Entry],
        holders: &HashMap<PathBuf, gtk::Box>,
    ) {
        let bucket = app.thumbnail_bucket();
        let icon_size = app.effective_icon_size().max(24);
        let cache = app.thumbs.borrow();
        let textures = app.thumb_textures.borrow();
        let mut missing: Vec<(PathBuf, Entry)> = Vec::new();
        for entry in entries {
            let Some(holder) = holders.get(&entry.path) else { continue };
            if showing_thumbnail(holder) {
                continue;
            }
            let Some(Some(_)) = cache.get(&entry.path).and_then(|m| m.get(&bucket)) else {
                continue;
            };
            match textures.get(&(entry.path.clone(), bucket)) {
                Some(texture) => show_thumbnail(holder, &texture, icon_size, false),
                None => missing.push((entry.path.clone(), entry.clone())),
            }
        }
        drop(textures);
        drop(cache);
        if !missing.is_empty() {
            app.request_textures(missing, bucket);
        }
    }

    pub fn install_drop(&self, app: &Rc<App>, tab_id: u64) {
        let target = gtk::DropTarget::new(
            gtk::gdk::FileList::static_type(),
            gtk::gdk::DragAction::COPY | gtk::gdk::DragAction::MOVE,
        );
        let strong = Rc::downgrade(app);
        let list = self.list.clone();
        target.connect_enter(move |_, _, _| {
            list.add_css_class("drop-hover");
            gtk::gdk::DragAction::MOVE
        });
        let list2 = self.list.clone();
        target.connect_leave(move |_| {
            list2.remove_css_class("drop-hover");
        });
        let strong2 = strong.clone();
        target.connect_drop(move |_, value, _, _| {
            let Ok(files) = value.get::<gtk::gdk::FileList>() else { return false };
            let paths: Vec<PathBuf> = files.files().iter().filter_map(|f| f.path()).collect();
            let Some(app) = strong2.upgrade() else { return false };
            let Some(dir) = app
                .tab_by_id(tab_id)
                .and_then(|tab| tab.state.borrow().location.path().cloned())
            else {
                return false;
            };
            app.handle_external_drop(tab_id, &dir, paths);
            true
        });
        let _ = strong;
        self.list.add_controller(target);
    }

    pub fn apply_selection(&self, selection: &std::collections::HashSet<PathBuf>) {
        self.syncing.set(true);
        self.selection.unselect_all();
        let entries = self.entries.borrow();
        for (index, entry) in entries.iter().enumerate() {
            if selection.contains(&entry.path) {
                self.selection.select_item(index as u32, false);
            }
        }
        self.syncing.set(false);
    }
}

/// Build the cell factory: `setup` creates the widgets once per pooled cell,
/// `bind` points them at an entry.
fn icon_factory(app_ref: &Rc<App>, tab_id: u64) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let setup_app = Rc::downgrade(app_ref);
    let bind_app = Rc::downgrade(app_ref);

    factory.connect_setup(move |_, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let row = gtk::Box::new(gtk::Orientation::Vertical, 3);
        row.add_css_class("icon-cell");
        row.set_halign(gtk::Align::Center);
        row.set_valign(gtk::Align::Start);
        row.set_hexpand(false);

        // Fixed-size holder that swaps its icon for a thumbnail picture.
        let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
        holder.set_halign(gtk::Align::Center);
        holder.set_valign(gtk::Align::Center);
        holder.set_hexpand(false);
        holder.set_vexpand(false);
        holder.set_overflow(gtk::Overflow::Hidden);
        holder.set_widget_name("thumb-holder");
        row.append(&holder);

        let name_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        name_row.set_halign(gtk::Align::Fill);
        // Tag colour dot; hidden unless the entry carries a tag.
        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("color-dot");
        dot.set_valign(gtk::Align::Center);
        dot.set_size_request(6, 6);
        dot.set_visible(false);
        name_row.append(&dot);

        let name = gtk::Label::new(None);
        name.add_css_class("icon-label");
        // Names stay on one line and shorten in the middle, so a long file
        // such as ndrjnrodfgdhrxvsuviud.png reads as ndr…d.png instead of
        // wrapping or losing only its extension.
        name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        name.set_max_width_chars(18);
        name.set_lines(1);
        name.set_wrap(false);
        name.set_single_line_mode(true);
        name.set_justify(gtk::Justification::Center);
        name.set_halign(gtk::Align::Center);
        name.set_xalign(0.5);
        name.set_hexpand(true);
        name_row.append(&name);
        row.append(&name_row);

        let meta = gtk::Label::new(None);
        meta.add_css_class("icon-meta");
        meta.set_ellipsize(gtk::pango::EllipsizeMode::End);
        meta.set_max_width_chars(20);
        meta.set_halign(gtk::Align::Center);
        meta.set_xalign(0.5);
        row.append(&meta);

        list_item.set_child(Some(&row));
        if let Some(app) = setup_app.upgrade() {
            // Cells must be born at their real size: a zero-sized cell lets
            // the grid decide the whole folder fits in a handful of columns,
            // which realises every item instead of virtualising them.
            let icon_size = app.effective_icon_size().max(24);
            let cell_width = icon_size + 46;
            row.set_size_request(cell_width, icon_size + 64);
            holder.set_size_request(icon_size + 8, icon_size + 8);
            name_row.set_size_request(cell_width, 20);
            meta.set_size_request(cell_width, 16);
            super::install_row_drop(&row, &app, tab_id);
        }
    });

    factory.connect_bind(move |_, item| {
        let (Some(list_item), Some(app)) =
            (item.downcast_ref::<gtk::ListItem>(), bind_app.upgrade())
        else {
            return;
        };
        let Some(obj) = list_item
            .item()
            .and_then(|o| o.downcast::<glib::BoxedAnyObject>().ok())
        else {
            return;
        };
        let entry = obj.borrow::<Entry>().clone();
        drop(obj);
        let Some(row) = list_item.child().and_then(|c| c.downcast::<gtk::Box>().ok()) else {
            return;
        };
        // Resolve the widgets before mutating: replacing the icon can detach
        // the old image, so walking siblings afterwards is unreliable.
        let Some(holder) = row.first_child().and_then(|c| c.downcast::<gtk::Box>().ok()) else {
            return;
        };
        let Some(name_row) = holder
            .next_sibling()
            .and_then(|c| c.downcast::<gtk::Box>().ok())
        else {
            return;
        };
        let dot = name_row.first_child().and_then(|c| c.downcast::<gtk::Box>().ok());
        let name = dot
            .as_ref()
            .and_then(|d| d.next_sibling())
            .and_then(|c| c.downcast::<gtk::Label>().ok());
        let meta = name_row
            .next_sibling()
            .and_then(|c| c.downcast::<gtk::Label>().ok());

        let icon_size = app.effective_icon_size().max(24);
        let cell_width = icon_size + 46;
        row.set_size_request(cell_width, icon_size + 64);
        name_row.set_size_request(cell_width, 20);
        row.set_tooltip_text(Some(&entry.path.display().to_string()));

        if let Some(name) = &name {
            name.set_label(&entry.name);
            if entry.is_dir {
                name.add_css_class("folder-name");
            } else {
                name.remove_css_class("folder-name");
            }
        }
        if let Some(meta) = &meta {
            meta.set_size_request(cell_width, 16);
            meta.set_label(&if entry.is_dir {
                entry.type_label()
            } else {
                format_size(&app, entry.size)
            });
        }
        if let Some(dot) = &dot {
            let color = if app.settings.borrow().show_tag_dots {
                let meta = app.meta.borrow();
                meta.tag_names_for(&entry.path).first().and_then(|_| {
                    meta.item(&entry.path)
                        .and_then(|item| item.tags.first())
                        .and_then(|id| meta.tag(id).map(|tag| tag.color.clone()))
                })
            } else {
                None
            };
            match color {
                Some(color) => {
                    dot.set_css_classes(&[
                        "color-dot",
                        &format!("swatch-{}", crate::theme::color_class(&color)),
                    ]);
                    dot.set_visible(true);
                }
                None => {
                    dot.set_css_classes(&["color-dot"]);
                    dot.set_visible(false);
                }
            }
        }

        if entry.hidden {
            row.add_css_class("dimmed");
        } else {
            row.remove_css_class("dimmed");
        }

        // Swap the artwork for the current icon size.
        while let Some(child) = holder.first_child() {
            holder.remove(&child);
        }
        let image = entry_icon(&app, &entry, icon_size);
        holder.append(&image);
        holder.set_size_request(icon_size + 8, icon_size + 8);

        // A rebind (resize, relayout) paints an already decoded preview
        // immediately; otherwise ask for the texture when the file is cached,
        // so the cell fills in without waiting for another repaint.
        if super::wants_thumbnail(&app, &entry) {
            let bucket = app.thumbnail_bucket();
            let cached = app
                .thumbs
                .borrow()
                .get(&entry.path)
                .and_then(|buckets| buckets.get(&bucket).cloned())
                .flatten();
            match app
                .thumb_textures
                .borrow()
                .get(&(entry.path.clone(), bucket))
            {
                Some(texture) => show_thumbnail(&holder, &texture, icon_size, false),
                None => {
                    let job = vec![(entry.path.clone(), entry.clone())];
                    if cached.is_some() {
                        // Only the texture is missing.
                        app.request_textures(job, bucket);
                    } else {
                        // A freshly bound cell primes its own preview, so the
                        // grid does not depend on a viewport scan to start.
                        app.queue_visible_thumbnails(job, bucket);
                    }
                }
            }
        }
    });

    factory
}

/// Queue previews for the cells currently inside the viewport. Off-screen files
/// are never decoded, so opening a folder of thousands of photos no longer
/// spends minutes generating previews nobody asked to see.
///
/// The grid only instantiates cells near the viewport, so their tooltips give
/// the visible range directly.
fn queue_visible_thumbnails(
    app: &Rc<App>,
    list: &gtk::GridView,
    index_of: &Rc<RefCell<HashMap<PathBuf, usize>>>,
    entries: &Rc<RefCell<Vec<Entry>>>,
) {
    if !app.settings.borrow().thumbnails {
        return;
    }
    let bucket = app.thumbnail_bucket();
    let icon_size = app.effective_icon_size().max(24);
    let list_entries = entries.borrow();
    if list_entries.is_empty() {
        return;
    }
    let index_of = index_of.borrow();
    let holders = cell_holders(list);

    let Some((start, end)) = visible_index_range(list, &index_of, list_entries.len()) else {
        // Before the first allocation no cells are bound yet. Warm one
        // screenful at the lower priority; the resize handler scans the real
        // viewport once the grid is laid out.
        let jobs = list_entries
            .iter()
            .filter(|entry| super::wants_thumbnail(app, entry))
            .take(24)
            .map(|entry| (entry.path.clone(), entry.clone()))
            .collect();
        app.queue_thumbnails(jobs, bucket);
        return;
    };

    let mut jobs: Vec<(PathBuf, Entry)> = Vec::new();
    let mut missing: Vec<(PathBuf, Entry)> = Vec::new();
    let cache = app.thumbs.borrow();
    let textures = app.thumb_textures.borrow();
    for entry in &list_entries[start..end] {
        if !super::wants_thumbnail(app, entry) {
            continue;
        }
        let cached = cache.get(&entry.path).and_then(|m| m.get(&bucket));
        let Some(Some(_)) = cached else {
            jobs.push((entry.path.clone(), entry.clone()));
            continue;
        };
        let Some(holder) = holders.get(&entry.path) else { continue };
        if showing_thumbnail(holder) {
            continue;
        }
        match textures.get(&(entry.path.clone(), bucket)) {
            Some(texture) => show_thumbnail(holder, &texture, icon_size, false),
            None => missing.push((entry.path.clone(), entry.clone())),
        }
    }
    drop(textures);
    drop(cache);
    if !missing.is_empty() {
        app.request_textures(missing, bucket);
    }
    if !jobs.is_empty() {
        app.queue_visible_thumbnails(jobs, bucket);
    }
}

/// Holders of the currently instantiated cells, keyed by entry path.
fn cell_holders(list: &gtk::GridView) -> HashMap<PathBuf, gtk::Box> {
    let mut holders = HashMap::new();
    let mut child = list.first_child();
    while let Some(widget) = child {
        if let Some(row) = cell_row(&widget) {
            if let Some(text) = row.tooltip_text() {
                let path = PathBuf::from(&text);
                if path.is_absolute() {
                    if let Some(holder) = row
                        .first_child()
                        .and_then(|c| c.downcast::<gtk::Box>().ok())
                    {
                        holders.insert(path, holder);
                    }
                }
            }
        }
        child = widget.next_sibling();
    }
    holders
}

/// The cell row inside one of the grid's list-item wrappers. GTK wraps every
/// instantiated cell in a `GtkListItemWidget`; the factory's widget is its
/// child.
fn cell_row(widget: &gtk::Widget) -> Option<gtk::Box> {
    if let Some(row) = widget.downcast_ref::<gtk::Box>() {
        if row.has_css_class("icon-cell") {
            return Some(row.clone());
        }
    }
    widget
        .first_child()
        .and_then(|child| child.downcast::<gtk::Box>().ok())
}

/// Range of entry indices whose cells are instantiated, plus one screen of
/// lookahead. `None` before the first layout.
fn visible_index_range(
    list: &gtk::GridView,
    index_of: &HashMap<PathBuf, usize>,
    total: usize,
) -> Option<(usize, usize)> {
    if total == 0 {
        return None;
    }
    let mut min = usize::MAX;
    let mut max = 0usize;
    let mut found = false;
    let mut child = list.first_child();
    while let Some(widget) = child {
        if let Some(row) = cell_row(&widget) {
            if let Some(text) = row.tooltip_text() {
                let path = PathBuf::from(&text);
                if let Some(index) = index_of.get(&path) {
                    min = min.min(*index);
                    max = max.max(*index);
                    found = true;
                }
            }
        }
        child = widget.next_sibling();
    }
    if !found {
        return None;
    }
    let span = max.saturating_sub(min).saturating_add(1);
    let start = min.saturating_sub(span);
    let end = max.saturating_add(span).saturating_add(1).min(total);
    Some((start.min(total), end.max(start.min(total))))
}

/// Path stored on a cell's tooltip, found through the widget under the pointer.
///
/// Inner widgets carry their own tips (a coloured folder explains its tint), so
/// only absolute paths count as the cell's entry.
fn tooltip_path(widget: &gtk::Widget) -> Option<PathBuf> {
    let mut current = Some(widget.clone());
    while let Some(widget) = current {
        if let Some(text) = widget.tooltip_text() {
            let path = PathBuf::from(&text);
            if path.is_absolute() {
                return Some(path);
            }
        }
        current = widget.parent();
    }
    None
}

/// Translate scroller-relative pointer coordinates into grid coordinates.
fn list_point(
    list: &gtk::GridView,
    scroller: &gtk::ScrolledWindow,
    x: f64,
    y: f64,
) -> Option<(f64, f64)> {
    let origin = list.compute_point(scroller, &gtk::graphene::Point::new(0.0, 0.0))?;
    Some((x - origin.x() as f64, y - origin.y() as f64))
}

fn showing_thumbnail(holder: &gtk::Box) -> bool {
    holder
        .first_child()
        .map(|child| child.has_css_class("thumb-image"))
        .unwrap_or(false)
}

/// Swap a holder's file icon for its preview. `GtkImage` requests exactly
/// `pixel_size` and scales the paintable proportionally inside that square;
/// unlike `GtkPicture` its natural size cannot grow the cell, which keeps the
/// grid uniform.
fn show_thumbnail(holder: &gtk::Box, texture: &gdk::Texture, icon_size: i32, fade: bool) {
    while let Some(child) = holder.first_child() {
        holder.remove(&child);
    }
    let pic = gtk::Image::from_paintable(Some(texture));
    pic.add_css_class("thumb-image");
    pic.set_pixel_size(icon_size);
    pic.set_halign(gtk::Align::Center);
    pic.set_valign(gtk::Align::Center);
    pic.set_hexpand(false);
    pic.set_vexpand(false);
    holder.append(&pic);
    if fade {
        fade_in(&pic);
    }
}

/// Fade a freshly applied thumbnail in so previews do not flash into place.
///
/// Tick callbacks only run while the window is producing frames. When the app is
/// in the background (or the frame clock is throttled) a preview could otherwise
/// stay at opacity 0 and look like a failed thumbnail, so a timeout guarantees
/// the final state.
fn fade_in(widget: &impl IsA<gtk::Widget>) {
    let widget: gtk::Widget = widget.clone().upcast();
    widget.set_opacity(0.0);
    let start = std::time::Instant::now();
    widget.add_tick_callback(move |w, _| {
        let t = (start.elapsed().as_secs_f64() / 0.16).min(1.0);
        w.set_opacity(t);
        if t >= 1.0 {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
    let widget = widget.clone();
    glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
        widget.set_opacity(1.0);
    });
}

fn gdk_actions() -> gdk::DragAction {
    gdk::DragAction::COPY | gdk::DragAction::MOVE | gdk::DragAction::LINK
}
