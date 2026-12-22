//! One client per rplot device: unigd callbacks on R's main thread, plus a
//! worker thread that renders and talks to the viewer, and a reader thread.
//!
//! Rules (PLAN.md §4):
//! - The main-thread callbacks never block on the viewer: they set flags and
//!   wake the worker. The mutex they take is only ever held briefly.
//! - The worker only calls thread-safe unigd functions, with timeouts.
//! - In a forked child (`mclapply`), callbacks do nothing: the threads and the
//!   socket belong to the parent.
use crate::connect::{self, Connection};
use crate::unigd::{self, Api, DeviceState, Handle, PlotId};
use rplot_protocol::{read_frame, write_frame, Size, ToSession, ToViewer};
use std::ffi::{c_char, c_void};
use std::os::unix::net::UnixStream;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Debug logging to stderr when RPLOT_DEBUG is set.
macro_rules! dlog {
    ($($t:tt)*) => {
        if std::env::var_os("RPLOT_DEBUG").is_some() {
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() % 100_000);
            eprintln!("{ms:>5} rplot: {}", format!($($t)*));
        }
    };
}

/// How long a render may wait for R's main thread before reporting busy.
const RENDER_WAIT_MS: u32 = 100;
/// Drawing bursts: wait for this much quiet before rendering...
const DEBOUNCE: Duration = Duration::from_millis(20);
/// ...but never longer than this, so animation loops still update.
const DEBOUNCE_MAX: Duration = Duration::from_millis(200);
/// Retry interval for busy requests if no state change arrives.
const RETRY: Duration = Duration::from_millis(300);

struct Request {
    request_id: u64,
    plot_id: PlotId,
    size: Size,
    zoom: f64,
    busy_sent: bool,
}

/// State shared between the callbacks, the worker and the reader.
#[derive(Default)]
struct Work {
    /// R drew something (set by state_change).
    dirty: bool,
    closing: bool,
    /// The newest request from the viewer; it supersedes older ones.
    request: Option<Request>,
    removals: Vec<PlotId>,
    /// Logical size of the session's window, as the viewer last told us.
    window: Option<Size>,
    /// The reader saw the connection end.
    disconnected: bool,
}

struct Shared {
    work: Mutex<Work>,
    wake: Condvar,
}

impl Shared {
    fn with<R>(&self, f: impl FnOnce(&mut Work) -> R) -> Option<R> {
        let mut g = self.work.lock().ok()?;
        let r = f(&mut g);
        self.wake.notify_all();
        Some(r)
    }
}

/// Everything the worker needs to (re)connect.
#[derive(Clone)]
pub struct ConnectInfo {
    pub viewer: Option<PathBuf>,
    pub session_id: u64,
    pub label: String,
}

pub struct Client {
    api: Api,
    pid: u32,
    handle: Handle,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    reader: ReaderSlot,
    pub info: ConnectInfo,
    pub connected: Arc<AtomicBool>,
}

/// The reader thread and a handle on its socket, to shut it down.
type ReaderSlot = Arc<Mutex<Option<(UnixStream, JoinHandle<()>)>>>;

struct SendHandle(Handle);
// SAFETY: the handle is only passed to unigd functions documented as
// thread-safe, and it outlives the worker (joined before device_destroy).
unsafe impl Send for SendHandle {}

static CALLBACKS: unigd::GraphicsClient = unigd::GraphicsClient {
    start: Some(cb_start),
    close: Some(cb_close),
    state_change: Some(cb_state_change),
    info: Some(cb_info),
};

