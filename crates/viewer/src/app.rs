//! UI-thread state: one [`Session`] per connected (or recently connected) R
//! session, each with its own window. Runs only on the GTK main thread.
use crate::plot_view::{Frame, PlotView};
use crate::render::{Job, Queue, Raster};
use crate::server::{ConnId, Event};
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use rplot_protocol::{ExportFormat, Size, ToSession, ToViewer};
use rplot_viewer::config::{Config, Decorations};
use rplot_viewer::log;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// Wait this long after the last size change before asking R to redraw.
const SETTLE: Duration = Duration::from_millis(75);
/// Show the "waiting for R" pill when a redraw takes longer than this.
const BUSY_PILL_AFTER: Duration = Duration::from_millis(300);
/// Controls fade out after this long without pointer movement.
const CONTROLS_IDLE: Duration = Duration::from_millis(1500);
/// How long the "deleted" toast offers Undo before the plot is removed in R.
const UNDO_SECONDS: u32 = 5;
const ZOOM_STEP: f64 = 1.25;
const ZOOM_RANGE: (f64, f64) = (0.25, 4.0);
pub const APP_ID: &str = "io.github.diorite.RPlot";

/// The newest SVG we have for a plot.
struct PlotSvg {
    rev: u32,
    size: Size,
    zoom: f64,
    svg: Arc<str>,
}

/// What we asked R for: (request id, plot, size, zoom).
type Asked = (u64, u32, Size, f64);

/// The widgets of a session's window.
struct Ui {
    window: adw::ApplicationWindow,
    view: PlotView,
    toasts: adw::ToastOverlay,
    /// Shown while a redraw is slow (step 4 of a resize).
    pill: gtk::Label,
    controls: gtk::Revealer,
    count: gtk::Label,
    menu: gtk::MenuButton,
    controls_hover: gtk::EventControllerMotion,
    prev: gio::SimpleAction,
    next: gio::SimpleAction,
}

struct Session {
    conn: ConnId,
    session_id: u64,
    label: String,
    tx: Option<mpsc::Sender<ToSession>>,
    /// R's plot history, oldest first.
    history: Vec<u32>,
    /// Deleted in the viewer, waiting for the Undo toast to expire.
    hidden: Vec<u32>,
    /// Removals we asked R for (history limit), so we ask once.
    trimming: HashSet<u32>,
    svgs: HashMap<u32, PlotSvg>,
    /// The plot the window shows.
    current: Option<u32>,
    zoom: f64,
    ui: Option<Ui>,
    pill_timer: Option<glib::SourceId>,
    controls_timer: Option<glib::SourceId>,
    settle: Option<glib::SourceId>,
    next_request: u64,
    /// Newest render request we sent, while unanswered.
    pending: Option<Asked>,
    /// Last (plot, size, zoom) we asked for. If the answer comes back at
    /// another size (R was busy, or still drawing), we don't ask again until R
    /// draws that plot anew (`PlotChanged`) or the size changes: no loops.
    last_asked: Option<(u32, Size, f64)>,
    /// PDF exports waiting for R: request id -> destination.
    exports: HashMap<u64, PathBuf>,
}

impl Session {
    fn new(conn: ConnId, session_id: u64, label: String, tx: mpsc::Sender<ToSession>) -> Self {
        Session {
            conn,
            session_id,
            label,
            tx: Some(tx),
            history: Vec::new(),
            hidden: Vec::new(),
            trimming: HashSet::new(),
            svgs: HashMap::new(),
            current: None,
            zoom: 1.0,
            ui: None,
            pill_timer: None,
            controls_timer: None,
            settle: None,
            next_request: 1,
            pending: None,
            last_asked: None,
            exports: HashMap::new(),
        }
    }

    /// Sets the outstanding request. Clearing it hides the busy pill.
    fn set_pending(&mut self, p: Option<Asked>) {
        if p.is_none() {
            if let Some(id) = self.pill_timer.take() {
                id.remove();
            }
            if let Some(ui) = &self.ui {
                ui.pill.set_visible(false);
            }
        }
        self.pending = p;
    }

