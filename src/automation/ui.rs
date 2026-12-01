//! Workflow Studio: command library, graph editor and live execution monitor.
//!
//! This module owns presentation only. Editing builds a `Workflow` value; the
//! engine consumes that value on its own threads. Node positions are stored
//! with the definition but never influence scheduling.

use crate::app::App;
use crate::automation::engine::{
    self, Event, ExecContext, ExecutionReport, NodeStatus, RunHandle, StreamKind,
};
use crate::automation::graph;
use crate::automation::model::{
    CommandDef, CommandKind, EdgeWhen, FailurePolicy, Node, NodeKind, Scope, Workflow,
};
use crate::automation::store::{self, Library};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;

const NODE_WIDTH: f64 = 218.0;
const NODE_HEIGHT: f64 = 86.0;

thread_local! {
    // The window's signal handlers only capture weak references, so the Studio
    // itself must stay owned here or every control would go inert as soon as
    // `open` returned.
    static STUDIO: RefCell<Option<Rc<Studio>>> = const { RefCell::new(None) };
}

/// Open (or present) the Automation window for the current folder.
pub fn open(app: &Rc<App>) {
    if let Some(studio) = STUDIO.with(|slot| slot.borrow().clone()) {
        studio.window.present();
        return;
    }
    let project = current_folder(app);
    let studio = Studio::new(app, project);
    let weak = Rc::downgrade(&studio);
    studio.window.connect_close_request(move |_| {
        // Drop the cached Studio so a later open reflects fresh storage. Any
        // running workflow keeps executing and still writes its history.
        if let Some(studio) = weak.upgrade() {
            studio.detach();
        }
        STUDIO.with(|slot| slot.borrow_mut().take());
        glib::Propagation::Proceed
    });
    studio.window.present();
    STUDIO.with(|slot| *slot.borrow_mut() = Some(studio));
}

fn current_folder(app: &Rc<App>) -> Option<PathBuf> {
    let location = app.active_location();
    match location {
        crate::model::Location::Path(path) if path.is_dir() => Some(path),
        crate::model::Location::Home => Some(crate::paths::home()),
        _ => None,
    }
}

#[derive(Clone)]
struct NodeView {
    root: gtk::Box,
    title: gtk::Label,
    subtitle: gtk::Label,
    status: gtk::Label,
}

struct Studio {
    app: Rc<App>,
    window: gtk::Window,
    project: Option<PathBuf>,
    library: RefCell<Library>,
    flow: RefCell<Workflow>,
    selected: RefCell<Option<String>>,
    dirty: Cell<bool>,
    statuses: RefCell<HashMap<String, NodeStatus>>,
    outputs: RefCell<HashMap<String, String>>,
    node_views: RefCell<HashMap<String, NodeView>>,
    canvas: gtk::Fixed,
    edges: gtk::DrawingArea,
    scroller: gtk::ScrolledWindow,
    inspector: gtk::Box,
    command_list: gtk::Box,
    workflow_list: gtk::Box,
    status_label: gtk::Label,
    zoom: Cell<f64>,
    run: RefCell<Option<RunHandle>>,
    last_report: RefCell<Option<ExecutionReport>>,
    cancel_btn: gtk::Button,
    poll_source: Cell<Option<glib::SourceId>>,
    /// Throttles inspector rebuilds while high-volume output streams in.
    last_ui_refresh: Cell<Option<std::time::Instant>>,
    /// Structural undo history. Positions and graph shape are snapshotted
    /// together; transient text edits are not recorded.
    undo: RefCell<Vec<Workflow>>,
    redo: RefCell<Vec<Workflow>>,
}

impl Studio {
    fn new(app: &Rc<App>, project: Option<PathBuf>) -> Rc<Studio> {
        store::install_builtins();
        let mut library = store::load(project.as_deref());
        let migrated = store::migrate_legacy_commands(&app.settings.borrow().commands);
        if migrated > 0 {
            library = store::load(project.as_deref());
        }
        let flow = library
            .workflows
            .first()
            .cloned()
            .unwrap_or_else(Workflow::default);
        if flow.nodes.is_empty() && flow.name.is_empty() {
            let mut flow = flow;
            flow.name = "Untitled workflow".into();
            flow.scope = Scope::Global;
            let mut first = Node {
                name: "Start".into(),
                kind: NodeKind::Shell,
                shell: "echo \"Hello from Delve workflows\"".into(),
                ..Default::default()
            };
            first.layout = (graph::MARGIN, graph::MARGIN);
            flow.nodes.push(first);
            return Studio::build(app, project, library, flow);
        }
        Studio::build(app, project, library, flow)
    }

    fn build(
        app: &Rc<App>,
        project: Option<PathBuf>,
        library: Library,
        flow: Workflow,
    ) -> Rc<Studio> {
        let window = gtk::Window::builder()
            .title("Automation — Command Library & Workflow Studio")
            .default_width(1180)
            .default_height(760)
            .build();
        window.add_css_class("delve-dialog");
        window.add_css_class("workflow-window");

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);

        // ---- toolbar ----------------------------------------------------
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        bar.add_css_class("workflow-toolbar");
        bar.set_margin_start(10);
        bar.set_margin_end(10);
        bar.set_margin_top(6);
        bar.set_margin_bottom(6);
        let title = gtk::Label::new(Some("Command & Workflow Studio"));
        title.add_css_class("big-title");
        bar.append(&title);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        bar.append(&spacer);

        let new_command = gtk::Button::with_label("New command");
        new_command.add_css_class("pill-button");
        bar.append(&new_command);
        let new_workflow = gtk::Button::with_label("New workflow");
        new_workflow.add_css_class("pill-button");
        bar.append(&new_workflow);
        let undo = gtk::Button::from_icon_name("edit-undo-symbolic");
        undo.add_css_class("flat");
        undo.set_tooltip_text(Some("Undo structural change (Ctrl+Z)"));
        bar.append(&undo);
        let redo = gtk::Button::from_icon_name("edit-redo-symbolic");
        redo.add_css_class("flat");
        redo.set_tooltip_text(Some("Redo (Ctrl+Shift+Z)"));
        bar.append(&redo);
        let save = gtk::Button::with_label("Save");
        save.add_css_class("pill-button");
        bar.append(&save);
        let validate = gtk::Button::with_label("Validate");
        validate.add_css_class("pill-button");
        bar.append(&validate);
        let run = gtk::Button::with_label("Run");
        run.add_css_class("suggested-action");
        bar.append(&run);
        let cancel = gtk::Button::with_label("Cancel run");
        cancel.add_css_class("destructive-action");
        cancel.set_sensitive(false);
        bar.append(&cancel);
        root.append(&bar);

        let status_label = gtk::Label::new(Some("Ready"));
        status_label.add_css_class("tiny");
        status_label.add_css_class("dim");
        status_label.set_xalign(0.0);
        status_label.set_margin_start(12);
        root.append(&status_label);

        // ---- body: library | canvas | inspector -------------------------
        let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        paned.set_vexpand(true);
        paned.set_position(230);

        let left = gtk::Box::new(gtk::Orientation::Vertical, 4);
        left.set_margin_start(8);
        left.set_margin_end(6);
        left.set_margin_top(4);
        let library_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();
        let library_body = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let command_list = gtk::Box::new(gtk::Orientation::Vertical, 1);
        let workflow_list = gtk::Box::new(gtk::Orientation::Vertical, 1);
        library_body.append(&section("COMMAND LIBRARY"));
        library_body.append(&command_list);
        library_body.append(&section("WORKFLOWS"));
        library_body.append(&workflow_list);
        library_scroll.set_child(Some(&library_body));
        left.append(&library_scroll);
        paned.set_start_child(Some(&left));

        let canvas_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let tools = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        tools.set_margin_start(6);
        let auto = gtk::Button::with_label("Auto layout");
        auto.add_css_class("flat");
        let fit = gtk::Button::with_label("Fit");
        fit.add_css_class("flat");
        let zoom_out = gtk::Button::from_icon_name("zoom-out-symbolic");
        zoom_out.add_css_class("flat");
        let zoom_in = gtk::Button::from_icon_name("zoom-in-symbolic");
        zoom_in.add_css_class("flat");
        tools.append(&auto);
        tools.append(&fit);
        tools.append(&zoom_out);
        tools.append(&zoom_in);
        let hint = gtk::Label::new(Some(
            "Drag nodes to arrange · click empty space for workflow settings",
        ));
        hint.add_css_class("tiny");
        hint.add_css_class("dim");
        hint.set_margin_start(8);
        tools.append(&hint);
        canvas_box.append(&tools);

        let canvas = gtk::Fixed::new();
        let edges = gtk::DrawingArea::new();
        edges.set_hexpand(true);
        edges.set_vexpand(true);
        canvas.put(&edges, 0.0, 0.0);
        let scroller = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .child(&canvas)
            .build();
        scroller.add_css_class("workflow-canvas");
        canvas_box.append(&scroller);
        paned.set_end_child(Some(&canvas_box));
        paned.set_resize_start_child(false);
        paned.set_shrink_start_child(false);

