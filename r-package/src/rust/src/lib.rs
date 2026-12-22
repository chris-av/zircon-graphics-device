//! Rust side of the rplot R package. The functions here are called from R on
//! the main thread and stay small (extendr catches panics and turns errors
//! into R errors before any longjmp).
use extendr_api::prelude::*;
use std::path::PathBuf;
use std::sync::Mutex;

mod client;
mod connect;
mod idle;
mod unigd;

/// A connection made by `rplot_connect_`, waiting for the device to attach.
static PENDING: Mutex<Option<(connect::Connection, client::ConnectInfo)>> = Mutex::new(None);

/// "" if unigd's API is usable, otherwise why not.
#[extendr]
fn rplot_check_api_() -> String {
    match unigd::Api::get() {
        Ok(_) => String::new(),
        Err(e) => e,
    }
}

/// Connects to the viewer (starting it if needed). Returns
/// c(status, message, width, height) where status is "ok", "no_display",
/// "no_viewer" or "failed".
#[extendr]
fn rplot_connect_(viewer: &str, label: &str) -> Vec<String> {
    let viewer = (!viewer.is_empty()).then(|| PathBuf::from(viewer));
    let session_id = session_id();
    let result = connect::connect_or_spawn(viewer.as_deref(), session_id, label);
    match result {
        Ok(conn) => {
            let (w, h) = (conn.window_size.width, conn.window_size.height);
            let info = client::ConnectInfo {
                viewer,
                session_id,
                label: label.to_string(),
            };
            if let Ok(mut g) = PENDING.lock() {
                *g = Some((conn, info));
            }
            vec!["ok".into(), String::new(), w.to_string(), h.to_string()]
        }
        Err(e) => {
            let status = match e {
                connect::ConnectError::NoDisplay(_) => "no_display",
                connect::ConnectError::NoViewer(_) => "no_viewer",
                connect::ConnectError::Failed(_) => "failed",
            };
            vec![status.into(), e.to_string(), String::new(), String::new()]
        }
    }
}

/// Attaches the pending connection to unigd device `devnum`. Returns "" on
/// success, otherwise an error message.
#[extendr]
fn rplot_attach_(devnum: i32) -> String {
    let api = match unigd::Api::get() {
        Ok(a) => a,
        Err(e) => return e,
    };
    let Some((conn, info)) = PENDING.lock().ok().and_then(|mut g| g.take()) else {
        return "no pending viewer connection".into();
    };
    match client::attach(api, devnum, conn, info) {
        Ok(()) => String::new(),
        Err(e) => e,
    }
}

/// Drops a pending connection (when opening the device failed).
#[extendr]
fn rplot_cancel_() {
    if let Ok(mut g) = PENDING.lock() {
        g.take();
    }
}

/// c(connected, session id, viewer path) for device `devnum`, or an empty
/// vector if it is not an rplot device.
#[extendr]
fn rplot_info_(devnum: i32) -> Vec<String> {
    let Ok(api) = unigd::Api::get() else {
        return Vec::new();
    };
    let Some(c) = client::get(api, devnum) else {
        return Vec::new();
    };
    vec![
        c.connected
            .load(std::sync::atomic::Ordering::Relaxed)
            .to_string(),
        format!("{:016x}", c.info.session_id),
        c.info
            .viewer
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
    ]
}

fn session_id() -> u64 {
    // Unique enough across sessions and devices: time, pid and a counter.
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    t ^ ((std::process::id() as u64) << 32)
        ^ COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

extendr_module! {
    mod rplot;
    fn rplot_check_api_;
    fn rplot_connect_;
    fn rplot_attach_;
    fn rplot_cancel_;
    fn rplot_info_;
}
