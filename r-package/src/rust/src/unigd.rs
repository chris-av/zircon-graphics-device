//! Bindings to the unigd C API, v1 (unigd 1.0.0's `include/unigd_api_v1.h`).
//!
//! The structs mirror the header field by field (DECISIONS.md D2). Members
//! are only ever appended upstream, and [`Api::get`] refuses any unigd below
//! API revision 2, so every field used here exists.
use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::OnceLock;

pub type Handle = *mut c_void;
pub type PlotId = u32;

pub const CALL_OK: i32 = 0;
pub const CALL_FAILED: i32 = 1;
pub const CALL_BUSY: i32 = 2;

pub const REQUIRED_REVISION: i32 = 2;

#[repr(C)]
pub struct GraphicsClient {
    pub start: Option<unsafe extern "C" fn(*mut c_void)>,
    pub close: Option<unsafe extern "C" fn(*mut c_void)>,
    pub state_change: Option<unsafe extern "C" fn(*mut c_void)>,
    pub info: Option<unsafe extern "C" fn(*mut c_void) -> *const c_char>,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DeviceState {
    pub upid: c_int,
    pub hsize: u32,
    pub active: bool,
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
struct FindResults {
    state: DeviceState,
    size: u32,
    ids: *mut PlotId,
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
    device_render_create: unsafe extern "C" fn(
        Handle,
        *const c_char,
        PlotId,
        RenderArgs,
        *mut RenderAccess,
    ) -> *mut c_void,
    device_render_destroy: unsafe extern "C" fn(*mut c_void),
    device_plots_remove: unsafe extern "C" fn(Handle, PlotId) -> bool,
    device_plots_clear: unsafe extern "C" fn(Handle) -> bool,
    device_plots_find: unsafe extern "C" fn(Handle, i32, u32, *mut FindResults) -> *mut c_void,
    device_plots_find_destroy: unsafe extern "C" fn(*mut c_void),
    renderers: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    renderers_destroy: unsafe extern "C" fn(*mut c_void),
    renderers_find: unsafe extern "C" fn(*const c_char, *mut c_void) -> *mut c_void,
    renderers_find_destroy: unsafe extern "C" fn(*mut c_void),
    // Revision 1
    device_render_create_wait: unsafe extern "C" fn(
        Handle,
        *const c_char,
        PlotId,
        RenderArgs,
        *mut RenderAccess,
        u32,
        *mut i32,
    ) -> *mut c_void,
    device_plots_remove_wait: unsafe extern "C" fn(Handle, PlotId, u32) -> i32,
    device_plots_clear_wait: unsafe extern "C" fn(Handle, u32) -> i32,
    // Revision 2
    device_plot_stats: unsafe extern "C" fn(Handle, PlotId, *mut c_void) -> bool,
}

extern "C" {
    fn R_GetCCallable(
        package: *const c_char,
        name: *const c_char,
    ) -> Option<unsafe extern "C" fn()>;
}

/// The unigd vtable. Copyable reference to a static owned by unigd.
#[derive(Clone, Copy)]
pub struct Api(&'static ApiV1);

// SAFETY: the vtable is immutable after creation, and unigd documents every
// function except device_attach and device_get as safe to call from any
// thread. Those two are only called from R's main thread (see their docs).
unsafe impl Send for Api {}
// SAFETY: as above.
unsafe impl Sync for Api {}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

/// A rendered plot.
pub struct Rendered {
    pub status: i32,
    pub data: Option<Vec<u8>>,
}

impl Api {
    /// Gets the vtable, checking the revision. Must first be called on R's
    /// main thread with unigd's namespace loaded (the R wrapper ensures it).
    pub fn get() -> Result<Api, String> {
        API.get_or_init(|| {
            // SAFETY: called on R's main thread after `requireNamespace("unigd")`;
            // both strings are NUL-terminated. R_GetCCallable raises an R error
            // if unigd is not loaded, which the R wrapper rules out.
            let f = unsafe { R_GetCCallable(c"unigd".as_ptr(), c"api_v1_create".as_ptr()) };
            let f = f.ok_or_else(|| "unigd does not export api_v1_create".to_string())?;
            // SAFETY: unigd_api.h declares api_v1_create as int(unigd_api_v1 **).
            let create: unsafe extern "C" fn(*mut *const ApiV1) -> c_int = unsafe { std::mem::transmute(f) };
            let mut p: *const ApiV1 = std::ptr::null();
            // SAFETY: p is a valid out-pointer; unigd fills it with a static vtable.
            unsafe { create(&mut p) };
            // SAFETY: p is null or points to unigd's vtable, which lives as long
            // as unigd's shared library (never unloaded while we are loaded,
            // since we import it).
            let api = unsafe { p.as_ref() }.ok_or_else(|| "unigd returned no API".to_string())?;
            let api = Api(api);
            let rev = api.revision();
            if rev < REQUIRED_REVISION {
                return Err(format!(
                    "{} provides C API revision {rev}, but rplot needs revision {REQUIRED_REVISION} \
                     (unigd 1.0.0 or later). Update it with install.packages(\"unigd\").",
                    api.info()
                ));
            }
            Ok(api)
        })
        .clone()
    }

    /// "unigd <version>".
    pub fn info(self) -> String {
        // SAFETY: info() returns a static NUL-terminated string.
        let p = unsafe { (self.0.info)() };
        if p.is_null() {
            return String::new();
        }
        // SAFETY: non-null, NUL-terminated, static.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }

    /// The revision as unigd_api_v1_revision() in unigd_api.h computes it.
    pub fn revision(self) -> i32 {
        revision_of(&self.info())
    }

    pub fn register_client_id(self) -> u32 {
        // SAFETY: thread-safe, no arguments.
        unsafe { (self.0.register_client_id)() }
    }

    /// Attaches a client. **Main thread only.**
    ///
    /// # Safety
    /// `client` must stay valid until the device's `close` callback has
    /// returned, and `data` must be valid for every callback until then.
    pub unsafe fn device_attach(
        self,
        devnum: i32,
        client: *mut GraphicsClient,
        id: u32,
        data: *mut c_void,
    ) -> Handle {
        // SAFETY: forwarded from the caller's contract.
        unsafe { (self.0.device_attach)(devnum, client, id, data) }
    }

    /// Our client data for a device, or null. **Main thread only.**
    pub fn device_get(self, devnum: i32, id: u32) -> *mut c_void {
        // SAFETY: plain lookup; called on the main thread by our R wrappers.
        unsafe { (self.0.device_get)(devnum, id) }
    }

    /// # Safety
    /// `h` came from `device_attach` and is destroyed only once.
    pub unsafe fn device_destroy(self, h: Handle) {
        // SAFETY: forwarded from the caller's contract.
        unsafe { (self.0.device_destroy)(h) }
    }

    /// # Safety
    /// `h` is a live handle.
    pub unsafe fn device_state(self, h: Handle) -> DeviceState {
        // SAFETY: forwarded from the caller's contract; thread-safe.
        unsafe { (self.0.device_state)(h) }
    }

    /// All plot IDs, oldest first.
    ///
    /// # Safety
    /// `h` is a live handle.
    pub unsafe fn plot_ids(self, h: Handle) -> (DeviceState, Vec<PlotId>) {
        let mut res = FindResults {
            state: DeviceState::default(),
            size: 0,
            ids: std::ptr::null_mut(),
        };
        // SAFETY: h is live (caller); res is a valid out-pointer. Offset 0 and
        // limit 0 ask for every plot.
        let fh = unsafe { (self.0.device_plots_find)(h, 0, 0, &mut res) };
        if fh.is_null() {
            return (res.state, Vec::new());
        }
        let ids = if res.ids.is_null() || res.size == 0 {
            Vec::new()
        } else {
            // SAFETY: unigd guarantees `ids` holds `size` entries until the
            // find handle is destroyed.
            unsafe { std::slice::from_raw_parts(res.ids, res.size as usize) }.to_vec()
        };
        // SAFETY: fh came from device_plots_find and is destroyed once.
        unsafe { (self.0.device_plots_find_destroy)(fh) };
        (res.state, ids)
    }

    /// Renders a plot as SVG, waiting at most `wait_ms` for R's main thread.
    ///
    /// # Safety
    /// `h` is a live handle.
    pub unsafe fn render_svg(
        self,
        h: Handle,
        plot: PlotId,
        width: f64,
        height: f64,
        zoom: f64,
        wait_ms: u32,
    ) -> Rendered {
        // SAFETY: forwarded from the caller's contract.
        unsafe { self.render(h, c"svg", plot, width, height, zoom, wait_ms) }
    }

    /// Renders a plot with unigd renderer `renderer` (e.g. "svg", "pdf") at
    /// `width` x `height` (output units), content enlarged by `zoom`,
    /// waiting at most `wait_ms` for R's main thread.
    ///
    /// # Safety
    /// `h` is a live handle.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn render(
        self,
        h: Handle,
        renderer: &std::ffi::CStr,
        plot: PlotId,
        width: f64,
        height: f64,
        zoom: f64,
        wait_ms: u32,
    ) -> Rendered {
        let mut acc = RenderAccess {
            buffer: std::ptr::null(),
            size: 0,
        };
        let mut status = CALL_FAILED;
        // unigd's C API multiplies the size by `scale`, so the output would
        // be (width*zoom) x (height*zoom). We want width x height with text
        // and symbols `zoom` times larger: lay out on a page `zoom` times
        // smaller, then scale up (as unigd's R function ugd_render does).
        let zoom = if zoom.is_finite() && zoom > 0.0 {
            zoom
        } else {
            1.0
        };
        let args = RenderArgs {
            width: width / zoom,
            height: height / zoom,
            scale: zoom,
        };
        // SAFETY: h is live (caller); renderer ID is NUL-terminated; out-pointers
        // are valid for the call.
        let rh = unsafe {
            (self.0.device_render_create_wait)(
                h,
                renderer.as_ptr(),
                plot,
                args,
                &mut acc,
                wait_ms,
                &mut status,
            )
        };
        if rh.is_null() {
            return Rendered { status, data: None };
        }
        let data = if acc.buffer.is_null() {
            Vec::new()
        } else {
            // SAFETY: the buffer holds `size` bytes until render_destroy.
            unsafe { std::slice::from_raw_parts(acc.buffer, acc.size as usize) }.to_vec()
        };
        // SAFETY: rh came from render_create_wait and is destroyed once.
        unsafe { (self.0.device_render_destroy)(rh) };
        Rendered {
            status,
            data: Some(data),
        }
    }

    /// # Safety
    /// `h` is a live handle.
    pub unsafe fn remove_plot(self, h: Handle, plot: PlotId, wait_ms: u32) -> i32 {
        // SAFETY: forwarded; thread-safe.
        unsafe { (self.0.device_plots_remove_wait)(h, plot, wait_ms) }
    }

    /// Prints a message on the R console. Safe from any thread.
    pub fn log(self, msg: &str) {
        let clean: String = msg.chars().filter(|c| *c != '\0').collect();
        if let Ok(c) = std::ffi::CString::new(clean) {
            // SAFETY: NUL-terminated string valid for the call; log is thread-safe.
            unsafe { (self.0.log)(c.as_ptr()) };
        }
    }
}

/// Parses "unigd X.Y.Z[.W]" into the API revision, as unigd_api.h does.
pub fn revision_of(info: &str) -> i32 {
    let Some(ver) = info.strip_prefix("unigd ") else {
        return 0;
    };
    let mut v = [0i64; 4];
    for (slot, part) in v.iter_mut().zip(ver.split('.')) {
        let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
        match digits.parse() {
            Ok(n) => *slot = n,
            Err(_) => break,
        }
    }
    let firsts = [[0, 2, 0, 9002], [0, 2, 0, 9005]];
    let mut rev = 0;
    for (r, f) in firsts.iter().enumerate() {
        if v < *f {
            break;
        }
        rev = r as i32 + 1;
    }
    rev
}

#[cfg(test)]
mod tests {
    use super::revision_of;

    #[test]
    fn revisions() {
        assert_eq!(revision_of("unigd 0.2.0"), 0);
        assert_eq!(revision_of("unigd 0.2.0.9002"), 1);
        assert_eq!(revision_of("unigd 0.2.0.9005"), 2);
        assert_eq!(revision_of("unigd 1.0.0"), 2);
        assert_eq!(revision_of("unigd 1.2"), 2);
        assert_eq!(revision_of("something else"), 0);
    }
}