    fn send(&self, msg: ToSession) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(msg);
        }
    }

    fn connected(&self) -> bool {
        self.tx.is_some()
    }

    fn request_id(&mut self) -> u64 {
        let id = self.next_request;
        self.next_request += 1;
        id
    }

    /// The plots the user can see: R's history minus the deleted ones.
    fn visible(&self) -> Vec<u32> {
        self.history
            .iter()
            .copied()
            .filter(|p| !self.hidden.contains(p))
            .collect()
    }

    /// (1-based position of the current plot, number of plots).
    fn position(&self) -> Option<(usize, usize)> {
        let vis = self.visible();
        let at = vis.iter().position(|p| Some(*p) == self.current)?;
        Some((at + 1, vis.len()))
    }

    /// Window title, plot counter and prev/next state.
    fn refresh(&self) {
        let Some(ui) = &self.ui else { return };
        let pos = self.position();
        let state = if self.connected() {
            ""
        } else {
            " (disconnected)"
        };
        let title_pos = pos.map(|(i, n)| format!(" — {i}/{n}")).unwrap_or_default();
        ui.window
            .set_title(Some(&format!("{}{title_pos}{state}", self.label)));
        let zoom = if (self.zoom - 1.0).abs() > 1e-9 {
            format!(" · {:.0}%", self.zoom * 100.0)
        } else {
            String::new()
        };
        let count = pos
            .map(|(i, n)| format!("{i} / {n}"))
            .unwrap_or_else(|| "0 / 0".into());
        ui.count.set_label(&format!("{count}{zoom}"));
        ui.prev.set_enabled(pos.is_some_and(|(i, _)| i > 1));
        ui.next.set_enabled(pos.is_some_and(|(i, n)| i < n));
    }

    fn toast(&self, text: &str) {
        if let Some(ui) = &self.ui {
            ui.toasts.add_toast(adw::Toast::new(text));
        }
    }
}

pub struct App {
    app: adw::Application,
    queue: Queue,
    config: Config,
    /// Keyed by the session ID R chose, so a session that reconnects to this
    /// viewer gets its window and history back.
    sessions: RefCell<HashMap<u64, Session>>,
    conns: RefCell<HashMap<ConnId, u64>>,
    /// Size of the most recently resized plot window. New sessions draw
    /// their first plot at this size: on a tiling compositor it is usually
    /// the size the new window will get, which saves a redraw.
    last_size: Cell<Option<(i32, i32)>>,
}

impl App {
    pub fn new(app: adw::Application, queue: Queue, config: Config) -> Rc<Self> {
        // Key bindings: one accelerator list per window action.
        for (name, keys) in config.keys.all() {
            let valid: Vec<&str> = keys
                .iter()
                .map(String::as_str)
                .filter(|k| {
                    let ok = gtk::accelerator_parse(*k).is_some();
                    if !ok {
                        eprintln!("rplot-viewer: ignoring unknown key {k:?} for {name}");
                    }
                    ok
                })
                .collect();
            app.set_accels_for_action(&format!("win.{name}"), &valid);
        }
        Rc::new(App {
            app,
            queue,
            config,
            sessions: RefCell::new(HashMap::new()),
            conns: RefCell::new(HashMap::new()),
            last_size: Cell::new(None),
        })
    }

    pub fn has_sessions(&self) -> bool {
        !self.sessions.borrow().is_empty()
    }

    fn default_size(&self) -> (i32, i32) {
        let [w, h] = self.config.default_size;
        (w as i32, h as i32)
    }

    pub fn handle_event(self: &Rc<Self>, ev: Event) {
        match ev {
            Event::Connected {
                conn,
                session_id,
                label,
                tx,
            } => {
                self.conns.borrow_mut().insert(conn, session_id);
                // R renders its first plot at the size the window will likely have.
                let (w, h) = self.last_size.get().unwrap_or_else(|| self.default_size());
                let mut size = Size {
                    width: w as f64,
                    height: h as f64,
                };
                let mut sessions = self.sessions.borrow_mut();
                if let Some(s) = sessions.get_mut(&session_id) {
                    // Reconnect: same window, same history.
                    log!("session {session_id:x} reconnected as connection {conn}");
                    s.conn = conn;
                    s.tx = Some(tx);
                    s.label = label;
                    s.set_pending(None);
                    s.last_asked = None;
                    if let Some(ui) = &s.ui {
                        let (vw, vh, _) = ui.view.current_size();
                        if vw > 0 && vh > 0 {
                            size = Size {
                                width: vw as f64,
                                height: vh as f64,
                            };
                        }
                    }
                    s.refresh();
                    s.send(ToSession::HelloAck { window_size: size });
                    return;
                }
                let session = Session::new(conn, session_id, label, tx);
                session.send(ToSession::HelloAck { window_size: size });
                sessions.insert(session_id, session);
            }
            Event::Message { conn, msg } => {
                let sid = self.conns.borrow().get(&conn).copied();
                if let Some(sid) = sid {
                    self.handle_message(sid, msg);
                }
            }
            Event::Disconnected { conn, reason } => {
                let Some(sid) = self.conns.borrow_mut().remove(&conn) else {
                    return;
                };
                if let Some(r) = reason {
                    log!("session {sid:x} disconnected: {r}");
                }
                let mut sessions = self.sessions.borrow_mut();
                let drop_it = match sessions.get_mut(&sid) {
                    // A newer connection of the same session already took over.
                    Some(s) if s.conn != conn => false,
                    Some(s) => {
                        s.tx = None;
                        s.set_pending(None);
                        for (_, path) in s.exports.drain() {
                            log!("export to {} lost with the session", path.display());
                        }
                        s.refresh();
                        // Keep plots viewable while the window is open.
                        s.ui.is_none()
                    }
                    None => false,
                };
                if drop_it {
                    sessions.remove(&sid);
                }
            }
        }
    }