/// Attaches a new client to device `devnum`. Main thread only.
pub fn attach(api: Api, devnum: i32, conn: Connection, info: ConnectInfo) -> Result<(), String> {
    let shared = Arc::new(Shared {
        work: Mutex::new(Work::default()),
        wake: Condvar::new(),
    });
    let connected = Arc::new(AtomicBool::new(true));
    let id = client_id(api);
    let mut client = Box::new(Client {
        api,
        pid: std::process::id(),
        handle: std::ptr::null_mut(),
        shared: shared.clone(),
        worker: None,
        reader: Arc::new(Mutex::new(None)),
        info: info.clone(),
        connected: connected.clone(),
    });
    let data: *mut Client = &mut *client;
    // SAFETY: main thread (R wrapper). CALLBACKS is a static that unigd only
    // reads. `data` points into the boxed Client, which is leaked below and
    // freed only in cb_close, after unigd's last callback.
    let handle = unsafe {
        api.device_attach(
            devnum,
            std::ptr::addr_of!(CALLBACKS).cast_mut(),
            id,
            data.cast(),
        )
    };
    if handle.is_null() {
        return Err(format!("could not attach to graphics device {devnum}"));
    }
    client.handle = handle;
    shared.with(|w| {
        w.window = Some(conn.window_size);
        w.dirty = true;
    });
    let reader_slot = client.reader.clone();
    start_reader(&conn.stream, shared.clone(), &reader_slot);

    let h = SendHandle(handle);
    let worker = std::thread::Builder::new()
        .name("rplot-worker".into())
        .spawn(move || {
            let h = h;
            let mut w = Worker {
                api,
                handle: h.0,
                shared,
                stream: Some(conn.stream),
                info,
                connected,
                reader: reader_slot,
                sent_ids: Vec::new(),
                sent_active: None,
                last_newest: None,
                reconnect_after: Instant::now(),
            };
            let _ = catch_unwind(AssertUnwindSafe(|| w.run()));
        })
        .map_err(|e| format!("could not start the rplot worker thread: {e}"))?;
    client.worker = Some(worker);
    // unigd now owns the pointer until close.
    let _ = Box::into_raw(client);
    Ok(())
}

fn client_id(api: Api) -> u32 {
    static ID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *ID.get_or_init(|| api.register_client_id())
}

/// The client attached to `devnum`, if any. Main thread only.
pub fn get(api: Api, devnum: i32) -> Option<&'static Client> {
    let p = api.device_get(devnum, client_id(api)) as *const Client;
    // SAFETY: device_get returns the data pointer we passed to device_attach
    // (a leaked Box<Client>) or null. It stays valid until cb_close, which
    // runs on this same (main) thread, so not during this borrow's use.
    unsafe { p.as_ref() }
}

fn start_reader(stream: &UnixStream, shared: Arc<Shared>, slot: &ReaderSlot) {
    let Ok(mut r) = stream.try_clone() else {
        shared.with(|w| w.disconnected = true);
        return;
    };
    let Ok(keep) = stream.try_clone() else { return };
    let spawned = std::thread::Builder::new()
        .name("rplot-reader".into())
        .spawn(move || loop {
            match read_frame::<_, ToSession>(&mut r) {
                Ok(Some(ToSession::RenderRequest {
                    request_id,
                    plot_id,
                    size,
                    zoom,
                })) => {
                    shared.with(|w| {
                        w.window = Some(size);
                        w.request = Some(Request {
                            request_id,
                            plot_id,
                            size,
                            zoom,
                            busy_sent: false,
                        });
                    });
                }
                Ok(Some(ToSession::RemovePlot { plot_id })) => {
                    shared.with(|w| w.removals.push(plot_id));
                }
                Ok(Some(ToSession::HelloAck { window_size })) => {
                    shared.with(|w| w.window = Some(window_size));
                }
                Ok(None) | Err(_) => {
                    shared.with(|w| w.disconnected = true);
                    break;
                }
            }
        });
    if let (Ok(handle), Ok(mut g)) = (spawned, slot.lock()) {
        if let Some((old, old_handle)) = g.replace((keep, handle)) {
            let _ = old.shutdown(std::net::Shutdown::Both);
            let _ = old_handle.join();
        }
    }
}

struct Worker {
    api: Api,
    handle: Handle,
    shared: Arc<Shared>,
    stream: Option<UnixStream>,
    info: ConnectInfo,
    connected: Arc<AtomicBool>,
    reader: ReaderSlot,
    sent_ids: Vec<PlotId>,
    sent_active: Option<bool>,
    /// (plot, upid, size) of the newest plot as last sent.
    last_newest: Option<(PlotId, i32, (i64, i64))>,
    reconnect_after: Instant,
}