        let inspector = gtk::Box::new(gtk::Orientation::Vertical, 4);
        inspector.set_margin_start(8);
        inspector.set_margin_end(8);
        inspector.set_margin_top(6);
        inspector.set_margin_bottom(6);
        let inspector_scroll = gtk::ScrolledWindow::builder()
            .child(&inspector)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .width_request(336)
            .build();
        inspector_scroll.add_css_class("workflow-inspector");
        // Library | canvas | inspector. Splitting the canvas from the inspector
        // with its own paned keeps the inspector a usable vertical column
        // instead of a strip under the graph.
        let outer = gtk::Paned::new(gtk::Orientation::Horizontal);
        outer.set_start_child(Some(&paned));
        outer.set_end_child(Some(&inspector_scroll));
        outer.set_position(824);
        outer.set_resize_start_child(true);
        outer.set_shrink_end_child(false);
        root.append(&outer);

        window.set_child(Some(&root));

        let studio = Rc::new(Studio {
            app: app.clone(),
            window: window.clone(),
            project,
            library: RefCell::new(library),
            flow: RefCell::new(flow),
            selected: RefCell::new(None),
            dirty: Cell::new(false),
            statuses: RefCell::new(HashMap::new()),
            outputs: RefCell::new(HashMap::new()),
            node_views: RefCell::new(HashMap::new()),
            canvas,
            edges,
            scroller,
            inspector,
            command_list,
            workflow_list,
            status_label,
            zoom: Cell::new(1.0),
            run: RefCell::new(None),
            last_report: RefCell::new(None),
            cancel_btn: cancel.clone(),
            poll_source: Cell::new(None),
            last_ui_refresh: Cell::new(None),
            undo: RefCell::new(Vec::new()),
            redo: RefCell::new(Vec::new()),
        });

        // Drawing first, then populate.
        {
            let weak = Rc::downgrade(&studio);
            studio.edges.set_draw_func(move |_, cr, width, height| {
                if let Some(studio) = weak.upgrade() {
                    studio.draw_edges(cr, width, height);
                }
            });
        }
        {
            // Clicking the background returns to the workflow inspector. Without
            // this, selecting a node would hide `Add node` and the workflow
            // settings for the rest of the session.
            let weak = Rc::downgrade(&studio);
            let background = gtk::GestureClick::new();
            background.connect_released(move |_, _, _, _| {
                if let Some(studio) = weak.upgrade() {
                    studio.clear_selection();
                }
            });
            studio.edges.add_controller(background);
        }
        {
            let weak = Rc::downgrade(&studio);
            new_command.connect_clicked(move |_| {
                if let Some(studio) = weak.upgrade() {
                    studio.edit_command(None);
                }
            });
        }
        {
            let weak = Rc::downgrade(&studio);
            new_workflow.connect_clicked(move |_| {
                if let Some(studio) = weak.upgrade() {
                    studio.new_workflow();
                }
            });
        }
        {
            let weak = Rc::downgrade(&studio);
            undo.connect_clicked(move |_| {
                if let Some(studio) = weak.upgrade() {
                    studio.undo();
                }
            });
        }
        {
            let weak = Rc::downgrade(&studio);
            redo.connect_clicked(move |_| {
                if let Some(studio) = weak.upgrade() {
                    studio.redo();
                }
            });
        }
        {
            let weak = Rc::downgrade(&studio);
            save.connect_clicked(move |_| {
                if let Some(studio) = weak.upgrade() {
                    studio.save();
                }
            });
        }
        {
            let weak = Rc::downgrade(&studio);
            validate.connect_clicked(move |_| {
                if let Some(studio) = weak.upgrade() {
                    studio.validate_now();
                }
            });
        }
        {
            let weak = Rc::downgrade(&studio);
            run.connect_clicked(move |_| {
                if let Some(studio) = weak.upgrade() {
                    studio.start_run();
                }
            });
        }
        {
            let weak = Rc::downgrade(&studio);
            cancel.connect_clicked(move |button| {
                if let Some(studio) = weak.upgrade() {
                    studio.cancel_run(button);
                }
            });
        }
        {
            let weak = Rc::downgrade(&studio);
            auto.connect_clicked(move |_| {
                if let Some(studio) = weak.upgrade() {
                    let mut flow = studio.flow.borrow_mut();
                    graph::auto_layout(&mut flow);
                    drop(flow);
                    studio.dirty.set(true);
                    studio.relayout();
                }
            });
        }
        {
            let weak = Rc::downgrade(&studio);
            fit.connect_clicked(move |_| {
                if let Some(studio) = weak.upgrade() {
                    studio.fit();
                }
            });
        }
        {
            let weak = Rc::downgrade(&studio);
            zoom_in.connect_clicked(move |_| {
                if let Some(studio) = weak.upgrade() {
                    studio.set_zoom(studio.zoom.get() + 0.15);
                }
            });
        }
        {
            let weak = Rc::downgrade(&studio);
            zoom_out.connect_clicked(move |_| {
                if let Some(studio) = weak.upgrade() {
                    studio.set_zoom(studio.zoom.get() - 0.15);
                }
            });
        }