    fn handle_message(self: &Rc<Self>, sid: u64, msg: ToViewer) {
        match msg {
            ToViewer::Hello { .. } => {}
            ToViewer::History { plots, .. } => {
                let mut sessions = self.sessions.borrow_mut();
                let Some(s) = sessions.get_mut(&sid) else {
                    return;
                };
                s.svgs.retain(|id, _| plots.contains(id));
                s.hidden.retain(|id| plots.contains(id));
                s.trimming.retain(|id| plots.contains(id));
                let old = std::mem::replace(&mut s.history, plots);
                self.trim_history(s);
                if s.current.is_some_and(|c| !s.visible().contains(&c)) {
                    s.current = nearest_remaining(&old, &s.visible(), s.current);
                    self.show_current(s);
                } else {
                    s.refresh();
                }
            }
            ToViewer::PlotChanged {
                plot_id,
                rev,
                size,
                zoom,
                svg,
            } => {
                self.accept_svg(sid, plot_id, rev, size, zoom, svg, true);
            }
            ToViewer::RenderResult {
                request_id,
                plot_id,
                rev,
                size,
                zoom,
                svg,
            } => {
                if let Some(s) = self.sessions.borrow_mut().get_mut(&sid) {
                    if s.pending.is_some_and(|(id, ..)| id == request_id) {
                        s.set_pending(None);
                    }
                }
                self.accept_svg(sid, plot_id, rev, size, zoom, svg, false);
            }
            ToViewer::Exported { request_id, result } => {
                let path = self
                    .sessions
                    .borrow_mut()
                    .get_mut(&sid)
                    .and_then(|s| s.exports.remove(&request_id));
                let Some(path) = path else { return };
                match result {
                    Ok(bytes) => self.write_file(sid, path, move || Ok(bytes)),
                    Err(e) => {
                        if let Some(s) = self.sessions.borrow().get(&sid) {
                            s.toast(&format!("Could not save PDF: {e}"));
                        }
                    }
                }
            }
            ToViewer::PlotRemoved { plot_id } => {
                let mut sessions = self.sessions.borrow_mut();
                let Some(s) = sessions.get_mut(&sid) else {
                    return;
                };
                s.svgs.remove(&plot_id);
                let old = s.visible();
                s.history.retain(|p| *p != plot_id);
                s.hidden.retain(|p| *p != plot_id);
                if s.current == Some(plot_id) {
                    s.current = nearest_remaining(&old, &s.visible(), s.current);
                    self.show_current(s);
                } else {
                    s.refresh();
                }
            }
            ToViewer::Busy { request_id } => {
                log!("session {sid:x}: request {request_id} busy");
            }
            ToViewer::DeviceActive(active) => {
                log!("session {sid:x}: device active = {active}");
            }
            ToViewer::SessionClosed => {
                log!("session {sid:x}: device closed");
            }
        }
    }

    /// With a history limit, asks R to drop the oldest plots beyond it.
    fn trim_history(&self, s: &mut Session) {
        let limit = self.config.history_limit;
        if limit == 0 {
            return;
        }
        let vis = s.visible();
        if vis.len() <= limit {
            return;
        }
        for &id in &vis[..vis.len() - limit] {
            if s.current != Some(id) && s.trimming.insert(id) {
                s.send(ToSession::RemovePlot { plot_id: id });
            }
        }
    }

    /// Stores a new SVG for a plot and, if it is what the window shows (or
    /// should show), rasterizes it.
    #[allow(clippy::too_many_arguments)]
    fn accept_svg(
        self: &Rc<Self>,
        sid: u64,
        plot_id: u32,
        rev: u32,
        size: Size,
        zoom: f64,
        svg: String,
        is_new_plot: bool,
    ) {
        let mut sessions = self.sessions.borrow_mut();
        let Some(s) = sessions.get_mut(&sid) else {
            return;
        };
        if let Some(p) = s.svgs.get(&plot_id) {
            if p.rev > rev {
                return; // out of date
            }
            if p.rev == rev && same(p.size, size) && p.zoom == zoom && *p.svg == *svg {
                return; // already have exactly this
            }
        }
        s.svgs.insert(
            plot_id,
            PlotSvg {
                rev,
                size,
                zoom,
                svg: Arc::from(svg),
            },
        );
        if !s.history.contains(&plot_id) {
            s.history.push(plot_id);
        }
        if s.hidden.contains(&plot_id) {
            return;
        }
        if is_new_plot {
            if s.last_asked.is_some_and(|(pid, ..)| pid == plot_id) {
                s.last_asked = None;
            }
            // Jump to a new plot unless the user is browsing older ones and
            // asked not to be interrupted (follow_newest = false).
            let vis = s.visible();
            let prev_newest = vis.iter().rev().find(|p| **p != plot_id).copied();
            let at_end =
                s.current.is_none() || s.current == Some(plot_id) || s.current == prev_newest;
            if self.config.follow_newest || at_end {
                s.current = Some(plot_id);
            }
        } else if s.current.is_none() {
            s.current = Some(plot_id);
        }
        if s.current != Some(plot_id) {
            s.refresh();
            return;
        }
        if s.ui.is_none() {
            drop(sessions);
            self.open_window(sid);
            sessions = self.sessions.borrow_mut();
        }
        let Some(s) = sessions.get_mut(&sid) else {
            return;
        };
        s.refresh();
        self.queue_render(s);
        // If R drew at a size other than the window's, ask for the right one.
        self.request_if_size_differs(s);
    }

