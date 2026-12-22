//! UI-thread state: one [`Session`] per connected (or recently connected) R
//! session, each with its own window. Runs only on the GTK main thread.
use crate::plot_view::{Frame, PlotView};
use crate::render::{Job, Queue, Raster};
use crate::server::{ConnId, Event};
use adw::prelude::*;
use gtk::{gdk, glib};
use rplot_protocol::{Size, ToSession, ToViewer};
use rplot_viewer::log;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// Wait this long after the last size change before asking R to redraw.
const SETTLE: Duration = Duration::from_millis(75);
/// Show the "waiting for R" pill when a redraw takes longer than this.
const BUSY_PILL_AFTER: Duration = Duration::from_millis(300);
pub const APP_ID: &str = "io.github.diorite.RPlot";
const DEFAULT_SIZE: (i32, i32) = (720, 576);

/// The newest SVG we have for a plot.
struct PlotSvg {
    rev: u32,
    size: Size,
    svg: Arc<str>,
}

struct Session {
    conn: ConnId,
    session_id: u64,
    label: String,
    tx: Option<mpsc::Sender<ToSession>>,
    history: Vec<u32>,
    svgs: HashMap<u32, PlotSvg>,
    /// The plot the window shows.
    current: Option<u32>,
    window: Option<adw::ApplicationWindow>,
    view: Option<PlotView>,
    /// Shown while a redraw is slow (step 4 of a resize).
    pill: Option<gtk::Label>,
    pill_timer: Option<glib::SourceId>,
    settle: Option<glib::SourceId>,
    next_request: u64,
    /// Newest request we sent; older results are still shown if they are newer
    /// than what is on screen, but this tells us whether one is outstanding.
    pending: Option<(u64, u32, Size)>,
    /// Last (plot, size) we asked for. If the answer comes back at another
    /// size (R was busy, or still drawing), we don't ask again until R draws
    /// that plot anew (`PlotChanged`) or the size changes, so we never loop.
    last_asked: Option<(u32, Size)>,
}

