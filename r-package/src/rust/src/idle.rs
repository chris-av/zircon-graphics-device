//! Asks R's main thread "are you idle?" without running any R code.
//!
//! PLAN.md §5: show only finished frames. A plot is finished when R stops
//! drawing *and* is no longer computing: at the prompt, in `Sys.sleep()`, or
//! waiting for input. R runs its input handlers exactly then. So we register
//! one handler on a pipe: a worker that wants to know writes a byte, and the
//! handler (on the main thread, only when R is idle) drains the pipe and
//! wakes every client. While R computes, no answer comes, and the worker
//! falls back to a timeout.
//!
//! The handler never calls back into R and never blocks: it reads from a
//! pipe that select() reported readable and sets flags under short-lived
//! mutexes.
use std::ffi::{c_int, c_void};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::sync::{Mutex, OnceLock, Weak};

/// The part of `R_ext/eventloop.h` we use. `InputHandler` stays opaque.
#[repr(C)]
struct InputHandler {
    _private: [u8; 0],
}

type InputHandlerProc = unsafe extern "C" fn(*mut c_void);

extern "C" {
    static mut R_InputHandlers: *mut InputHandler;
    fn addInputHandler(
        handlers: *mut InputHandler,
        fd: c_int,
        handler: Option<InputHandlerProc>,
        activity: c_int,
    ) -> *mut InputHandler;
}

/// Activity tag for our handler; R only uses it to tell handlers apart.
const ACTIVITY: c_int = 0x7270; // "rp"

/// Anything that wants to hear when R is idle.
pub trait IdleListener: Send + Sync {
    fn r_is_idle(&self);
}

struct Probe {
    reader: Mutex<std::io::PipeReader>,
    writer: Mutex<std::io::PipeWriter>,
    pid: u32,
    listeners: Mutex<Vec<Weak<dyn IdleListener>>>,
    /// A byte is in the pipe and not yet read; don't write another.
    pending: Mutex<bool>,
}

static PROBE: OnceLock<Option<Probe>> = OnceLock::new();

/// Registers the input handler (once per R process) and `listener`.
/// Main thread only. Returns false if the handler could not be set up; the
/// caller then relies on its timeout alone.
pub fn register(listener: Weak<dyn IdleListener>) -> bool {
    let probe = PROBE.get_or_init(|| {
        let (reader, writer) = std::io::pipe().ok()?;
        let fd = reader.as_raw_fd();
        // SAFETY: main thread (called from rplot_attach_). R_InputHandlers is
        // R's handler list, which only the main thread touches; we read the
        // pointer and pass it straight to addInputHandler, as R's own
        // packages do. `on_readable` is a plain function that stays valid for
        // the life of the process; the pipe is never closed (it lives in a
        // static), so the fd stays valid too.
        let added = unsafe {
            let handlers = std::ptr::addr_of_mut!(R_InputHandlers).read();
            addInputHandler(handlers, fd, Some(on_readable), ACTIVITY)
        };
        if added.is_null() {
            return None;
        }
        Some(Probe {
            reader: Mutex::new(reader),
            writer: Mutex::new(writer),
            pid: std::process::id(),
            listeners: Mutex::new(Vec::new()),
            pending: Mutex::new(false),
        })
    });
    let Some(probe) = probe else { return false };
    if let Ok(mut l) = probe.listeners.lock() {
        l.retain(|w| w.strong_count() > 0);
        l.push(listener);
    }
    true
}

/// Asks R to report when it is next idle. Any thread. Returns false if
/// there is no probe (the caller should not wait for an answer).
pub fn ask() -> bool {
    let Some(Some(probe)) = PROBE.get() else {
        return false;
    };
    let Ok(mut pending) = probe.pending.lock() else {
        return false;
    };
    if !*pending {
        let ok = probe
            .writer
            .lock()
            .map(|mut w| w.write_all(&[1]).is_ok())
            .unwrap_or(false);
        if !ok {
            return false;
        }
        *pending = true;
    }
    true
}

/// R calls this on the main thread when the pipe is readable, which only
/// happens while R is idle.
unsafe extern "C" fn on_readable(_data: *mut c_void) {
    let _ = std::panic::catch_unwind(|| {
        let Some(Some(probe)) = PROBE.get() else {
            return;
        };
        // Drain: select() said the pipe is readable, so this read returns
        // at once. A forked child (mclapply) drains too, or R would spin on
        // a readable fd, but tells nobody: the listeners are the parent's.
        // The parent then falls back to its timeout for that one frame.
        let mut buf = [0u8; 64];
        if let Ok(mut r) = probe.reader.lock() {
            let _ = r.read(&mut buf);
        }
        if let Ok(mut p) = probe.pending.lock() {
            *p = false;
        }
        if probe.pid != std::process::id() {
            return;
        }
        let listeners: Vec<_> = probe
            .listeners
            .lock()
            .map(|l| l.iter().filter_map(Weak::upgrade).collect())
            .unwrap_or_default();
        for l in listeners {
            l.r_is_idle();
        }
    });
}