    /// After the current plot changed: counter, raster from the cached SVG if
    /// any (shown scaled until the right size arrives), and a request.
    fn show_current(self: &Rc<Self>, s: &mut Session) {
        s.refresh();
        match s.current {
            None => {
                if let Some(ui) = &s.ui {
                    ui.view.clear_frame();
                }
            }
            Some(_) => {
                self.queue_render(s);
                self.request_if_size_differs(s);
            }
        }
    }

    fn navigate(self: &Rc<Self>, sid: u64, nav: Nav) {
        let mut sessions = self.sessions.borrow_mut();
        let Some(s) = sessions.get_mut(&sid) else {
            return;
        };
        let vis = s.visible();
        let n = vis.len();
        if n == 0 {
            return;
        }
        let at = s
            .current
            .and_then(|c| vis.iter().position(|p| *p == c))
            .unwrap_or(n - 1);
        let to = match nav {
            Nav::Prev => at.saturating_sub(1),
            Nav::Next => (at + 1).min(n - 1),
            Nav::First => 0,
            Nav::Last => n - 1,
        };
        if to == at && s.current.is_some() {
            return;
        }
        s.current = vis.get(to).copied();
        log!(
            "session {sid:x}: showing plot {:?} ({}/{n})",
            s.current,
            to + 1
        );
        self.show_current(s);
    }

    fn queue_render(&self, s: &Session) {
        let (Some(id), Some(ui)) = (s.current, s.ui.as_ref()) else {
            return;
        };
        let Some(p) = s.svgs.get(&id) else { return };
        let (_, _, scale) = ui.view.current_size();
        self.queue.push(Job {
            slot: s.session_id,
            plot_id: id,
            rev: p.rev,
            svg: p.svg.clone(),
            scale,
        });
    }

    fn request_if_size_differs(self: &Rc<Self>, s: &mut Session) {
        let (Some(id), Some(ui)) = (s.current, s.ui.as_ref()) else {
            return;
        };
        let (w, h, _) = ui.view.current_size();
        if w <= 0 || h <= 0 || !s.connected() {
            return;
        }
        let want = Size {
            width: w as f64,
            height: h as f64,
        };
        let zoom = s.zoom;
        if s.svgs
            .get(&id)
            .is_some_and(|p| same(p.size, want) && p.zoom == zoom)
        {
            return;
        }
        let asked = |pid: u32, sz: Size, z: f64| pid == id && same(sz, want) && z == zoom;
        if s.pending.is_some_and(|(_, pid, sz, z)| asked(pid, sz, z))
            || s.last_asked.is_some_and(|(pid, sz, z)| asked(pid, sz, z))
        {
            return;
        }
        let request_id = s.request_id();
        s.set_pending(Some((request_id, id, want, zoom)));
        s.last_asked = Some((id, want, zoom));
        // Step 4 of a resize: if R hasn't answered in a moment, say so.
        let weak_app = Rc::downgrade(self);
        let sid = s.session_id;
        s.pill_timer = Some(glib::timeout_add_local_once(BUSY_PILL_AFTER, move || {
            let Some(app) = weak_app.upgrade() else {
                return;
            };
            let mut sessions = app.sessions.borrow_mut();
            if let Some(s) = sessions.get_mut(&sid) {
                s.pill_timer = None;
                if s.pending.is_some_and(|(id, ..)| id == request_id) {
                    if let Some(ui) = &s.ui {
                        ui.pill.set_visible(true);
                    }
                }
            }
        }));
        log!(
            "session {sid:x}: request #{request_id} plot {id} at {}x{} zoom {zoom}",
            want.width,
            want.height
        );
        s.send(ToSession::RenderRequest {
            request_id,
            plot_id: id,
            size: want,
            zoom,
        });
    }