impl Session {
    /// Sets the outstanding request. Clearing it hides the busy pill.
    fn set_pending(&mut self, p: Option<(u64, u32, Size)>) {
        if p.is_none() {
            if let Some(id) = self.pill_timer.take() {
                id.remove();
            }
            if let Some(pill) = &self.pill {
                pill.set_visible(false);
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

    fn title(&self) -> String {
        let pos = self
            .current
            .and_then(|id| self.history.iter().position(|p| *p == id))
            .map(|i| format!(" — {}/{}", i + 1, self.history.len()))
            .unwrap_or_default();
        let state = if self.connected() {
            ""
        } else {
            " (disconnected)"
        };
        format!("{}{pos}{state}", self.label)
    }
}

pub struct App {
    app: adw::Application,
    queue: Queue,
    /// Keyed by the session ID R chose, so a session that reconnects to this
    /// viewer gets its window and history back.
    sessions: RefCell<HashMap<u64, Session>>,
    conns: RefCell<HashMap<ConnId, u64>>,
    /// Size of the most recently resized plot window. New sessions draw
    /// their first plot at this size: on a tiling compositor it is usually
    /// the size the new window will get, which saves a redraw.
    last_size: std::cell::Cell<Option<(i32, i32)>>,
}

impl App {
    pub fn new(app: adw::Application, queue: Queue) -> Rc<Self> {
        Rc::new(App {
            app,
            queue,
            sessions: RefCell::new(HashMap::new()),
            conns: RefCell::new(HashMap::new()),
            last_size: std::cell::Cell::new(None),
        })
    }

    pub fn has_sessions(&self) -> bool {
        !self.sessions.borrow().is_empty()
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
                let (w, h) = self.last_size.get().unwrap_or(DEFAULT_SIZE);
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
                    if let Some(v) = &s.view {
                        let (vw, vh, _) = v.current_size();
                        if vw > 0 && vh > 0 {
                            size = Size {
                                width: vw as f64,
                                height: vh as f64,
                            };
                        }
                    }
                    if let Some(win) = &s.window {
                        win.set_title(Some(&s.title()));
                    }
                    s.send(ToSession::HelloAck { window_size: size });
                    return;
                }
                let session = Session {
                    conn,
                    session_id,
                    label,
                    tx: Some(tx),
                    history: Vec::new(),
                    svgs: HashMap::new(),
                    current: None,
                    window: None,
                    view: None,
                    pill: None,
                    pill_timer: None,
                    settle: None,
                    next_request: 1,
                    pending: None,
                    last_asked: None,
                };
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
                        if let Some(w) = &s.window {
                            w.set_title(Some(&s.title()));
                        }
                        // Keep plots viewable while the window is open.
                        s.window.is_none()
                    }
                    None => false,
                };
                if drop_it {
                    sessions.remove(&sid);
                }
            }
        }
    }

    fn handle_message(self: &Rc<Self>, conn: u64, msg: ToViewer) {
        match msg {
            ToViewer::Hello { .. } => {}
            ToViewer::History { plots, .. } => {
                let mut sessions = self.sessions.borrow_mut();
                let Some(s) = sessions.get_mut(&conn) else {
                    return;
                };
                s.svgs.retain(|id, _| plots.contains(id));
                let old = std::mem::replace(&mut s.history, plots);
                if s.current.is_some_and(|c| !s.history.contains(&c)) {
                    s.current = nearest_remaining(&old, &s.history, s.current);
                    self.show_current(s);
                } else if let Some(w) = &s.window {
                    w.set_title(Some(&s.title()));
                }
            }
            ToViewer::PlotChanged {
                plot_id,
                rev,
                size,
                svg,
            } => {
                self.accept_svg(conn, plot_id, rev, size, svg, true);
            }
            ToViewer::RenderResult {
                request_id,
                plot_id,
                rev,
                size,
                svg,
            } => {
                if let Some(s) = self.sessions.borrow_mut().get_mut(&conn) {
                    if s.pending.is_some_and(|(id, _, _)| id == request_id) {
                        s.set_pending(None);
                    }
                }
                self.accept_svg(conn, plot_id, rev, size, svg, false);
            }
            ToViewer::PlotRemoved { plot_id } => {
                let mut sessions = self.sessions.borrow_mut();
                let Some(s) = sessions.get_mut(&conn) else {
                    return;
                };
                s.svgs.remove(&plot_id);
                let old = s.history.clone();
                s.history.retain(|p| *p != plot_id);
                if s.current == Some(plot_id) {
                    s.current = nearest_remaining(&old, &s.history, s.current);
                    self.show_current(s);
                } else if let Some(w) = &s.window {
                    w.set_title(Some(&s.title()));
                }
            }
            ToViewer::Busy { request_id } => {
                log!("session {conn}: request {request_id} busy");
            }
            ToViewer::DeviceActive(active) => {
                log!("session {conn}: device active = {active}");
            }
            ToViewer::SessionClosed => {
                log!("session {conn}: device closed");
            }
        }
    }

    /// Stores a new SVG for a plot and, if it is what the window shows (or
    /// should show), rasterizes it.
    fn accept_svg(
        self: &Rc<Self>,
        conn: u64,
        plot_id: u32,
        rev: u32,
        size: Size,
        svg: String,
        is_new_plot: bool,
    ) {
        let mut sessions = self.sessions.borrow_mut();
        let Some(s) = sessions.get_mut(&conn) else {
            return;
        };
        if let Some(p) = s.svgs.get(&plot_id) {
            if p.rev > rev {
                return; // out of date
            }
            if p.rev == rev && same(p.size, size) && *p.svg == *svg {
                return; // already have exactly this
            }
        }
        s.svgs.insert(
            plot_id,
            PlotSvg {
                rev,
                size,
                svg: Arc::from(svg),
            },
        );
        if !s.history.contains(&plot_id) {
            s.history.push(plot_id);
        }
        if is_new_plot {
            s.current = Some(plot_id);
            if s.last_asked.is_some_and(|(pid, _)| pid == plot_id) {
                s.last_asked = None;
            }
        } else if s.current.is_none() {
            s.current = Some(plot_id);
        }
        if s.current != Some(plot_id) {
            return;
        }
        if s.window.is_none() {
            drop(sessions);
            self.open_window(conn);
            sessions = self.sessions.borrow_mut();
        }
        let Some(s) = sessions.get_mut(&conn) else {
            return;
        };
        if let Some(w) = &s.window {
            w.set_title(Some(&s.title()));
        }
        self.queue_render(s);
        // If R drew at a size other than the window's, ask for the right one.
        self.request_if_size_differs(s);
    }

    /// After the current plot changed: title, raster from the cached SVG if
    /// any (shown scaled until the right size arrives), and a request.
    fn show_current(self: &Rc<Self>, s: &mut Session) {
        if let Some(w) = &s.window {
            w.set_title(Some(&s.title()));
        }
        match s.current {
            None => {
                if let Some(v) = &s.view {
                    v.clear_frame();
                }
            }
            Some(_) => {
                self.queue_render(s);
                self.request_if_size_differs(s);
            }
        }
    }

    /// Moves through the history: `to` is an index, or relative with `rel`.
    fn navigate(self: &Rc<Self>, sid: u64, nav: Nav) {
        let mut sessions = self.sessions.borrow_mut();
        let Some(s) = sessions.get_mut(&sid) else {
            return;
        };
        let n = s.history.len();
        if n == 0 {
            return;
        }
        let at = s
            .current
            .and_then(|c| s.history.iter().position(|p| *p == c))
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
        s.current = s.history.get(to).copied();
        log!(
            "session {sid:x}: showing plot {:?} ({}/{n})",
            s.current,
            to + 1
        );
        self.show_current(s);
    }

    fn queue_render(&self, s: &Session) {
        let (Some(id), Some(view)) = (s.current, s.view.as_ref()) else {
            return;
        };
        let Some(p) = s.svgs.get(&id) else { return };
        let (_, _, scale) = view.current_size();
        self.queue.push(Job {
            slot: s.session_id,
            plot_id: id,
            rev: p.rev,
            svg: p.svg.clone(),
            scale,
        });
    }

    fn request_if_size_differs(self: &Rc<Self>, s: &mut Session) {
        let (Some(id), Some(view)) = (s.current, s.view.as_ref()) else {
            return;
        };
        let (w, h, _) = view.current_size();
        if w <= 0 || h <= 0 || !s.connected() {
            return;
        }
        let want = Size {
            width: w as f64,
            height: h as f64,
        };
        let have = s.svgs.get(&id).map(|p| p.size);
        if have.is_some_and(|h| same(h, want)) {
            return;
        }
        if s.pending
            .is_some_and(|(_, pid, sz)| pid == id && same(sz, want))
        {
            return;
        }
        if s.last_asked
            .is_some_and(|(pid, sz)| pid == id && same(sz, want))
        {
            return;
        }
        let request_id = s.next_request;
        s.next_request += 1;
        s.set_pending(Some((request_id, id, want)));
        s.last_asked = Some((id, want));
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
                if s.pending.is_some_and(|(id, _, _)| id == request_id) {
                    if let Some(p) = &s.pill {
                        p.set_visible(true);
                    }
                }
            }
        }));
        log!(
            "session {}: request #{request_id} plot {id} at {}x{}",
            s.conn,
            want.width,
            want.height
        );
        s.send(ToSession::RenderRequest {
            request_id,
            plot_id: id,
            size: want,
            zoom: 1.0,
        });
    }

    pub fn handle_raster(&self, r: Raster) {
        let sessions = self.sessions.borrow();
        let Some(s) = sessions.get(&r.slot) else {
            return;
        };
        let Some(view) = &s.view else { return };
        if s.current != Some(r.plot_id) {
            return;
        }
        // Never replace a frame with an older revision of the same plot.
        if let Some(f) = view.frame() {
            if f.plot_id == r.plot_id && f.rev > r.rev {
                return;
            }
        }
        let bytes = glib::Bytes::from_owned(r.pixels);
        let texture = gdk::MemoryTexture::new(
            r.width as i32,
            r.height as i32,
            gdk::MemoryFormat::R8g8b8a8Premultiplied,
            &bytes,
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
            "session {}: plot {} rev {} rasterized {}x{} in {:.1} ms",
            r.slot,
            r.plot_id,
            r.rev,
            r.width,
            r.height,
            r.render_ms
        );
        view.set_frame(Frame {
            texture,
            plot_id: r.plot_id,
            rev: r.rev,
            scale: r.scale,
            background,
        });
    }

    fn open_window(self: &Rc<Self>, conn: u64) {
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
        pill.add_css_class("osd");
        pill.add_css_class("rplot-pill");
        let overlay = gtk::Overlay::builder().child(&view).build();
        overlay.add_overlay(&pill);
        let (w, h) = DEFAULT_SIZE;
        let window = adw::ApplicationWindow::builder()
            .application(&self.app)
            .default_width(w)
            .default_height(h)
            .content(&overlay)
            .build();
        window.add_css_class("rplot-window");

        let keys = gtk::EventControllerKey::new();
        let weak_app = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, mods| {
            use gdk::Key;
            if mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK) {
                return glib::Propagation::Proceed;
            }
            let nav = match key {
                Key::h | Key::Left | Key::Page_Up => Nav::Prev,
                Key::l | Key::Right | Key::Page_Down => Nav::Next,
                Key::g | Key::Home => Nav::First,
                Key::G | Key::End => Nav::Last,
                _ => return glib::Propagation::Proceed,
            };
            if let Some(app) = weak_app.upgrade() {
                app.navigate(conn, nav);
            }
            glib::Propagation::Stop
        });
        window.add_controller(keys);

        let weak_app = Rc::downgrade(self);
        view.connect_resized(move |_, _, _| {
            let Some(app) = weak_app.upgrade() else {
                return;
            };
            app.on_resized(conn);
        });

        let weak_app = Rc::downgrade(self);
        window.connect_close_request(move |_| {
            if let Some(app) = weak_app.upgrade() {
                app.on_window_closed(conn);
            }
            glib::Propagation::Proceed
        });

        if let Some(s) = self.sessions.borrow_mut().get_mut(&conn) {
            window.set_title(Some(&s.title()));
            s.window = Some(window.clone());
            s.view = Some(view);
            s.pill = Some(pill);
        }
        // Mapping a new window is the only time we present; plot updates
        // never ask for focus.
        window.present();
    }

    fn on_resized(self: &Rc<Self>, conn: u64) {
        let mut sessions = self.sessions.borrow_mut();
        let Some(s) = sessions.get_mut(&conn) else {
            return;
        };
        // A new scale can be served from the cached SVG right away; a new
        // size alone just stretches the current frame until R redraws.
        if let Some(view) = &s.view {
            let (_, _, scale) = view.current_size();
            if view.frame().is_some_and(|f| (f.scale - scale).abs() > 1e-6) {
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
            if let Some(s) = sessions.get_mut(&conn) {
                s.settle = None;
                app.request_if_size_differs(s);
            }
        }));
    }

    fn on_window_closed(&self, conn: u64) {
        let mut sessions = self.sessions.borrow_mut();
        let remove = match sessions.get_mut(&conn) {
            Some(s) => {
                s.window = None;
                s.view = None;
                s.pill = None;
                if let Some(id) = s.settle.take() {
                    id.remove();
                }
                if let Some(id) = s.pill_timer.take() {
                    id.remove();
                }
                !s.connected()
            }
            None => false,
        };
        if remove {
            sessions.remove(&conn);
        }
    }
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

/// After `current` left the history: the plot that took its place, else the
/// one before it, else none. `old` is the history before the change.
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