        studio.rebuild_library();
        studio.rebuild_canvas();
        studio.refresh_inspector();
        studio.update_title();
        {
            // Keyboard undo/redo keeps the common workflow fast without
            // adding accelerators to Delve's global shortcut table.
            let controller = gtk::EventControllerKey::new();
            let weak = Rc::downgrade(&studio);
            controller.connect_key_pressed(move |_, key, _, modifiers| {
                use gtk4::gdk;
                if modifiers.contains(gdk::ModifierType::CONTROL_MASK) {
                    let shift = modifiers.contains(gdk::ModifierType::SHIFT_MASK);
                    if key == gdk::Key::z || key == gdk::Key::Z {
                        if let Some(studio) = weak.upgrade() {
                            if shift {
                                studio.redo();
                            } else {
                                studio.undo();
                            }
                        }
                        return glib::Propagation::Stop;
                    }
                }
                glib::Propagation::Proceed
            });
            studio.window.add_controller(controller);
        }
        studio
    }

    // -----------------------------------------------------------------
    // Canvas
    // -----------------------------------------------------------------

    fn set_zoom(&self, zoom: f64) {
        self.zoom.set(zoom.clamp(0.5, 1.8));
        self.relayout();
    }

    fn content_size(&self) -> (f64, f64) {
        let flow = self.flow.borrow();
        let zoom = self.zoom.get();
        let mut width = 640.0f64;
        let mut height = 400.0f64;
        for node in &flow.nodes {
            width = width.max(node.layout.0 * zoom + NODE_WIDTH * zoom + graph::MARGIN);
            height = height.max(node.layout.1 * zoom + NODE_HEIGHT * zoom + graph::MARGIN);
        }
        (width, height)
    }

    fn relayout(&self) {
        let flow = self.flow.borrow();
        let zoom = self.zoom.get();
        let views = self.node_views.borrow();
        for node in &flow.nodes {
            if let Some(view) = views.get(&node.id) {
                view.root.set_size_request(
                    (NODE_WIDTH * zoom) as i32,
                    (NODE_HEIGHT * zoom) as i32,
                );
                self.canvas
                    .move_(&view.root, node.layout.0 * zoom, node.layout.1 * zoom);
            }
        }
        drop(views);
        let (width, height) = self.content_size();
        self.canvas.set_size_request(width as i32, height as i32);
        self.edges.set_size_request(width as i32, height as i32);
        self.edges.queue_draw();
    }

    fn rebuild_canvas(self: &Rc<Self>) {
        for view in self.node_views.borrow().values() {
            self.canvas.remove(&view.root);
        }
        self.node_views.borrow_mut().clear();
        let nodes: Vec<Node> = self.flow.borrow().nodes.clone();
        let labels = self.flow.borrow().display_labels();
        for node in nodes {
            let root = gtk::Box::new(gtk::Orientation::Vertical, 2);
            root.add_css_class("wf-node");
            root.set_size_request(NODE_WIDTH as i32, NODE_HEIGHT as i32);
            let head = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            let icon = gtk::Image::from_icon_name(node.kind.icon());
            icon.set_pixel_size(14);
            head.append(&icon);
            let title = gtk::Label::new(None);
            title.add_css_class("wf-node-title");
            title.set_xalign(0.0);
            title.set_ellipsize(pango::EllipsizeMode::End);
            title.set_hexpand(true);
            head.append(&title);
            let number = gtk::Label::new(Some(labels.get(&node.id).map(String::as_str).unwrap_or("")));
            number.add_css_class("wf-node-index");
            head.append(&number);
            root.append(&head);
            let subtitle = gtk::Label::new(None);
            subtitle.add_css_class("wf-node-sub");
            subtitle.set_xalign(0.0);
            subtitle.set_ellipsize(pango::EllipsizeMode::Middle);
            subtitle.set_lines(2);
            subtitle.set_wrap(true);
            root.append(&subtitle);
            let status = gtk::Label::new(Some("Pending"));
            status.add_css_class("wf-node-status");
            status.set_xalign(0.0);
            root.append(&status);
            self.canvas.put(&root, node.layout.0, node.layout.1);

            // Selection and drag.
            let click = gtk::GestureClick::new();
            {
                let weak = Rc::downgrade(self);
                let id = node.id.clone();
                click.connect_released(move |_, _, _, _| {
                    if let Some(studio) = weak.upgrade() {
                        studio.select_node(&id);
                    }
                });
            }
            root.add_controller(click);
            let drag = gtk::GestureDrag::new();
            drag.set_button(1);
            {
                let weak = Rc::downgrade(self);
                let id_begin = node.id.clone();
                let origin = Rc::new(RefCell::new(node.layout));
                let origin_begin = origin.clone();
                drag.connect_drag_begin(move |_, _, _| {
                    if let Some(studio) = weak.upgrade() {
                        studio.snapshot();
                        if let Some(node) = studio.flow.borrow().node(&id_begin) {
                            *origin_begin.borrow_mut() = node.layout;
                        }
                    }
                });
                let weak = Rc::downgrade(self);
                let id = node.id.clone();
                drag.connect_drag_update(move |_, dx, dy| {
                    if let Some(studio) = weak.upgrade() {
                        let zoom = studio.zoom.get();
                        let start = *origin.borrow();
                        if let Ok(mut flow) = studio.flow.try_borrow_mut() {
                            if let Some(node) = flow.node_mut(&id) {
                                node.layout = (
                                    (start.0 + dx / zoom).max(0.0),
                                    (start.1 + dy / zoom).max(0.0),
                                );
                            }
                        }
                        studio.dirty.set(true);
                        studio.relayout();
                    }
                });
            }
            root.add_controller(drag);
            self.node_views.borrow_mut().insert(
                node.id.clone(),
                NodeView { root, title, subtitle, status },
            );
        }
        self.sync_node_views();
        self.relayout();
    }

    fn sync_node_views(&self) {
        let flow = self.flow.borrow();
        let selected = self.selected.borrow().clone();
        let statuses = self.statuses.borrow();
        let labels = flow.display_labels();
        for node in &flow.nodes {
            let Some(view) = self.node_views.borrow().get(&node.id).cloned() else { continue };
            view.title.set_text(if node.name.trim().is_empty() {
                "(unnamed node)"
            } else {
                &node.name
            });
            let detail = match node.kind {
                NodeKind::Command => {
                    let library = self.library.borrow();
                    library
                        .command(node.command_id.as_deref().unwrap_or(""))
                        .map(|c| format!("{} · {}", node.kind.label(), c.name))
                        .unwrap_or_else(|| format!("{} · no command selected", node.kind.label()))
                }
                NodeKind::Shell | NodeKind::Condition => {
                    let line = node
                        .shell
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("no instructions")
                        .trim()
                        .to_string();
                    format!("{} · {}", node.kind.label(), line)
                }
                NodeKind::Script => format!(
                    "{} · {}",
                    node.kind.label(),
                    node.script
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "no script".into())
                ),
                NodeKind::Subworkflow => {
                    let library = self.library.borrow();
                    library
                        .workflow(node.workflow_id.as_deref().unwrap_or(""))
                        .map(|w| format!("Subworkflow · {}", w.name))
                        .unwrap_or_else(|| "Subworkflow · none selected".into())
                }
                NodeKind::Delay => format!("Delay · {} ms", node.delay_ms),
            };
            view.subtitle.set_text(&detail);
            let status = statuses.get(&node.id).copied().unwrap_or(NodeStatus::Pending);
            view.status.set_text(status.label());
            for class in [
                "wf-status-pending",
                "wf-status-ready",
                "wf-status-running",
                "wf-status-done",
                "wf-status-failed",
                "wf-status-skipped",
                "wf-status-cancelled",
            ] {
                view.root.remove_css_class(class);
            }
            view.root.add_css_class(status.css());
            if selected.as_deref() == Some(node.id.as_str()) {
                view.root.add_css_class("selected");
            } else {
                view.root.remove_css_class("selected");
            }
            // Refresh the number in case the user rewired the graph.
            if let Some(number) = view
                .root
                .first_child()
                .and_then(|head| head.last_child())
                .and_then(|label| label.downcast::<gtk::Label>().ok())
            {
                number.set_text(labels.get(&node.id).map(String::as_str).unwrap_or(""));
            }
        }
    }

    fn draw_edges(&self, cr: &gtk4::cairo::Context, width: i32, height: i32) {
        let _ = (width, height);
        let flow = self.flow.borrow();
        let zoom = self.zoom.get();
        let statuses = self.statuses.borrow();
        let positions: HashMap<&str, (f64, f64)> = flow
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.layout))
            .collect();
        let w = NODE_WIDTH * zoom;
        let h = NODE_HEIGHT * zoom;
        for edge in &flow.edges {
            let (Some(&(fx, fy)), Some(&(tx, ty))) = (
                positions.get(edge.from.as_str()),
                positions.get(edge.to.as_str()),
            ) else {
                continue;
            };
            let x1 = fx * zoom + w;
            let y1 = fy * zoom + h / 2.0;
            let x2 = tx * zoom;
            let y2 = ty * zoom + h / 2.0;
            let active = match statuses.get(&edge.from) {
                Some(NodeStatus::Succeeded) => edge.when != EdgeWhen::OnFailure,
                Some(NodeStatus::Failed) => edge.when == EdgeWhen::OnFailure,
                _ => false,
            };
            if active {
                cr.set_source_rgba(0.42, 0.72, 0.55, 0.95);
            } else if edge.when == EdgeWhen::OnFailure {
                cr.set_source_rgba(0.85, 0.42, 0.42, 0.7);
            } else {
                cr.set_source_rgba(0.55, 0.58, 0.65, 0.65);
            }
            cr.set_line_width(if active { 2.2 } else { 1.4 });
            let bend = ((x2 - x1).abs() / 2.0).max(28.0);
            cr.move_to(x1, y1);
            cr.curve_to(x1 + bend, y1, x2 - bend, y2, x2, y2);
            let _ = cr.stroke();
            // Arrow head.
            let angle = (y2 - y1).atan2(x2 - x1);
            let size = 6.0;
            cr.move_to(x2, y2);
            cr.line_to(
                x2 - size * angle.cos() + size * 0.6 * angle.sin(),
                y2 - size * angle.sin() - size * 0.6 * angle.cos(),
            );
            cr.line_to(
                x2 - size * angle.cos() - size * 0.6 * angle.sin(),
                y2 - size * angle.sin() + size * 0.6 * angle.cos(),
            );
            cr.close_path();
            let _ = cr.fill();
        }
    }

    fn fit(&self) {
        let (width, height) = self.content_size();
        let available_w = self.scroller.width().max(1) as f64;
        let available_h = self.scroller.height().max(1) as f64;
        let zoom = (available_w / width).min(available_h / height).clamp(0.5, 1.4);
        self.set_zoom(zoom);
        self.status_label
            .set_text(&format!("Fit to {:.0}%", zoom * 100.0));
    }

    // -----------------------------------------------------------------
    // Library panel
    // -----------------------------------------------------------------

    fn rebuild_library(self: &Rc<Self>) {
        clear_box(&self.command_list);
        clear_box(&self.workflow_list);
        let library = self.library.borrow();
        for scope in [Scope::BuiltIn, Scope::Global, Scope::Project] {
            let commands = library.commands_in(scope);
            if commands.is_empty() {
                continue;
            }
            self.command_list.append(&section(scope.label().to_uppercase().as_str()));
            for command in commands {
                let row = gtk::Button::new();
                row.add_css_class("wf-library-row");
                let body = gtk::Box::new(gtk::Orientation::Vertical, 1);
                let name = gtk::Label::new(Some(&command.name));
                name.set_xalign(0.0);
                name.add_css_class("wf-library-name");
                body.append(&name);
                let detail = gtk::Label::new(Some(&command.summary()));
                detail.set_xalign(0.0);
                detail.set_ellipsize(pango::EllipsizeMode::End);
                detail.add_css_class("tiny");
                detail.add_css_class("dim");
                body.append(&detail);
                row.set_child(Some(&body));
                if command.protected {
                    row.set_tooltip_text(Some("Built-in command — click to duplicate and customise"));
                }
                {
                    let weak = Rc::downgrade(self);
                    let command = command.clone();
                    row.connect_clicked(move |_| {
                        if let Some(studio) = weak.upgrade() {
                            if command.protected {
                                studio.duplicate_command(&command);
                            } else {
                                studio.edit_command(Some(command.clone()));
                            }
                        }
                    });
                }
                self.command_list.append(&row);
            }
        }
        for scope in [Scope::Global, Scope::Project] {
            let flows = library.workflows_in(scope);
            if flows.is_empty() {
                continue;
            }
            self.workflow_list.append(&section(scope.label().to_uppercase().as_str()));
            for flow in flows {
                let row = gtk::Button::new();
                row.add_css_class("wf-library-row");
                let body = gtk::Box::new(gtk::Orientation::Vertical, 1);
                let name = gtk::Label::new(Some(&flow.name));
                name.set_xalign(0.0);
                name.add_css_class("wf-library-name");
                body.append(&name);
                let detail = gtk::Label::new(Some(&format!(
                    "{} nodes · {} connections",
                    flow.nodes.len(),
                    flow.edges.len()
                )));
                detail.set_xalign(0.0);
                detail.add_css_class("tiny");
                detail.add_css_class("dim");
                body.append(&detail);
                row.set_child(Some(&body));
                {
                    let weak = Rc::downgrade(self);
                    let flow = flow.clone();
                    row.connect_clicked(move |_| {
                        if let Some(studio) = weak.upgrade() {
                            studio.open_workflow(flow.clone());
                        }
                    });
                }
                self.workflow_list.append(&row);
            }
        }
        if library.commands.is_empty() && library.workflows.is_empty() {
            let label = gtk::Label::new(Some("No saved definitions yet."));
            label.add_css_class("tiny");
            label.add_css_class("dim");
            self.command_list.append(&label);
        }
        drop(library);
        self.rebuild_history();
    }

    /// List the most recent executions from `history/`. The rows are read-only;
    /// full logs remain on disk beside each `execution.json`.
    fn rebuild_history(&self) {
        let root = store::history_root();
        let Ok(entries) = std::fs::read_dir(&root) else { return };
        let mut runs: Vec<(std::time::SystemTime, String, String, String)> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let file = path.join("execution.json");
                let text = std::fs::read_to_string(&file).ok()?;
                let value: serde_json::Value = serde_json::from_str(&text).ok()?;
                let modified = entry.metadata().ok()?.modified().ok()?;
                Some((
                    modified,
                    value
                        .get("workflow_name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Workflow")
                        .to_string(),
                    value
                        .get("status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("?")
                        .to_string(),
                    value
                        .get("started")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                ))
            })
            .collect();
        if runs.is_empty() {
            return;
        }
        runs.sort_by(|a, b| b.0.cmp(&a.0));
        runs.truncate(6);
        self.command_list
            .append(&section("RECENT EXECUTIONS"));
        for (_, name, status, started) in runs {
            let row = gtk::Box::new(gtk::Orientation::Vertical, 0);
            row.set_margin_start(6);
            let title = gtk::Label::new(Some(&name));
            title.set_xalign(0.0);
            title.set_ellipsize(pango::EllipsizeMode::End);
            title.add_css_class("wf-library-name");
            row.append(&title);
            let detail = gtk::Label::new(Some(&format!(
                "{} · {}",
                status,
                started.get(11..19).unwrap_or(started.as_str())
            )));
            detail.set_xalign(0.0);
            detail.add_css_class("tiny");
            detail.add_css_class("dim");
            row.append(&detail);
            self.command_list.append(&row);
        }
    }

    fn open_workflow(self: &Rc<Self>, flow: Workflow) {
        *self.flow.borrow_mut() = flow;
        self.undo.borrow_mut().clear();
        self.redo.borrow_mut().clear();
        *self.selected.borrow_mut() = None;
        self.statuses.borrow_mut().clear();
        self.outputs.borrow_mut().clear();
        self.dirty.set(false);
        self.rebuild_canvas();
        self.refresh_inspector();
        self.update_title();
    }

    fn new_workflow(self: &Rc<Self>) {
        let mut flow = Workflow {
            name: "Untitled workflow".into(),
            scope: if self.project.is_some() {
                Scope::Project
            } else {
                Scope::Global
            },
            project: self.project.clone(),
            ..Default::default()
        };
        let mut start = Node {
            name: "Start".into(),
            kind: NodeKind::Shell,
            shell: "echo \"Start\"".into(),
            ..Default::default()
        };
        start.layout = (graph::MARGIN, graph::MARGIN);
        flow.nodes.push(start);
        self.open_workflow(flow);
    }

    // -----------------------------------------------------------------
    // Commands
    // -----------------------------------------------------------------

    fn edit_command(self: &Rc<Self>, existing: Option<CommandDef>) {
        let command = existing.clone().unwrap_or_else(|| CommandDef {
            scope: if self.project.is_some() { Scope::Project } else { Scope::Global },
            project: self.project.clone(),
            ..Default::default()
        });
        let dialog = gtk::Window::builder()
            .title(if existing.is_some() { "Edit command" } else { "New command" })
            .transient_for(&self.window)
            .modal(true)
            .default_width(600)
            .default_height(600)
            .build();
        dialog.add_css_class("delve-dialog");
        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        body.set_margin_start(14);
        body.set_margin_end(14);
        body.set_margin_top(12);
        body.set_margin_bottom(12);

        let name = entry(&command.name, "git-status");
        let description = entry(&command.description, "What this command does");
        let shell_buffer = gtk::TextBuffer::new(None);
        shell_buffer.set_text(&command.shell);
        let shell = gtk::TextView::with_buffer(&shell_buffer);
        shell.set_monospace(true);
        shell.set_wrap_mode(gtk::WrapMode::WordChar);
        let shell_scroll = gtk::ScrolledWindow::builder()
            .child(&shell)
            .min_content_height(150)
            .build();
        let script = entry(
            &command
                .script
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            "/path/to/script.sh",
        );
        let working_dir = entry(
            &command
                .working_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            "Leave empty to use the current folder",
        );
        let timeout = gtk::SpinButton::with_range(0.0, 86_400.0, 1.0);
        timeout.set_value(command.timeout_secs as f64);

        let kind = gtk::DropDown::from_strings(&["Shell instructions", "Script file"]);
        kind.set_selected(if command.kind == CommandKind::Script { 1 } else { 0 });
        let scope = gtk::DropDown::from_strings(&["Global", "Project"]);
        scope.set_selected(if command.scope == Scope::Project { 1 } else { 0 });
        let destructive = gtk::CheckButton::with_label("This command is destructive");
        destructive.set_active(command.destructive);

        body.append(&field("Name", &name));
        body.append(&field("Description", &description));
        body.append(&field("Type", &kind));
        body.append(&field("Scope", &scope));
        body.append(&label_text("Shell instructions"));
        body.append(&shell_scroll);
        body.append(&field("Script file", &script));
        body.append(&field("Working directory", &working_dir));
        body.append(&field("Timeout (seconds, 0 = none)", &timeout));
        body.append(&destructive);
        let hint = gtk::Label::new(Some(
            "Commands run with your user account’s permissions through /bin/sh. \
             Outputs declared as NAME=VALUE lines on stdout are available to dependent workflow nodes.",
        ));
        hint.set_wrap(true);
        hint.set_xalign(0.0);
        hint.add_css_class("tiny");
        hint.add_css_class("dim");
        body.append(&hint);

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_halign(gtk::Align::End);
        buttons.set_margin_top(6);
        let delete = gtk::Button::with_label("Delete");
        delete.add_css_class("destructive-action");
        delete.set_visible(existing.is_some() && !command.protected);
        buttons.append(&delete);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        buttons.append(&spacer);
        let cancel = gtk::Button::with_label("Cancel");
        let save = gtk::Button::with_label("Save");
        save.add_css_class("suggested-action");
        buttons.append(&cancel);
        buttons.append(&save);
        body.append(&buttons);

        let scroll = gtk::ScrolledWindow::builder()
            .child(&body)
            .vexpand(true)
            .build();
        dialog.set_child(Some(&scroll));

        {
            let dialog = dialog.clone();
            cancel.connect_clicked(move |_| dialog.close());
        }
        {
            let weak = Rc::downgrade(self);
            let dialog = dialog.clone();
            let command = command.clone();
            let name = name.clone();
            let description = description.clone();
            let buffer = shell_buffer.clone();
            let script = script.clone();
            let working_dir = working_dir.clone();
            let timeout = timeout.clone();
            let kind = kind.clone();
            let scope = scope.clone();
            let destructive = destructive.clone();
            save.connect_clicked(move |_| {
                let Some(studio) = weak.upgrade() else { return };
                let mut updated = command.clone();
                updated.name = name.text().to_string().trim().to_string();
                updated.description = description.text().to_string();
                updated.shell = buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), false)
                    .to_string();
                let script_text = script.text().to_string();
                updated.script = (!script_text.trim().is_empty())
                    .then(|| crate::paths::expand_user_path(&script_text));
                let dir_text = working_dir.text().to_string();
                updated.working_dir = (!dir_text.trim().is_empty())
                    .then(|| crate::paths::expand_user_path(&dir_text));
                updated.timeout_secs = timeout.value() as u64;
                updated.kind = if kind.selected() == 1 {
                    CommandKind::Script
                } else {
                    CommandKind::Shell
                };
                updated.scope = if scope.selected() == 1 {
                    Scope::Project
                } else {
                    Scope::Global
                };
                updated.project = (updated.scope == Scope::Project).then(|| {
                    studio
                        .project
                        .clone()
                        .unwrap_or_else(crate::paths::home)
                });
                updated.destructive = destructive.is_active();
                if updated.name.is_empty() {
                    studio.status_label.set_text("A command needs a name.");
                    return;
                }
                if updated.shell.trim().is_empty() && updated.kind == CommandKind::Shell {
                    studio.status_label.set_text("Add at least one shell instruction.");
                    return;
                }
                let updated = store::normalise(updated);
                match store::save_command(&updated) {
                    Ok(()) => {
                        studio.library.replace(store::load(studio.project.as_deref()));
                        studio.rebuild_library();
                        studio.sync_node_views();
                        studio.status_label.set_text(&format!("Saved “{}”.", updated.name));
                        dialog.close();
                    }
                    Err(err) => studio.status_label.set_text(&err),
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            let dialog = dialog.clone();
            let command = command.clone();
            delete.connect_clicked(move |_| {
                let Some(studio) = weak.upgrade() else { return };
                let command = command.clone();
                let dialog = dialog.clone();
                let app = studio.app.clone();
                let weak_confirm = Rc::downgrade(&studio);
                crate::dialogs::confirm_for(
                    &studio.window,
                    &app,
                    "Delete command?",
                    &format!(
                        "“{}” will be removed from the command library. Workflows that reference it will need a new command.",
                        command.name
                    ),
                    "Delete",
                    true,
                    move |_| {
                        let Some(studio) = weak_confirm.upgrade() else { return };
                        if let Err(err) = store::delete_command(&command) {
                            studio.status_label.set_text(&err);
                            return;
                        }
                        studio.library.replace(store::load(studio.project.as_deref()));
                        studio.rebuild_library();
                        studio.sync_node_views();
                        dialog.close();
                    },
                );
            });
        }
        dialog.present();
    }

    fn duplicate_command(self: &Rc<Self>, command: &CommandDef) {
        let mut copy = command.clone();
        copy.id = crate::automation::model::new_id();
        copy.protected = false;
        copy.scope = if self.project.is_some() { Scope::Project } else { Scope::Global };
        copy.project = self.project.clone();
        copy.name = format!("{} (copy)", command.name);
        copy.origin = Some(command.id.clone());
        copy.created = crate::automation::model::now_secs();
        match store::save_command(&store::normalise(copy.clone())) {
            Ok(()) => {
                self.library.replace(store::load(self.project.as_deref()));
                self.rebuild_library();
                self.status_label
                    .set_text(&format!("Duplicated “{}”. Edit it to customise.", command.name));
            }
            Err(err) => self.status_label.set_text(&err),
        }
    }

    // -----------------------------------------------------------------
    // Inspector
    // -----------------------------------------------------------------

    fn select_node(self: &Rc<Self>, id: &str) {
        *self.selected.borrow_mut() = Some(id.to_string());
        self.sync_node_views();
        self.refresh_inspector();
    }

    /// Deselect the current node so the inspector shows the workflow itself
    /// (name, variables, concurrency and `Add node`).
    fn clear_selection(self: &Rc<Self>) {
        if self.selected.borrow().is_none() {
            return;
        }
        *self.selected.borrow_mut() = None;
        self.sync_node_views();
        self.refresh_inspector();
    }

    fn refresh_inspector(self: &Rc<Self>) {
        clear_box(&self.inspector);
        let selected = self.selected.borrow().clone();
        let Some(id) = selected else {
            self.inspector.append(&section("WORKFLOW"));
            self.inspector.append(&field("Name", &{
                let entry = entry(&self.flow.borrow().name, "Workflow name");
                let weak = Rc::downgrade(self);
                entry.connect_changed(move |entry| {
                    if let Some(studio) = weak.upgrade() {
                        studio.flow.borrow_mut().name = entry.text().to_string();
                        studio.dirty.set(true);
                        studio.update_title();
                    }
                });
                entry
            }));
            self.inspector.append(&field("Description", &{
                let entry = entry(&self.flow.borrow().description, "Optional");
                let weak = Rc::downgrade(self);
                entry.connect_changed(move |entry| {
                    if let Some(studio) = weak.upgrade() {
                        studio.flow.borrow_mut().description = entry.text().to_string();
                        studio.dirty.set(true);
                    }
                });
                entry
            }));
            let variables = gtk::TextBuffer::new(None);
            variables.set_text(
                &self
                    .flow
                    .borrow()
                    .variables
                    .iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            let variables_view = gtk::TextView::with_buffer(&variables);
            variables_view.set_monospace(true);
            let variables_scroll = gtk::ScrolledWindow::builder()
                .child(&variables_view)
                .min_content_height(56)
                .max_content_height(120)
                .build();
            {
                let weak = Rc::downgrade(self);
                variables.connect_changed(move |buffer| {
                    if let Some(studio) = weak.upgrade() {
                        let text = buffer
                            .text(&buffer.start_iter(), &buffer.end_iter(), false)
                            .to_string();
                        studio.flow.borrow_mut().variables = parse_kv(&text);
                        studio.dirty.set(true);
                    }
                });
            }
            self.inspector
                .append(&field("Variables (KEY=VALUE)", &variables_scroll));
            let conc = gtk::SpinButton::with_range(1.0, 32.0, 1.0);
            conc.set_value(self.flow.borrow().max_concurrency as f64);
            {
                let weak = Rc::downgrade(self);
                conc.connect_value_changed(move |spin| {
                    if let Some(studio) = weak.upgrade() {
                        studio.flow.borrow_mut().max_concurrency = spin.value() as usize;
                        studio.dirty.set(true);
                    }
                });
            }
            self.inspector.append(&field("Maximum parallel tasks", &conc));
            let add = gtk::Button::with_label("Add node");
            add.add_css_class("suggested-action");
            {
                let weak = Rc::downgrade(self);
                add.connect_clicked(move |_| {
                    if let Some(studio) = weak.upgrade() {
                        studio.add_node();
                    }
                });
            }
            self.inspector.append(&add);
            let hint = gtk::Label::new(Some(
                "Select a node to configure it. Dependencies are edited per node, \
                 and circular connections are rejected before they are added.",
            ));
            hint.set_wrap(true);
            hint.set_xalign(0.0);
            hint.add_css_class("tiny");
            hint.add_css_class("dim");
            self.inspector.append(&hint);
            let report = self.last_report.borrow();
            if let Some(report) = report.as_ref() {
                self.inspector.append(&section("LAST EXECUTION"));
                let summary = gtk::Label::new(Some(&format!(
                    "{} · {} tasks · {}",
                    report.status.label(),
                    report.nodes.len(),
                    format_time(report.finished.saturating_sub(report.started))
                )));
                summary.set_xalign(0.0);
                summary.add_css_class("tiny");
                self.inspector.append(&summary);
            }
            let delete = gtk::Button::with_label("Delete this workflow");
            delete.add_css_class("destructive-action");
            {
                let weak = Rc::downgrade(self);
                delete.connect_clicked(move |_| {
                    let Some(studio) = weak.upgrade() else { return };
                    let flow = studio.flow.borrow().clone();
                    let app = studio.app.clone();
                    let weak_inner = Rc::downgrade(&studio);
                    crate::dialogs::confirm_for(
                        &studio.window,
                        &app,
                        "Delete workflow?",
                        &format!("“{}” and its history references will be removed. Its commands stay in the library.", flow.name),
                        "Delete",
                        true,
                        move |_| {
                            let Some(studio) = weak_inner.upgrade() else { return };
                            match store::delete_workflow(&flow) {
                                Ok(()) => {
                                    studio.library.replace(store::load(studio.project.as_deref()));
                                    studio.rebuild_library();
                                    studio.new_workflow();
                                    studio.status_label.set_text("Workflow deleted.");
                                }
                                Err(err) => studio.status_label.set_text(&err),
                            }
                        },
                    );
                });
            }
            self.inspector.append(&delete);
            return;
        };
        let Some(node) = self.flow.borrow().node(&id).cloned() else {
            *self.selected.borrow_mut() = None;
            self.refresh_inspector();
            return;
        };
        self.inspector.append(&section(&format!("NODE · {}", node.kind.label())));

        let name = entry(&node.name, "Node name");
        {
            let weak = Rc::downgrade(self);
            let id = id.clone();
            name.connect_changed(move |entry| {
                if let Some(studio) = weak.upgrade() {
                    if let Some(node) = studio.flow.borrow_mut().node_mut(&id) {
                        node.name = entry.text().to_string();
                    }
                    studio.dirty.set(true);
                    studio.sync_node_views();
                }
            });
        }
        self.inspector.append(&field("Name", &name));

        let kind = gtk::DropDown::from_strings(
            &NodeKind::all().iter().map(|k| k.label()).collect::<Vec<_>>(),
        );
        kind.set_selected(
            NodeKind::all()
                .iter()
                .position(|k| *k == node.kind)
                .unwrap_or(0) as u32,
        );
        {
            let weak = Rc::downgrade(self);
            let id = id.clone();
            kind.connect_selected_notify(move |dropdown| {
                if let Some(studio) = weak.upgrade() {
                    let kinds = NodeKind::all();
                    if let Some(kind) = kinds.get(dropdown.selected() as usize) {
                        if let Some(node) = studio.flow.borrow_mut().node_mut(&id) {
                            node.kind = *kind;
                        }
                        studio.dirty.set(true);
                        studio.sync_node_views();
                        studio.refresh_inspector();
                    }
                }
            });
        }
        self.inspector.append(&field("Type", &kind));

        match node.kind {
            NodeKind::Command => {
                let library = self.library.borrow();
                let commands = library.commands.clone();
                drop(library);
                let names: Vec<String> = commands.iter().map(|c| c.name.clone()).collect();
                let dropdown = gtk::DropDown::from_strings(
                    &names.iter().map(String::as_str).collect::<Vec<_>>(),
                );
                if let Some(index) = commands.iter().position(|c| Some(&c.id) == node.command_id.as_ref()) {
                    dropdown.set_selected(index as u32);
                }
                {
                    let weak = Rc::downgrade(self);
                    let id = id.clone();
                    dropdown.connect_selected_notify(move |dropdown| {
                        if let Some(studio) = weak.upgrade() {
                            let library = studio.library.borrow();
                            if let Some(command) = library.commands.get(dropdown.selected() as usize) {
                                let command_id = command.id.clone();
                                drop(library);
                                if let Some(node) = studio.flow.borrow_mut().node_mut(&id) {
                                    node.command_id = Some(command_id);
                                }
                                studio.dirty.set(true);
                                studio.sync_node_views();
                            }
                        }
                    });
                }
                self.inspector.append(&field("Saved command", &dropdown));
            }
            NodeKind::Shell | NodeKind::Condition => {
                let buffer = gtk::TextBuffer::new(None);
                buffer.set_text(&node.shell);
                let view = gtk::TextView::with_buffer(&buffer);
                view.set_monospace(true);
                view.set_wrap_mode(gtk::WrapMode::WordChar);
                let scroll = gtk::ScrolledWindow::builder()
                    .child(&view)
                    .min_content_height(110)
                    .build();
                {
                    let weak = Rc::downgrade(self);
                    let id = id.clone();
                    buffer.connect_changed(move |buffer| {
                        if let Some(studio) = weak.upgrade() {
                            let text = buffer
                                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                                .to_string();
                            if let Some(node) = studio.flow.borrow_mut().node_mut(&id) {
                                node.shell = text;
                            }
                            studio.dirty.set(true);
                            studio.sync_node_views();
                        }
                    });
                }
                self.inspector.append(&label_text(if node.kind == NodeKind::Condition {
                    "Test command (exit 0 takes the success branch)"
                } else {
                    "Shell instructions"
                }));
                self.inspector.append(&scroll);
            }
            NodeKind::Script => {
                let path = entry(
                    &node
                        .script
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default(),
                    "/path/to/script.sh",
                );
                {
                    let weak = Rc::downgrade(self);
                    let id = id.clone();
                    path.connect_changed(move |entry| {
                        if let Some(studio) = weak.upgrade() {
                            let text = entry.text().to_string();
                            if let Some(node) = studio.flow.borrow_mut().node_mut(&id) {
                                node.script = (!text.trim().is_empty())
                                    .then(|| crate::paths::expand_user_path(&text));
                            }
                            studio.dirty.set(true);
                            studio.sync_node_views();
                        }
                    });
                }
                self.inspector.append(&field("Script", &path));
            }
            NodeKind::Subworkflow => {
                let library = self.library.borrow();
                let flows: Vec<(String, String)> = library
                    .workflows
                    .iter()
                    .filter(|w| w.id != self.flow.borrow().id)
                    .map(|w| (w.id.clone(), w.name.clone()))
                    .collect();
                drop(library);
                let names: Vec<&str> = flows.iter().map(|(_, name)| name.as_str()).collect();
                let dropdown = gtk::DropDown::from_strings(&names);
                if let Some(index) = flows.iter().position(|(id, _)| Some(id) == node.workflow_id.as_ref()) {
                    dropdown.set_selected(index as u32);
                }
                {
                    let weak = Rc::downgrade(self);
                    let id = id.clone();
                    dropdown.connect_selected_notify(move |dropdown| {
                        if let Some(studio) = weak.upgrade() {
                            let library = studio.library.borrow();
                            let flows: Vec<(String, String)> = library
                                .workflows
                                .iter()
                                .filter(|w| w.id != studio.flow.borrow().id)
                                .map(|w| (w.id.clone(), w.name.clone()))
                                .collect();
                            if let Some((workflow_id, _)) = flows.get(dropdown.selected() as usize) {
                                let workflow_id = workflow_id.clone();
                                drop(library);
                                if let Some(node) = studio.flow.borrow_mut().node_mut(&id) {
                                    node.workflow_id = Some(workflow_id);
                                }
                                studio.dirty.set(true);
                                studio.sync_node_views();
                            }
                        }
                    });
                }
                self.inspector.append(&field("Workflow", &dropdown));
            }
            NodeKind::Delay => {
                let delay = gtk::SpinButton::with_range(50.0, 3_600_000.0, 50.0);
                delay.set_value(node.delay_ms as f64);
                {
                    let weak = Rc::downgrade(self);
                    let id = id.clone();
                    delay.connect_value_changed(move |spin| {
                        if let Some(studio) = weak.upgrade() {
                            if let Some(node) = studio.flow.borrow_mut().node_mut(&id) {
                                node.delay_ms = spin.value() as u64;
                            }
                            studio.dirty.set(true);
                            studio.sync_node_views();
                        }
                    });
                }
                self.inspector.append(&field("Delay (ms)", &delay));
            }
        }

        // Working directory, timeout, failure policy.
        let dir = entry(
            &node
                .working_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            "Current folder",
        );
        {
            let weak = Rc::downgrade(self);
            let id = id.clone();
            dir.connect_changed(move |entry| {
                if let Some(studio) = weak.upgrade() {
                    let text = entry.text().to_string();
                    if let Some(node) = studio.flow.borrow_mut().node_mut(&id) {
                        node.working_dir = (!text.trim().is_empty())
                            .then(|| crate::paths::expand_user_path(&text));
                    }
                    studio.dirty.set(true);
                }
            });
        }
        self.inspector.append(&field("Working directory", &dir));

        let timeout = gtk::SpinButton::with_range(0.0, 86_400.0, 1.0);
        timeout.set_value(node.timeout_secs as f64);
        {
            let weak = Rc::downgrade(self);
            let id = id.clone();
            timeout.connect_value_changed(move |spin| {
                if let Some(studio) = weak.upgrade() {
                    if let Some(node) = studio.flow.borrow_mut().node_mut(&id) {
                        node.timeout_secs = spin.value() as u64;
                    }
                    studio.dirty.set(true);
                }
            });
        }
        self.inspector.append(&field("Timeout (s, 0 = none)", &timeout));

        let failure = gtk::DropDown::from_strings(
            &FailurePolicy::all()
                .iter()
                .map(|p| p.label())
                .collect::<Vec<_>>(),
        );
        failure.set_selected(
            FailurePolicy::all()
                .iter()
                .position(|p| *p == node.failure)
                .unwrap_or(0) as u32,
        );
        {
            let weak = Rc::downgrade(self);
            let id = id.clone();
            failure.connect_selected_notify(move |dropdown| {
                if let Some(studio) = weak.upgrade() {
                    let policies = FailurePolicy::all();
                    if let Some(policy) = policies.get(dropdown.selected() as usize) {
                        if let Some(node) = studio.flow.borrow_mut().node_mut(&id) {
                            node.failure = *policy;
                        }
                        studio.dirty.set(true);
                    }
                }
            });
        }
        self.inspector.append(&field("On failure", &failure));

        let env_text = node
            .env
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("\n");
        let env_buffer = gtk::TextBuffer::new(None);
        env_buffer.set_text(&env_text);
        let env_view = gtk::TextView::with_buffer(&env_buffer);
        env_view.set_monospace(true);
        let env_scroll = gtk::ScrolledWindow::builder()
            .child(&env_view)
            .min_content_height(56)
            .max_content_height(110)
            .build();
        {
            let weak = Rc::downgrade(self);
            let id = id.clone();
            env_buffer.connect_changed(move |buffer| {
                if let Some(studio) = weak.upgrade() {
                    let text = buffer
                        .text(&buffer.start_iter(), &buffer.end_iter(), false)
                        .to_string();
                    if let Some(node) = studio.flow.borrow_mut().node_mut(&id) {
                        node.env = parse_kv(&text);
                    }
                    studio.dirty.set(true);
                }
            });
        }
        self.inspector.append(&field("Environment (KEY=VALUE)", &env_scroll));

        let outputs = entry(&node.outputs.join(", "), "build_directory, version");
        {
            let weak = Rc::downgrade(self);
            let id = id.clone();
            outputs.connect_changed(move |entry| {
                if let Some(studio) = weak.upgrade() {
                    if let Some(node) = studio.flow.borrow_mut().node_mut(&id) {
                        node.outputs = entry
                            .text()
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                    studio.dirty.set(true);
                }
            });
        }
        self.inspector.append(&field("Outputs (NAME=VALUE)", &outputs));

        // Dependencies.
        self.inspector.append(&section("DEPENDENCIES"));
        let flow = self.flow.borrow();
        let incoming: Vec<(String, String, EdgeWhen)> = flow
            .edges
            .iter()
            .filter(|edge| edge.to == id)
            .map(|edge| {
                let source = flow
                    .node(&edge.from)
                    .map(|n| {
                        if n.name.trim().is_empty() {
                            n.id.clone()
                        } else {
                            n.name.clone()
                        }
                    })
                    .unwrap_or_else(|| edge.from.clone());
                (edge.id.clone(), source, edge.when)
            })
            .collect();
        let candidates: Vec<(String, String)> = flow
            .nodes
            .iter()
            .filter(|n| n.id != id)
            .map(|n| (n.id.clone(), n.name.clone()))
            .collect();
        drop(flow);
        for (edge_id, source, when) in incoming {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let label = gtk::Label::new(Some(&format!("{} ({})", source, when.label())));
            label.set_xalign(0.0);
            label.set_hexpand(true);
            label.set_ellipsize(pango::EllipsizeMode::End);
            row.append(&label);
            let toggle = gtk::Button::with_label(if when == EdgeWhen::OnFailure { "On success" } else { "On failure" });
            toggle.add_css_class("flat");
            toggle.add_css_class("tiny");
            {
                let weak = Rc::downgrade(self);
                let edge_id = edge_id.clone();
                toggle.connect_clicked(move |_| {
                    if let Some(studio) = weak.upgrade() {
                        studio.snapshot();
                        if let Some(edge) = studio
                            .flow
                            .borrow_mut()
                            .edges
                            .iter_mut()
                            .find(|e| e.id == edge_id)
                        {
                            edge.when = if edge.when == EdgeWhen::OnFailure {
                                EdgeWhen::Always
                            } else {
                                EdgeWhen::OnFailure
                            };
                        }
                        studio.dirty.set(true);
                        studio.refresh_inspector();
                        studio.relayout();
                    }
                });
            }
            row.append(&toggle);
            let remove = gtk::Button::from_icon_name("list-remove-symbolic");
            remove.add_css_class("flat");
            {
                let weak = Rc::downgrade(self);
                let edge_id = edge_id.clone();
                remove.connect_clicked(move |_| {
                    if let Some(studio) = weak.upgrade() {
                        studio.snapshot();
                        studio.flow.borrow_mut().remove_edge(&edge_id);
                        studio.dirty.set(true);
                        studio.refresh_inspector();
                        studio.relayout();
                    }
                });
            }
            row.append(&remove);
            self.inspector.append(&row);
        }
        if candidates.is_empty() {
            let hint = gtk::Label::new(Some("Add another node to create dependencies."));
            hint.add_css_class("tiny");
            hint.add_css_class("dim");
            hint.set_xalign(0.0);
            self.inspector.append(&hint);
        } else {
            let names: Vec<&str> = candidates.iter().map(|(_, name)| name.as_str()).collect();
            let dropdown = gtk::DropDown::from_strings(&names);
            let add = gtk::Button::with_label("Add");
            add.add_css_class("pill-button");
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            row.append(&dropdown);
            row.append(&add);
            {
                let weak = Rc::downgrade(self);
                let node_id = id.clone();
                let candidates = candidates.clone();
                let dropdown = dropdown.clone();
                add.connect_clicked(move |_| {
                    let Some(studio) = weak.upgrade() else { return };
                    let Some((from, name)) = candidates.get(dropdown.selected() as usize) else { return };
                    if graph::would_cycle(&studio.flow.borrow(), from, &node_id) {
                        studio.status_label.set_text(&format!(
                            "“{name}” already depends on this node — that would create a cycle."
                        ));
                        return;
                    }
                    studio.snapshot();
                    if studio
                        .flow
                        .borrow_mut()
                        .add_edge(from, &node_id, EdgeWhen::Always)
                        .is_some()
                    {
                        studio.dirty.set(true);
                        studio.refresh_inspector();
                        studio.relayout();
                    }
                });
            }
            self.inspector.append(&row);
        }

        // Node actions.
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_margin_top(8);
        let duplicate = gtk::Button::with_label("Duplicate");
        duplicate.add_css_class("flat");
        {
            let weak = Rc::downgrade(self);
            let node_id = id.clone();
            duplicate.connect_clicked(move |_| {
                if let Some(studio) = weak.upgrade() {
                    studio.duplicate_node(&node_id);
                }
            });
        }
        actions.append(&duplicate);
        let delete = gtk::Button::with_label("Delete node");
        delete.add_css_class("destructive-action");
        {
            let weak = Rc::downgrade(self);
            let id = id.clone();
            delete.connect_clicked(move |_| {
                if let Some(studio) = weak.upgrade() {
                    studio.snapshot();
                    studio.flow.borrow_mut().remove_node(&id);
                    *studio.selected.borrow_mut() = None;
                    studio.dirty.set(true);
                    studio.rebuild_canvas();
                    studio.refresh_inspector();
                }
            });
        }
        actions.append(&delete);
        self.inspector.append(&actions);

        // Live execution detail for the selected node.
        let status = self
            .statuses
            .borrow()
            .get(&id)
            .copied()
            .unwrap_or(NodeStatus::Pending);
        self.inspector.append(&section(&format!("EXECUTION · {}", status.label().to_uppercase())));
        let report = self.last_report.borrow();
        if let Some(node_report) = report
            .as_ref()
            .and_then(|r| r.nodes.iter().find(|n| n.node == id))
        {
            let detail = gtk::Label::new(Some(&format!(
                "{}{}{}",
                node_report.detail,
                node_report
                    .exit_code
                    .map(|code| format!(" · exit {code}"))
                    .unwrap_or_default(),
                if node_report.finished > node_report.started {
                    format!(" · {}s", node_report.finished - node_report.started)
                } else {
                    String::new()
                }
            )));
            detail.set_wrap(true);
            detail.set_xalign(0.0);
            detail.add_css_class("tiny");
            self.inspector.append(&detail);
        }
        drop(report);
        if let Some(handle) = self.run.borrow().as_ref() {
            if self.statuses.borrow().get(&id).copied() == Some(NodeStatus::Running) {
                let stop = gtk::Button::with_label("Cancel this task");
                stop.add_css_class("destructive-action");
                let control = handle.control.clone();
                let node_id = id.clone();
                stop.connect_clicked(move |_| {
                    control.cancel_node(&node_id);
                });
                self.inspector.append(&stop);
            }
        }

        let output = self.outputs.borrow().get(&id).cloned().unwrap_or_default();
        let buffer = gtk::TextBuffer::new(None);
        buffer.set_text(&output);
        let view = gtk::TextView::with_buffer(&buffer);
        view.set_monospace(true);
        view.set_editable(false);
        view.set_wrap_mode(gtk::WrapMode::WordChar);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&view)
            .min_content_height(110)
            .build();
        scroll.add_css_class("wf-output");
        self.inspector.append(&scroll);
        let hint = gtk::Label::new(Some(
            "Commands are never run by selecting them. “Run” asks for confirmation and \
             then executes the whole graph with your user account’s permissions.",
        ));
        hint.set_wrap(true);
        hint.set_xalign(0.0);
        hint.add_css_class("tiny");
        hint.add_css_class("dim");
        self.inspector.append(&hint);
    }

    fn snapshot(&self) {
        let flow = self.flow.borrow().clone();
        let mut stack = self.undo.borrow_mut();
        if stack.len() >= 60 {
            stack.remove(0);
        }
        stack.push(flow);
        self.redo.borrow_mut().clear();
    }

    fn restore(self: &Rc<Self>, flow: Workflow) {
        *self.flow.borrow_mut() = flow;
        if self
            .selected
            .borrow()
            .as_deref()
            .map(|id| self.flow.borrow().node(id).is_none())
            .unwrap_or(false)
        {
            *self.selected.borrow_mut() = None;
        }
        self.dirty.set(true);
        self.rebuild_canvas();
        self.refresh_inspector();
        self.update_title();
    }

    fn undo(self: &Rc<Self>) {
        let previous = self.undo.borrow_mut().pop();
        let Some(previous) = previous else {
            self.status_label.set_text("Nothing to undo.");
            return;
        };
        let current = self.flow.borrow().clone();
        self.redo.borrow_mut().push(current);
        self.restore(previous);
        self.status_label.set_text("Undone.");
    }

    fn redo(self: &Rc<Self>) {
        let next = self.redo.borrow_mut().pop();
        let Some(next) = next else {
            self.status_label.set_text("Nothing to redo.");
            return;
        };
        let current = self.flow.borrow().clone();
        self.undo.borrow_mut().push(current);
        self.restore(next);
        self.status_label.set_text("Redone.");
    }

    fn add_node(self: &Rc<Self>) {
        self.snapshot();
        let offset = self.flow.borrow().nodes.len() as f64;
        let mut node = Node {
            name: format!("Task {}", offset as usize + 1),
            kind: NodeKind::Shell,
            shell: "echo \"task\"".into(),
            ..Default::default()
        };
        node.layout = (
            graph::MARGIN + (offset % 3.0) * graph::COLUMN_WIDTH,
            graph::MARGIN + (offset / 3.0) * graph::ROW_HEIGHT,
        );
        let id = node.id.clone();
        self.flow.borrow_mut().nodes.push(node);
        self.dirty.set(true);
        self.rebuild_canvas();
        self.select_node(&id);
    }

    fn duplicate_node(self: &Rc<Self>, id: &str) {
        self.snapshot();
        let Some(source) = self.flow.borrow().node(id).cloned() else { return };
        let mut copy = source.clone();
        copy.id = crate::automation::model::new_id();
        copy.name = format!("{} copy", source.name);
        copy.layout = (source.layout.0 + 32.0, source.layout.1 + 96.0);
        let new_id = copy.id.clone();
        self.flow.borrow_mut().nodes.push(copy);
        self.dirty.set(true);
        self.rebuild_canvas();
        self.select_node(&new_id);
    }

    // -----------------------------------------------------------------
    // Persistence and execution
    // -----------------------------------------------------------------

    fn update_title(&self) {
        let flow = self.flow.borrow();
        self.window.set_title(Some(&format!(
            "Automation — {}{}",
            if flow.name.trim().is_empty() { "Untitled workflow" } else { &flow.name },
            if self.dirty.get() { " •" } else { "" }
        )));
    }

    fn save(self: &Rc<Self>) {
        let validation = graph::validate(&self.flow.borrow());
        let mut flow = self.flow.borrow().clone();
        if flow.scope == Scope::Project && flow.project.is_none() {
            flow.project = self.project.clone();
        }
        match store::save_workflow(&flow) {
            Ok(()) => {
                self.dirty.set(false);
                self.update_title();
                self.library.replace(store::load(self.project.as_deref()));
                self.rebuild_library();
                let warnings = if validation.warnings.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", validation.summary())
                };
                self.status_label
                    .set_text(&format!("Saved “{}”{warnings}.", flow.name));
            }
            Err(err) => self.status_label.set_text(&err),
        }
    }

    fn validate_now(&self) {
        let report = graph::validate(&self.flow.borrow());
        if report.ok() {
            self.status_label.set_text(&format!("Valid · {}", report.summary()));
        } else {
            self.status_label.set_text(&format!("Invalid · {}", report.summary()));
        }
    }

    fn start_run(self: &Rc<Self>) {
        if self.run.borrow().is_some() {
            self.status_label.set_text("A workflow is already running. Cancel it first.");
            return;
        }
        let flow = self.flow.borrow().clone();
        let report = graph::validate(&flow);
        if !report.ok() {
            self.status_label.set_text(&format!("Cannot run · {}", report.summary()));
            return;
        }
        let mut destructive = Vec::new();
        {
            let library = self.library.borrow();
            for node in &flow.nodes {
                if let Some(command) = node
                    .command_id
                    .as_ref()
                    .and_then(|id| library.command(id))
                {
                    if command.destructive {
                        destructive.push(node.name.clone());
                    }
                }
                if node.kind == NodeKind::Shell && node.shell.contains("rm -rf") {
                    destructive.push(node.name.clone());
                }
            }
        }
        let detail = format!(
            "{} nodes will run with your user account’s permissions.\n\
             Maximum parallelism: {}.\n{}{}",
            flow.nodes.len(),
            flow.max_concurrency,
            if destructive.is_empty() {
                String::new()
            } else {
                format!(
                    "\nPotentially destructive nodes: {}.\n",
                    destructive.join(", ")
                )
            },
            "\nOnly continue if you trust every command in this workflow."
        );
        let weak = Rc::downgrade(self);
        let flow_for_run = flow.clone();
        crate::dialogs::confirm_for(
            &self.window,
            &self.app,
            &format!("Run “{}”?", flow.name),
            &detail,
            "Run workflow",
            !destructive.is_empty(),
            move |_| {
                if let Some(studio) = weak.upgrade() {
                    studio.begin_run(flow_for_run.clone());
                }
            },
        );
    }

    fn begin_run(self: &Rc<Self>, flow: Workflow) {
        let deps = engine::Deps {
            commands: self.library.borrow().command_map(),
            workflows: self.library.borrow().workflow_map(),
        };
        let ctx = ExecContext {
            cwd: self.project.clone().unwrap_or_else(crate::paths::home),
            variables: flow.variables.clone(),
        };
        match engine::execute(&flow, deps, ctx) {
            Ok(handle) => {
                self.statuses.borrow_mut().clear();
                self.outputs.borrow_mut().clear();
                self.last_report.borrow_mut().take();
                for node in &flow.nodes {
                    self.statuses
                        .borrow_mut()
                        .insert(node.id.clone(), NodeStatus::Pending);
                }
                self.sync_node_views();
                self.status_label
                    .set_text(&format!("Running… run {}", &handle.id[..8]));
                self.cancel_btn.set_sensitive(true);
                *self.run.borrow_mut() = Some(handle);
                self.refresh_inspector();
                self.poll_run();
            }
            Err(err) => self.status_label.set_text(&format!("Cannot run · {err}")),
        }
    }

    fn poll_run(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
            let Some(studio) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if studio.poll_events() {
                glib::ControlFlow::Continue
            } else {
                studio.poll_source.set(None);
                glib::ControlFlow::Break
            }
        });
        self.poll_source.set(Some(source));
    }

    /// Drain engine events. Returns false when the run has finished.
    fn poll_events(self: &Rc<Self>) -> bool {
        let mut finished: Option<ExecutionReport> = None;
        let events: Vec<Event> = match self.run.borrow().as_ref() {
            Some(handle) => handle.events.try_iter().collect(),
            None => return false,
        };
        let mut changed = false;
        let mut status_changed = false;
        for event in events {
            match event {
                Event::NodeStatus { node, status, detail } => {
                    self.statuses.borrow_mut().insert(node.clone(), status);
                    if !detail.is_empty() && status == NodeStatus::Failed {
                        let mut outputs = self.outputs.borrow_mut();
                        let entry = outputs.entry(node.clone()).or_default();
                        if !entry.contains(&detail) {
                            entry.push_str(&format!("\n[{status:?}] {detail}\n"));
                        }
                    }
                    changed = true;
                    status_changed = true;
                }
                Event::Output { node, stream, chunk } => {
                    let mut outputs = self.outputs.borrow_mut();
                    let entry = outputs.entry(node.clone()).or_default();
                    if entry.len() < 512 * 1024 {
                        if stream == StreamKind::Stderr && !entry.contains("--- stderr ---\n") {
                            entry.push_str("--- stderr ---\n");
                        }
                        entry.push_str(&chunk);
                    }
                    changed = true;
                }
                Event::Started { at } => {
                    self.status_label
                        .set_text(&format!("Started at {}", format_time(at % 86_400)));
                }
                Event::Finished { report } => {
                    finished = Some(*report);
                }
            }
        }
        if let Some(report) = finished {
            for node in &report.nodes {
                self.statuses.borrow_mut().insert(node.node.clone(), node.status);
                let mut outputs = self.outputs.borrow_mut();
                let entry = outputs.entry(node.node.clone()).or_default();
                if entry.trim().is_empty() {
                    *entry = node.stdout.clone();
                    if !node.stderr.is_empty() {
                        entry.push_str("--- stderr ---\n");
                        entry.push_str(&node.stderr);
                    }
                }
            }
            let summary = format!(
                "{} · {} tasks · {}s · history saved",
                report.status.label(),
                report.nodes.len(),
                report.finished.saturating_sub(report.started)
            );
            self.status_label.set_text(&summary);
            *self.last_report.borrow_mut() = Some(report);
            self.run.borrow_mut().take();
            self.cancel_btn.set_sensitive(false);
            self.sync_node_views();
            self.refresh_inspector();
            return false;
        }
        if changed {
            self.sync_node_views();
            let due = self
                .last_ui_refresh
                .get()
                .map(|last| last.elapsed() >= std::time::Duration::from_millis(250))
                .unwrap_or(true);
            if status_changed || due {
                self.last_ui_refresh.set(Some(std::time::Instant::now()));
                self.refresh_inspector();
            }
        }
        self.run.borrow().is_some()
    }

    fn cancel_run(&self, button: &gtk::Button) {
        if let Some(handle) = self.run.borrow().as_ref() {
            handle.cancel();
            button.set_sensitive(false);
            self.status_label
                .set_text("Cancelling — stopping running process groups…");
        }
    }

    /// Detach the polling loop from a closing window. The run itself continues
    /// on its own threads and still records history.
    fn detach(&self) {
        // Only the polling loop is removed. The engine threads, the run handle
        // and history recording stay alive, so closing the studio never
        // terminates a workflow.
        if let Some(source) = self.poll_source.take() {
            source.remove();
        }
    }
}