    pub fn handle_raster(&self, r: Raster) {
        let sessions = self.sessions.borrow();
        let Some(s) = sessions.get(&r.slot) else {
            return;
        };
        let Some(ui) = &s.ui else { return };
        if s.current != Some(r.plot_id) {
            return;
        }
        // Never replace a frame with an older revision of the same plot.
        if let Some(f) = ui.view.frame() {
            if f.plot_id == r.plot_id && f.rev > r.rev {
                return;
            }
        }
        let pixels = glib::Bytes::from_owned(r.pixels);
        let texture = gdk::MemoryTexture::new(
            r.width as i32,
            r.height as i32,
            gdk::MemoryFormat::R8g8b8a8Premultiplied,
            &pixels,
            r.width as usize * 4,
        );
        let [cr, cg, cb, ca] = r.background;
        let background = gdk::RGBA::new(
            cr as f32 / 255.0,
            cg as f32 / 255.0,
            cb as f32 / 255.0,
            ca as f32 / 255.0,
        );
        log!(
            "session {:x}: plot {} rev {} rasterized {}x{} in {:.1} ms",
            r.slot,
            r.plot_id,
            r.rev,
            r.width,
            r.height,
            r.render_ms
        );
        ui.view.set_frame(Frame {
            texture,
            pixels,
            plot_id: r.plot_id,
            rev: r.rev,
            scale: r.scale,
            background,
        });
    }