enum Next {
    Close,
    Sync,
    Request,
    Remove,
}

impl Worker {
    fn run(&mut self) {
        loop {
            match self.wait() {
                Next::Close => {
                    self.send(&ToViewer::SessionClosed);
                    return;
                }
                Next::Sync => self.sync(),
                Next::Request => self.serve_request(),
                Next::Remove => self.serve_removals(),
            }
        }
    }

    fn wait(&mut self) -> Next {
        let Ok(mut g) = self.shared.work.lock() else {
            return Next::Close;
        };
        loop {
            if g.closing {
                return Next::Close;
            }
            if g.disconnected {
                g.disconnected = false;
                self.stream = None;
                self.connected.store(false, Ordering::Relaxed);
            }
            if g.dirty {
                // Debounce: let a burst of drawing finish.
                let start = Instant::now();
                loop {
                    g.dirty = false;
                    drop(g);
                    std::thread::sleep(DEBOUNCE);
                    let Ok(g2) = self.shared.work.lock() else {
                        return Next::Close;
                    };
                    g = g2;
                    if g.closing {
                        return Next::Close;
                    }
                    if !g.dirty || start.elapsed() >= DEBOUNCE_MAX {
                        break;
                    }
                }
                g.dirty = false;
                return Next::Sync;
            }
            if g.request.is_some() {
                return Next::Request;
            }
            if !g.removals.is_empty() {
                return Next::Remove;
            }
            match self.shared.wake.wait(g) {
                Ok(g2) => g = g2,
                Err(_) => return Next::Close,
            }
        }
    }

    fn send(&mut self, msg: &ToViewer) -> bool {
        let Some(s) = self.stream.as_mut() else {
            return false;
        };
        if write_frame(s, msg).is_err() {
            self.stream = None;
            self.connected.store(false, Ordering::Relaxed);
            return false;
        }
        true
    }

    /// Reconnects (starting the viewer if needed) when R draws while we are
    /// disconnected, e.g. after the viewer was closed or killed.
    fn ensure_connected(&mut self) -> bool {
        if self.stream.is_some() {
            return true;
        }
        if Instant::now() < self.reconnect_after {
            return false;
        }
        match connect::connect_or_spawn(
            self.info.viewer.as_deref(),
            self.info.session_id,
            &self.info.label,
        ) {
            Ok(conn) => {
                start_reader(&conn.stream, self.shared.clone(), &self.reader);
                self.shared.with(|w| w.window = Some(conn.window_size));
                self.stream = Some(conn.stream);
                self.connected.store(true, Ordering::Relaxed);
                // Resend everything to the new viewer.
                self.sent_ids.clear();
                self.sent_active = None;
                self.last_newest = None;
                true
            }
            Err(e) => {
                self.api
                    .log(&format!("rplot: cannot reach the viewer: {e}"));
                self.reconnect_after = Instant::now() + Duration::from_secs(5);
                false
            }
        }
    }

    fn window(&self) -> Option<Size> {
        self.shared.work.lock().ok().and_then(|g| g.window)
    }