/// Parse `KEY=VALUE` lines into a variable map. Blank lines are ignored.
fn parse_kv(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            if !key.is_empty() {
                map.insert(key.to_string(), value.trim().to_string());
            }
        }
    }
    map
}

fn clear_box(container: &gtk::Box) {
    let mut child = container.first_child();
    while let Some(current) = child {
        let next = current.next_sibling();
        container.remove(&current);
        child = next;
    }
}

fn section(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("section-title");
    label.set_xalign(0.0);
    label.set_margin_top(8);
    label
}

fn label_text(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("tiny");
    label.add_css_class("dim");
    label.set_xalign(0.0);
    label
}

fn field<W: IsA<gtk::Widget>>(label: &str, widget: &W) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 1);
    row.set_margin_top(2);
    row.append(&label_text(label));
    widget.set_hexpand(true);
    row.append(widget);
    row
}

fn entry(text: &str, placeholder: &str) -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.set_text(text);
    entry.set_placeholder_text(Some(placeholder));
    entry
}

/// Format an amount of unix seconds as HH:MM:SS for history rows.
pub fn format_time(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let rest = seconds % 60;
    format!("{hours:02}:{minutes:02}:{rest:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_format_is_stable() {
        assert_eq!(format_time(0), "00:00:00");
        assert_eq!(format_time(3_661), "01:01:01");
    }

    #[test]
    fn node_status_css_classes_are_distinct() {
        let all = [
            NodeStatus::Pending,
            NodeStatus::Ready,
            NodeStatus::Running,
            NodeStatus::Succeeded,
            NodeStatus::Failed,
            NodeStatus::Skipped,
            NodeStatus::Cancelled,
        ];
        let mut seen = std::collections::HashSet::new();
        for status in all {
            assert!(seen.insert(status.css()));
        }
    }
}
