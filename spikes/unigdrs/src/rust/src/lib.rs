//! Milestone 0a spike: call the unigd C API (v1, revision 2) from Rust.
//!
//! Throwaway code. Struct layouts are copied field by field from
//! unigd 1.0.0's `include/unigd_api_v1.h`.
use extendr_api::prelude::*;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::io::Write;
use std::panic::catch_unwind;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

type Handle = *mut c_void;

#[repr(C)]
struct GraphicsClient {
    start: Option<unsafe extern "C" fn(*mut c_void)>,
    close: Option<unsafe extern "C" fn(*mut c_void)>,
    state_change: Option<unsafe extern "C" fn(*mut c_void)>,
    info: Option<unsafe extern "C" fn(*mut c_void) -> *const c_char>,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct DeviceState {
    upid: c_int,
    hsize: u32,
    active: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RenderArgs {
    width: f64,
    height: f64,
    scale: f64,
}

#[repr(C)]
struct RenderAccess {
    buffer: *const u8,
    size: u64,
}

#[repr(C)]
struct ApiV1 {
    log: unsafe extern "C" fn(*const c_char),
    info: unsafe extern "C" fn() -> *const c_char,
    register_client_id: unsafe extern "C" fn() -> u32,
    device_attach: unsafe extern "C" fn(c_int, *mut GraphicsClient, u32, *mut c_void) -> Handle,
    device_get: unsafe extern "C" fn(c_int, u32) -> *mut c_void,
    device_destroy: unsafe extern "C" fn(Handle),
    device_state: unsafe extern "C" fn(Handle) -> DeviceState,
    device_render_create:
        unsafe extern "C" fn(Handle, *const c_char, u32, RenderArgs, *mut RenderAccess) -> *mut c_void,
    device_render_destroy: unsafe extern "C" fn(*mut c_void),
    device_plots_remove: unsafe extern "C" fn(Handle, u32) -> bool,
    device_plots_clear: unsafe extern "C" fn(Handle) -> bool,
    device_plots_find: unsafe extern "C" fn(Handle, i32, u32, *mut c_void) -> *mut c_void,
    device_plots_find_destroy: unsafe extern "C" fn(*mut c_void),
    renderers: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    renderers_destroy: unsafe extern "C" fn(*mut c_void),
    renderers_find: unsafe extern "C" fn(*const c_char, *mut c_void) -> *mut c_void,
    renderers_find_destroy: unsafe extern "C" fn(*mut c_void),
    // Revision 1
    device_render_create_wait: unsafe extern "C" fn(
        Handle,
        *const c_char,
        u32,
        RenderArgs,
        *mut RenderAccess,
        u32,
        *mut i32,
    ) -> *mut c_void,
    device_plots_remove_wait: unsafe extern "C" fn(Handle, u32, u32) -> i32,
    device_plots_clear_wait: unsafe extern "C" fn(Handle, u32) -> i32,
    // Revision 2
    device_plot_stats: unsafe extern "C" fn(Handle, u32, *mut c_void) -> bool,
}

extern "C" {
    fn R_GetCCallable(package: *const c_char, name: *const c_char) -> Option<unsafe extern "C" fn()>;
}

struct Api(&'static ApiV1);
// SAFETY: unigd documents every API function except device_attach and
// device_get as thread-safe; the vtable itself is immutable.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

static API: OnceLock<Option<Api>> = OnceLock::new();

fn api() -> Option<&'static ApiV1> {
    API.get_or_init(|| {
        // SAFETY: unigd is loaded (Imports), and "api_v1_create" has the
        // signature int(unigd_api_v1 **) per unigd_api.h.
        unsafe {
            let f = R_GetCCallable(c"unigd".as_ptr(), c"api_v1_create".as_ptr())?;
            let create: unsafe extern "C" fn(*mut *mut ApiV1) -> c_int = std::mem::transmute(f);
            let mut p: *mut ApiV1 = std::ptr::null_mut();
            create(&mut p);
            p.as_ref().map(Api)
        }
    })
    .as_ref()
    .map(|a| a.0)
}

/// Revision as computed by unigd_api_v1_revision() in unigd_api.h.
fn revision(api: &ApiV1) -> i32 {
    // SAFETY: info() returns a static NUL-terminated string.
    let s = unsafe { CStr::from_ptr((api.info)()) }.to_string_lossy().into_owned();
    let Some(ver) = s.strip_prefix("unigd ") else { return 0 };
    let mut v = [0i64; 4];
    for (i, p) in ver.split('.').take(4).enumerate() {
        v[i] = p.trim().parse().unwrap_or(0);
    }
    let firsts = [[0, 2, 0, 9002], [0, 2, 0, 9005]];
    let mut rev = 0;
    for (r, f) in firsts.iter().enumerate() {
        if v >= *f {
            rev = r as i32 + 1;
        }
    }
    rev
}

enum Event {
    Changed,
    Request { w: f64, h: f64, wait_ms: u32 },
}

struct Session {
    handle: Handle,
    tx: Option<SyncSender<Event>>,
    thread: Option<JoinHandle<()>>,
}
// SAFETY: the handle is only passed to thread-safe unigd functions.
unsafe impl Send for Session {}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static T0: OnceLock<Instant> = OnceLock::new();
static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);

fn log(msg: &str) {
    let t = T0.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0;
    let th = std::thread::current();
    let line = format!("{t:9.1} ms [{}] {msg}\n", th.name().unwrap_or("?"));
    if let Ok(mut g) = LOG.lock() {
        if let Some(f) = g.as_mut() {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

struct SendHandle(Handle);
// SAFETY: see Session.
unsafe impl Send for SendHandle {}

unsafe extern "C" fn cb_start(_: *mut c_void) {
    let _ = catch_unwind(|| log("start callback"));
}

unsafe extern "C" fn cb_state_change(_: *mut c_void) {
    let _ = catch_unwind(|| {
        let Ok(g) = SESSION.lock() else { return };
        let Some(s) = g.as_ref() else { return };
        if let Some(api) = api() {
            // SAFETY: handle is live until close.
            let st = unsafe { (api.device_state)(s.handle) };
            log(&format!("state_change {st:?}"));
        }
        if let Some(tx) = &s.tx {
            match tx.try_send(Event::Changed) {
                Ok(()) | Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Disconnected(_)) => log("bg thread gone"),
            }
        }
    });
}

unsafe extern "C" fn cb_close(_: *mut c_void) {
    let _ = catch_unwind(|| {
        log("close callback");
        let taken = SESSION.lock().ok().and_then(|mut g| g.take());
        if let Some(mut s) = taken {
            drop(s.tx.take());
            if let Some(t) = s.thread.take() {
                let _ = t.join();
            }
            if let Some(api) = api() {
                // SAFETY: handle came from device_attach and is destroyed once.
                unsafe { (api.device_destroy)(s.handle) };
            }
            log("closed and joined");
        }
    });
}

unsafe extern "C" fn cb_info(_: *mut c_void) -> *const c_char {
    c"unigdrs spike".as_ptr()
}

static mut CLIENT: GraphicsClient = GraphicsClient {
    start: Some(cb_start),
    close: Some(cb_close),
    state_change: Some(cb_state_change),
    info: Some(cb_info),
};

fn render(api: &ApiV1, h: Handle, w: f64, ht: f64, wait_ms: Option<u32>) -> (i32, Option<String>) {
    let mut acc = RenderAccess { buffer: std::ptr::null(), size: 0 };
    let mut status = 0i32;
    let args = RenderArgs { width: w, height: ht, scale: 1.0 };
    // SAFETY: valid handle, NUL-terminated renderer id, out-pointers live for the call.
    let rh = unsafe {
        match wait_ms {
            Some(ms) => (api.device_render_create_wait)(h, c"svg".as_ptr(), u32::MAX, args, &mut acc, ms, &mut status),
            None => (api.device_render_create)(h, c"svg".as_ptr(), u32::MAX, args, &mut acc),
        }
    };
    if rh.is_null() {
        return (status, None);
    }
    // SAFETY: buffer is valid for size bytes until render_destroy.
    let bytes = unsafe { std::slice::from_raw_parts(acc.buffer, acc.size as usize) }.to_vec();
    // SAFETY: rh came from render_create and is destroyed once.
    unsafe { (api.device_render_destroy)(rh) };
    (status, Some(String::from_utf8_lossy(&bytes).into_owned()))
}

fn bg_loop(rx: Receiver<Event>, h: SendHandle, out_dir: String, w: f64, ht: f64) {
    let Some(api) = api() else { return };
    let mut n = 0u32;
    while let Ok(ev) = rx.recv() {
        let (rw, rh, wait) = match ev {
            Event::Changed => {
                // Debounce bursts of drawing.
                std::thread::sleep(Duration::from_millis(30));
                while rx.try_recv().is_ok() {}
                (w, ht, 200)
            }
            Event::Request { w, h, wait_ms } => (w, h, wait_ms),
        };
        let t = Instant::now();
        let (status, svg) = render(api, h.0, rw, rh, Some(wait));
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        n += 1;
        let len = svg.as_ref().map_or(0, |s| s.len());
        log(&format!("bg render {rw}x{rh} wait={wait} -> status {status}, {len} bytes, {ms:.1} ms"));
        if let Some(svg) = svg {
            let _ = std::fs::write(format!("{out_dir}/bg-{n:03}-{rw}x{rh}-s{status}.svg"), svg);
        }
    }
    log("bg loop exit");
}

/// API revision of the installed unigd (0 if unavailable).
#[extendr]
fn spike_revision() -> i32 {
    api().map_or(0, revision)
}

#[extendr]
fn spike_attach(devnum: i32, out_dir: &str, w: f64, h: f64) -> extendr_api::Result<bool> {
    let api = api().ok_or_else(|| Error::Other("unigd API unavailable".into()))?;
    if revision(api) < 2 {
        return Err(Error::Other("unigd too old: need API revision 2".into()));
    }
    let _ = std::fs::create_dir_all(out_dir);
    if let Ok(mut g) = LOG.lock() {
        *g = std::fs::File::create(format!("{out_dir}/log.txt")).ok();
    }
    T0.get_or_init(Instant::now);
    // SAFETY: called on R's main thread; register_client_id is thread-safe.
    let id = unsafe { (api.register_client_id)() };
    let (tx, rx) = sync_channel::<Event>(1);
    // SAFETY: main thread (device_attach requirement); CLIENT is a static that
    // unigd only reads; client_data is unused.
    let handle = unsafe { (api.device_attach)(devnum, std::ptr::addr_of_mut!(CLIENT), id, std::ptr::null_mut()) };
    if handle.is_null() {
        return Ok(false);
    }
    let out = out_dir.to_string();
    let sh = SendHandle(handle);
    let thread = std::thread::Builder::new()
        .name("rplot-bg".into())
        .spawn(move || bg_loop(rx, sh, out, w, h))
        .map_err(|e| Error::Other(e.to_string()))?;
    if let Ok(mut g) = SESSION.lock() {
        *g = Some(Session { handle, tx: Some(tx), thread: Some(thread) });
    }
    log(&format!("attached devnum {devnum}, client id {id}"));
    Ok(true)
}

#[extendr]
fn spike_request(w: f64, h: f64, wait_ms: i32) -> bool {
    let g = SESSION.lock();
    let Ok(g) = g else { return false };
    let Some(tx) = g.as_ref().and_then(|s| s.tx.as_ref()) else { return false };
    log(&format!("request {w}x{h} wait {wait_ms}"));
    tx.try_send(Event::Request { w, h, wait_ms: wait_ms.max(0) as u32 }).is_ok()
}

#[extendr]
fn spike_render_main(w: f64, h: f64) -> extendr_api::Result<String> {
    let api = api().ok_or_else(|| Error::Other("unigd API unavailable".into()))?;
    let handle = SESSION
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|s| s.handle))
        .ok_or_else(|| Error::Other("not attached".into()))?;
    let t = Instant::now();
    let (status, svg) = render(api, handle, w, h, None);
    log(&format!("main render {w}x{h} -> status {status} in {:.1} ms", t.elapsed().as_secs_f64() * 1000.0));
    svg.ok_or_else(|| Error::Other("render failed".into()))
}

extendr_module! {
    mod unigdrs;
    fn spike_revision;
    fn spike_attach;
    fn spike_request;
    fn spike_render_main;
}