    fn sync(&mut self) {
        if !self.ensure_connected() {
            return;
        }
        // SAFETY: the handle stays live until cb_close joins this thread.
        let (state, ids) = unsafe { self.api.plot_ids(self.handle) };
        if ids != self.sent_ids {
            let gone: Vec<PlotId> = self
                .sent_ids
                .iter()
                .filter(|id| !ids.contains(id))
                .copied()
                .collect();
            for gone in gone {
                if !self.send(&ToViewer::PlotRemoved { plot_id: gone }) {
                    return;
                }
            }
            if !self.send(&ToViewer::History {
                rev: state.upid as u32,
                plots: ids.clone(),
            }) {
                return;
            }
            self.sent_ids = ids.clone();
        }
        if self.sent_active != Some(state.active) {
            if !self.send(&ToViewer::DeviceActive(state.active)) {
                return;
            }
            self.sent_active = Some(state.active);
        }
        let (Some(&newest), Some(win)) = (ids.last(), self.window()) else {
            return;
        };
        let key = (
            newest,
            state.upid,
            (win.width.round() as i64, win.height.round() as i64),
        );
        if self.last_newest == Some(key) {
            return;
        }
        // A pending viewer request for this very plot and size will answer
        // it (as RenderResult); don't send the same frame twice.
        let requested = self.shared.work.lock().ok().is_some_and(|g| {
            g.request
                .as_ref()
                .is_some_and(|r| r.plot_id == newest && same_size(r.size, win))
        });
        if requested {
            return;
        }
        let Some((svg, size, upid)) = self.render(newest, win, 1.0) else {
            dlog!("sync: newest plot {newest} busy or gone");
            return;
        };
        dlog!(
            "sync: plot {newest} upid {upid} rendered {}x{} for window {}x{}",
            size.width,
            size.height,
            win.width,
            win.height
        );
        if !same_size(size, win) {
            // Busy fallback or a plot still being drawn: unigd sends a
            // state_change when it can do better, so wait for that.
            return;
        }
        if self.send(&ToViewer::PlotChanged {
            plot_id: newest,
            rev: upid as u32,
            size,
            svg,
        }) {
            self.last_newest = Some((newest, upid, key.2));
        }
    }

    /// Renders and returns (svg, its size, upid at render time), or None if
    /// R was busy or the plot is gone.
    fn render(&mut self, plot: PlotId, size: Size, zoom: f64) -> Option<(String, Size, i32)> {
        // SAFETY: live handle (see sync).
        let state: DeviceState = unsafe { self.api.device_state(self.handle) };
        // SAFETY: live handle.
        let r = unsafe {
            self.api.render_svg(
                self.handle,
                plot,
                size.width,
                size.height,
                zoom,
                RENDER_WAIT_MS,
            )
        };
        if r.status != unigd::CALL_OK {
            return None;
        }
        let svg = String::from_utf8(r.data?).ok()?;
        let got = svg_size(&svg).unwrap_or(size);
        Some((svg, got, state.upid))
    }

    fn serve_request(&mut self) {
        let Some(req) = self
            .shared
            .work
            .lock()
            .ok()
            .and_then(|mut g| g.request.take())
        else {
            return;
        };
        dlog!(
            "request #{} plot {} at {}x{}",
            req.request_id,
            req.plot_id,
            req.size.width,
            req.size.height
        );
        if self.stream.is_none() {
            return;
        }
        // SAFETY: live handle.
        let state = unsafe { self.api.device_state(self.handle) };
        // SAFETY: live handle.
        let r = unsafe {
            self.api.render_svg(
                self.handle,
                req.plot_id,
                req.size.width,
                req.size.height,
                req.zoom,
                RENDER_WAIT_MS,
            )
        };
        dlog!(
            "request #{} -> status {}, upid {} hsize {}, svg {:?}",
            req.request_id,
            r.status,
            state.upid,
            state.hsize,
            r.data
                .as_deref()
                .and_then(|d| std::str::from_utf8(d).ok())
                .and_then(svg_size)
        );
        match r.status {
            unigd::CALL_OK => {
                let Some(svg) = r.data.and_then(|d| String::from_utf8(d).ok()) else {
                    return;
                };
                let size = svg_size(&svg).unwrap_or(req.size);
                let sent = self.send(&ToViewer::RenderResult {
                    request_id: req.request_id,
                    plot_id: req.plot_id,
                    rev: state.upid as u32,
                    size,
                    svg,
                });
                // The viewer now has the newest plot at this size: the next
                // sync must not send the same frame again as PlotChanged.
                if sent && self.sent_ids.last() == Some(&req.plot_id) && same_size(size, req.size) {
                    self.last_newest = Some((
                        req.plot_id,
                        state.upid,
                        (size.width.round() as i64, size.height.round() as i64),
                    ));
                }
            }
            unigd::CALL_BUSY => {
                let mut req = req;
                if !req.busy_sent {
                    self.send(&ToViewer::Busy {
                        request_id: req.request_id,
                    });
                    req.busy_sent = true;
                }
                // Retry, unless a newer request arrived meanwhile.
                self.shared.with(|w| {
                    if w.request.is_none() {
                        w.request = Some(req);
                    }
                });
                // Don't spin: wait for a state change or the retry interval.
                if let Ok(g) = self.shared.work.lock() {
                    let _ = self
                        .shared
                        .wake
                        .wait_timeout_while(g, RETRY, |w| !w.dirty && !w.closing);
                }
            }
            _ => {} // the plot is gone
        }
    }