    fn open_window(self: &Rc<Self>, sid: u64) {
        let view = PlotView::default();

        let pill = gtk::Label::builder()
            .label("Waiting for R…")
            .halign(gtk::Align::End)
            .valign(gtk::Align::End)
            .margin_end(12)
            .margin_bottom(12)
            .can_target(false)
            .visible(false)
            .build();
        pill.add_css_class("rplot-pill");

        let (controls, count, menu) = build_controls();
        let controls_hover = gtk::EventControllerMotion::new();
        if let Some(child) = controls.child() {
            child.add_controller(controls_hover.clone());
        }

        let overlay = gtk::Overlay::builder().child(&view).build();
        overlay.add_overlay(&controls);
        overlay.add_overlay(&pill);
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&overlay));

        let (w, h) = self.default_size();
        let window = adw::ApplicationWindow::builder()
            .application(&self.app)
            .default_width(w)
            .default_height(h)
            .content(&toasts)
            .decorated(self.config.decorations == Decorations::Client)
            .build();
        window.add_css_class("rplot-window");

        // Window actions; their keys come from the config (App::new).
        let mut prev = None;
        let mut next = None;
        for name in [
            "previous",
            "next",
            "first",
            "last",
            "copy",
            "save",
            "zoom-in",
            "zoom-out",
            "zoom-reset",
            "delete",
            "fullscreen",
            "close",
        ] {
            let action = gio::SimpleAction::new(name, None);
            let weak_app = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(app) = weak_app.upgrade() {
                    app.run_action(sid, name);
                }
            });
            window.add_action(&action);
            match name {
                "previous" => prev = Some(action),
                "next" => next = Some(action),
                _ => {}
            }
        }
        let (Some(prev), Some(next)) = (prev, next) else {
            return;
        };

        // Controls fade in on pointer movement, out when it stops.
        let motion = gtk::EventControllerMotion::new();
        let weak_app = Rc::downgrade(self);
        motion.connect_motion(move |_, _, _| {
            if let Some(app) = weak_app.upgrade() {
                app.poke_controls(sid);
            }
        });
        let weak_app = Rc::downgrade(self);
        motion.connect_enter(move |_, _, _| {
            if let Some(app) = weak_app.upgrade() {
                app.poke_controls(sid);
            }
        });
        let weak_app = Rc::downgrade(self);
        motion.connect_leave(move |_| {
            if let Some(app) = weak_app.upgrade() {
                app.hide_controls(sid, false);
            }
        });
        overlay.add_controller(motion);

        let weak_app = Rc::downgrade(self);
        view.connect_resized(move |w, h, _| {
            let Some(app) = weak_app.upgrade() else {
                return;
            };
            app.last_size.set(Some((w, h)));
            app.on_resized(sid);
        });

        let weak_app = Rc::downgrade(self);
        window.connect_close_request(move |_| {
            if let Some(app) = weak_app.upgrade() {
                app.on_window_closed(sid);
            }
            glib::Propagation::Proceed
        });

        if let Some(s) = self.sessions.borrow_mut().get_mut(&sid) {
            s.ui = Some(Ui {
                window: window.clone(),
                view,
                toasts,
                pill,
                controls,
                count,
                menu,
                controls_hover,
                prev,
                next,
            });
            s.refresh();
        }
        // Mapping a new window is the only time we present; plot updates
        // never ask for focus.
        window.present();
    }

    fn run_action(self: &Rc<Self>, sid: u64, name: &str) {
        match name {
            "previous" => self.navigate(sid, Nav::Prev),
            "next" => self.navigate(sid, Nav::Next),
            "first" => self.navigate(sid, Nav::First),
            "last" => self.navigate(sid, Nav::Last),
            "copy" => self.copy(sid),
            "save" => self.save(sid),
            "zoom-in" => self.zoom(sid, |z| z * ZOOM_STEP),
            "zoom-out" => self.zoom(sid, |z| z / ZOOM_STEP),
            "zoom-reset" => self.zoom(sid, |_| 1.0),
            "delete" => self.delete(sid),
            "fullscreen" => {
                // Clone first: changing the window must not happen while
                // `sessions` is borrowed.
                let window = self
                    .sessions
                    .borrow()
                    .get(&sid)
                    .and_then(|s| s.ui.as_ref().map(|ui| ui.window.clone()));
                if let Some(w) = window {
                    w.set_fullscreened(!w.is_fullscreen());
                }
            }
            "close" => {
                let window = self
                    .sessions
                    .borrow()
                    .get(&sid)
                    .and_then(|s| s.ui.as_ref().map(|ui| ui.window.clone()));
                if let Some(w) = window {
                    w.close();
                }
            }
            _ => {}
        }
    }

    /// Shows the controls and restarts their fade-out timer.
    fn poke_controls(self: &Rc<Self>, sid: u64) {
        let mut sessions = self.sessions.borrow_mut();
        let Some(s) = sessions.get_mut(&sid) else {
            return;
        };
        let Some(ui) = &s.ui else { return };
        ui.controls.set_reveal_child(true);
        if let Some(t) = s.controls_timer.take() {
            t.remove();
        }
        let weak_app = Rc::downgrade(self);
        s.controls_timer = Some(glib::timeout_add_local_once(CONTROLS_IDLE, move || {
            if let Some(app) = weak_app.upgrade() {
                if let Some(s) = app.sessions.borrow_mut().get_mut(&sid) {
                    s.controls_timer = None;
                }
                app.hide_controls(sid, true);
            }
        }));
    }

    /// Fades the controls out, unless the pointer is on them or their menu is
    /// open (then, after a timeout, check again later).
    fn hide_controls(self: &Rc<Self>, sid: u64, from_timer: bool) {
        let busy = {
            let sessions = self.sessions.borrow();
            let Some(ui) = sessions.get(&sid).and_then(|s| s.ui.as_ref()) else {
                return;
            };
            let busy = ui.controls_hover.contains_pointer() || ui.menu.is_active();
            if !busy {
                ui.controls.set_reveal_child(false);
            }
            busy
        };
        if busy && from_timer {
            self.poke_controls(sid);
        }
    }

    fn zoom(self: &Rc<Self>, sid: u64, f: impl Fn(f64) -> f64) {
        let mut sessions = self.sessions.borrow_mut();
        let Some(s) = sessions.get_mut(&sid) else {
            return;
        };
        let z = f(s.zoom).clamp(ZOOM_RANGE.0, ZOOM_RANGE.1);
        // Snap to 100% when stepping across it.
        let z = if (z - 1.0).abs() < 0.01 { 1.0 } else { z };
        if z == s.zoom {
            return;
        }
        if !s.connected() {
            s.toast("Zoom needs the R session");
            return;
        }
        s.zoom = z;
        s.refresh();
        self.request_if_size_differs(s);
    }

    fn copy(&self, sid: u64) {
        let sessions = self.sessions.borrow();
        let Some(s) = sessions.get(&sid) else { return };
        let Some(ui) = &s.ui else { return };
        let Some(frame) = ui.view.frame() else {
            return;
        };
        // GTK offers the texture as PNG (and other image types) on demand.
        ui.window.clipboard().set_texture(&frame.texture);
        s.toast("Copied plot as PNG");
    }

    /// Deletes the current plot from the history, with Undo. R removes it
    /// only when the toast goes away without Undo.
    fn delete(self: &Rc<Self>, sid: u64) {
        let mut sessions = self.sessions.borrow_mut();
        let Some(s) = sessions.get_mut(&sid) else {
            return;
        };
        let Some(id) = s.current else { return };
        let old = s.visible();
        s.hidden.push(id);
        s.current = nearest_remaining(&old, &s.visible(), Some(id));
        self.show_current(s);
        let Some(ui) = &s.ui else { return };
        let toast = adw::Toast::builder()
            .title("Plot deleted")
            .button_label("Undo")
            .timeout(UNDO_SECONDS)
            .build();
        let undone = Rc::new(Cell::new(false));
        let weak_app = Rc::downgrade(self);
        let u = undone.clone();
        toast.connect_button_clicked(move |_| {
            u.set(true);
            let Some(app) = weak_app.upgrade() else {
                return;
            };
            let mut sessions = app.sessions.borrow_mut();
            if let Some(s) = sessions.get_mut(&sid) {
                s.hidden.retain(|p| *p != id);
                if s.history.contains(&id) {
                    s.current = Some(id);
                    app.show_current(s);
                }
            }
        });
        let weak_app = Rc::downgrade(self);
        toast.connect_dismissed(move |_| {
            if undone.get() {
                return;
            }
            let Some(app) = weak_app.upgrade() else {
                return;
            };
            let sessions = app.sessions.borrow();
            if let Some(s) = sessions.get(&sid) {
                if s.hidden.contains(&id) {
                    // R confirms with PlotRemoved and a new History.
                    s.send(ToSession::RemovePlot { plot_id: id });
                }
            }
        });
        ui.toasts.add_toast(toast);
    }

    fn save(self: &Rc<Self>, sid: u64) {
        let (window, n) = {
            let sessions = self.sessions.borrow();
            let Some(s) = sessions.get(&sid) else { return };
            let Some(ui) = &s.ui else { return };
            if s.current.is_none() {
                return;
            }
            (ui.window.clone(), s.position().map_or(1, |(i, _)| i))
        };
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        for (name, pattern) in [
            ("PNG image", "*.png"),
            ("SVG image", "*.svg"),
            ("PDF document", "*.pdf"),
        ] {
            let f = gtk::FileFilter::new();
            f.set_name(Some(name));
            f.add_pattern(pattern);
            filters.append(&f);
        }
        let dialog = gtk::FileDialog::builder()
            .title("Save Plot")
            .modal(true)
            .initial_name(format!("plot-{n}.png"))
            .filters(&filters)
            .build();
        let weak_app = Rc::downgrade(self);
        dialog.save(Some(&window), None::<&gio::Cancellable>, move |res| {
            let Ok(file) = res else { return }; // cancelled
            let Some(app) = weak_app.upgrade() else {
                return;
            };
            let Some(path) = file.path() else {
                if let Some(s) = app.sessions.borrow().get(&sid) {
                    s.toast("Can only save to a local file");
                }
                return;
            };
            app.save_to(sid, path);
        });
    }

    /// Writes the current plot to `path`, in the format its extension names
    /// (PNG if none).
    fn save_to(self: &Rc<Self>, sid: u64, mut path: PathBuf) {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        let ext = match ext.as_deref() {
            Some(e @ ("png" | "svg" | "pdf")) => e.to_string(),
            _ => {
                path.set_extension("png");
                "png".to_string()
            }
        };
        let mut sessions = self.sessions.borrow_mut();
        let Some(s) = sessions.get_mut(&sid) else {
            return;
        };
        let Some(id) = s.current else { return };
        match ext.as_str() {
            "svg" => {
                let Some(svg) = s.svgs.get(&id).map(|p| p.svg.clone()) else {
                    return;
                };
                drop(sessions);
                self.write_file(sid, path, move || Ok(svg.as_bytes().to_vec()));
            }
            "pdf" => {
                if !s.connected() {
                    s.toast("PDF export needs the R session, which has ended");
                    return;
                }
                let Some((size, zoom)) = s.svgs.get(&id).map(|p| (p.size, p.zoom)) else {
                    return;
                };
                let request_id = s.request_id();
                s.exports.insert(request_id, path);
                s.send(ToSession::Export {
                    request_id,
                    plot_id: id,
                    size,
                    zoom,
                    format: ExportFormat::Pdf,
                });
            }
            _ => {
                // The pixels on screen, at the screen's resolution.
                let Some(frame) = s.ui.as_ref().and_then(|ui| ui.view.frame()) else {
                    return;
                };
                drop(sessions);
                let (w, h) = (frame.texture.width(), frame.texture.height());
                let pixels = frame.pixels.clone();
                self.write_file(sid, path, move || encode_png(&pixels, w, h));
            }
        }
    }

    /// Produces the bytes and writes them off the UI thread, then toasts.
    fn write_file(
        self: &Rc<Self>,
        sid: u64,
        path: PathBuf,
        bytes: impl FnOnce() -> Result<Vec<u8>, String> + Send + 'static,
    ) {
        let weak_app = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let p = path.clone();
            let result = gio::spawn_blocking(move || {
                let data = bytes()?;
                std::fs::write(&p, data).map_err(|e| e.to_string())
            })
            .await;
            let msg = match result {
                Ok(Ok(())) => format!(
                    "Saved {}",
                    path.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ),
                Ok(Err(e)) => format!("Could not save: {e}"),
                Err(_) => "Could not save".to_string(),
            };
            if let Some(app) = weak_app.upgrade() {
                if let Some(s) = app.sessions.borrow().get(&sid) {
                    s.toast(&msg);
                }
            }
        });
    }

    fn on_resized(self: &Rc<Self>, sid: u64) {
        let mut sessions = self.sessions.borrow_mut();
        let Some(s) = sessions.get_mut(&sid) else {
            return;
        };
        // A new scale can be served from the cached SVG right away; a new
        // size alone just stretches the current frame until R redraws.
        if let Some(ui) = &s.ui {
            let (_, _, scale) = ui.view.current_size();
            if ui
                .view
                .frame()
                .is_some_and(|f| (f.scale - scale).abs() > 1e-6)
            {
                self.queue_render(s);
            }
        }
        if let Some(id) = s.settle.take() {
            id.remove();
        }
        let weak_app = Rc::downgrade(self);
        s.settle = Some(glib::timeout_add_local_once(SETTLE, move || {
            let Some(app) = weak_app.upgrade() else {
                return;
            };
            let mut sessions = app.sessions.borrow_mut();
            if let Some(s) = sessions.get_mut(&sid) {
                s.settle = None;
                app.request_if_size_differs(s);
            }
        }));
    }

    fn on_window_closed(&self, sid: u64) {
        let mut sessions = self.sessions.borrow_mut();
        let remove = match sessions.get_mut(&sid) {
            Some(s) => {
                s.ui = None;
                for t in [
                    s.settle.take(),
                    s.pill_timer.take(),
                    s.controls_timer.take(),
                ]
                .into_iter()
                .flatten()
                {
                    t.remove();
                }
                !s.connected()
            }
            None => false,
        };
        if remove {
            sessions.remove(&sid);
        }
    }
}

/// The overlay controls: previous, "n / N", next, and a menu.
fn build_controls() -> (gtk::Revealer, gtk::Label, gtk::MenuButton) {
    let button = |icon: &str, action: &str, tip: &str| {
        let b = gtk::Button::builder()
            .icon_name(icon)
            .action_name(action)
            .tooltip_text(tip)
            .build();
        b.add_css_class("flat");
        b.add_css_class("circular");
        b
    };
    let count = gtk::Label::new(Some("0 / 0"));
    count.add_css_class("numeric");
    count.add_css_class("rplot-count");

    let menu = gio::Menu::new();
    let file = gio::Menu::new();
    file.append(Some("Copy as PNG"), Some("win.copy"));
    file.append(Some("Save As…"), Some("win.save"));
    menu.append_section(None, &file);
    let view = gio::Menu::new();
    view.append(Some("Zoom In"), Some("win.zoom-in"));
    view.append(Some("Zoom Out"), Some("win.zoom-out"));
    view.append(Some("Reset Zoom"), Some("win.zoom-reset"));
    view.append(Some("Fullscreen"), Some("win.fullscreen"));
    menu.append_section(None, &view);
    let edit = gio::Menu::new();
    edit.append(Some("Delete Plot"), Some("win.delete"));
    menu.append_section(None, &edit);
    let menu_button = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .menu_model(&menu)
        .tooltip_text("Copy, save, zoom")
        .build();
    menu_button.add_css_class("flat");
    menu_button.add_css_class("circular");

    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    bar.add_css_class("rplot-controls");
    bar.append(&button(
        "go-previous-symbolic",
        "win.previous",
        "Previous plot",
    ));
    bar.append(&count);
    bar.append(&button("go-next-symbolic", "win.next", "Next plot"));
    bar.append(&menu_button);

    let revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::Crossfade)
        .transition_duration(200)
        .reveal_child(false)
        // Top centre: toasts and the busy pill use the bottom.
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Start)
        .margin_top(12)
        .child(&bar)
        .build();
    (revealer, count, menu_button)
}