    fn serve_removals(&mut self) {
        let ids = self
            .shared
            .work
            .lock()
            .map(|mut g| std::mem::take(&mut g.removals))
            .unwrap_or_default();
        let mut retry = Vec::new();
        for id in ids {
            // SAFETY: live handle.
            if unsafe { self.api.remove_plot(self.handle, id, RENDER_WAIT_MS) } == unigd::CALL_BUSY
            {
                retry.push(id);
            }
        }
        if !retry.is_empty() {
            self.shared.with(|w| w.removals.extend(retry));
            if let Ok(g) = self.shared.work.lock() {
                let _ = self
                    .shared
                    .wake
                    .wait_timeout_while(g, RETRY, |w| !w.dirty && !w.closing);
            }
        }
    }
}

fn same_size(a: Size, b: Size) -> bool {
    (a.width - b.width).abs() < 0.5 && (a.height - b.height).abs() < 0.5
}

/// Reads width and height from the root `<svg ...>` tag.
pub fn svg_size(svg: &str) -> Option<Size> {
    let start = svg.find("<svg")?;
    let end = start + svg[start..].find('>')?;
    let tag = &svg[start..end];
    let attr = |name: &str| -> Option<f64> {
        let key = format!(" {name}=\"");
        let i = tag.find(&key)? + key.len();
        let v = tag[i..].split('"').next()?;
        v.trim_end_matches("px").parse().ok()
    };
    Some(Size {
        width: attr("width")?,
        height: attr("height")?,
    })
}

fn from_data<'a>(data: *mut c_void) -> Option<&'a Client> {
    // SAFETY: unigd passes back the pointer we gave device_attach: a leaked
    // Box<Client> that stays valid until cb_close frees it.
    unsafe { (data as *const Client).as_ref() }
}

unsafe extern "C" fn cb_start(_data: *mut c_void) {}

unsafe extern "C" fn cb_state_change(data: *mut c_void) {
    let _ = catch_unwind(|| {
        let Some(c) = from_data(data) else { return };
        if c.pid != std::process::id() {
            return; // forked child: not our threads, not our socket
        }
        c.shared.with(|w| w.dirty = true);
    });
}

unsafe extern "C" fn cb_close(data: *mut c_void) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if data.is_null() {
            return;
        }
        // SAFETY: as in from_data; this is unigd's last use of the pointer, so
        // we take back ownership and free it at the end of this scope.
        let mut c = unsafe { Box::from_raw(data as *mut Client) };
        if c.pid != std::process::id() {
            // Forked child: the threads don't exist here. Leak, don't join.
            std::mem::forget(c);
            return;
        }
        c.shared.with(|w| w.closing = true);
        // The worker sends SessionClosed (bounded by the socket's write
        // timeout); unigd calls it may be in return at once while closing.
        if let Some(t) = c.worker.take() {
            let _ = t.join();
        }
        if let Ok(mut g) = c.reader.lock() {
            if let Some((s, t)) = g.take() {
                let _ = s.shutdown(std::net::Shutdown::Both);
                let _ = t.join();
            }
        }
        // SAFETY: handle from device_attach, destroyed once, no thread uses it now.
        unsafe { c.api.device_destroy(c.handle) };
    }));
}

unsafe extern "C" fn cb_info(_data: *mut c_void) -> *const c_char {
    c"rplot".as_ptr()
}