/// PNG bytes of premultiplied RGBA pixels. Runs off the UI thread.
fn encode_png(pixels: &glib::Bytes, width: i32, height: i32) -> Result<Vec<u8>, String> {
    use resvg::tiny_skia;
    let size = tiny_skia::IntSize::from_wh(width as u32, height as u32).ok_or("empty image")?;
    let pixmap =
        tiny_skia::Pixmap::from_vec(pixels.to_vec(), size).ok_or("image has the wrong size")?;
    pixmap.encode_png().map_err(|e| e.to_string())
}

#[derive(Clone, Copy, Debug)]
enum Nav {
    Prev,
    Next,
    First,
    Last,
}

fn same(a: Size, b: Size) -> bool {
    (a.width - b.width).abs() < 0.5 && (a.height - b.height).abs() < 0.5
}

/// After `current` left the visible plots: the plot that took its place, else
/// the one before it, else none. `old` is the visible list before the change.
fn nearest_remaining(old: &[u32], new: &[u32], current: Option<u32>) -> Option<u32> {
    let at = current.and_then(|c| old.iter().position(|p| *p == c));
    let Some(at) = at else {
        return new.last().copied();
    };
    // Plots after the removed one, then before it, in order of closeness.
    old[at + 1..]
        .iter()
        .chain(old[..at].iter().rev())
        .find(|p| new.contains(p))
        .copied()
        .or_else(|| new.last().copied())
}

#[cfg(test)]
mod tests {
    use super::nearest_remaining;

    #[test]
    fn nearest_after_removal() {
        assert_eq!(nearest_remaining(&[1, 2, 3], &[1, 3], Some(2)), Some(3));
        assert_eq!(nearest_remaining(&[1, 2, 3], &[1, 2], Some(3)), Some(2));
        assert_eq!(nearest_remaining(&[1, 2, 3], &[], Some(2)), None);
        assert_eq!(nearest_remaining(&[1, 2], &[5], Some(9)), Some(5));
        // unigd may renumber nothing, but a cleared-then-redrawn history works.
        assert_eq!(nearest_remaining(&[1, 2], &[7], Some(2)), Some(7));
    }
}
