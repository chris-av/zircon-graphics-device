//! A stand-in viewer for testing the R package without a display.
//!
//! Usage: fake_viewer <log file> [--size WxH] [--request WxH] [--request-plot ID]
//!                    [--request-delay MS] [--request-every MS] [--exit-after N]
//!
//! Binds the socket at `$XDG_RUNTIME_DIR/rplot/viewer.sock`, answers Hello with
//! the given window size, and appends one line per received message to the
//! log file, e.g. `PlotChanged 0 720x576`.
//!
//! With `--request WxH`, after the first `PlotChanged` it asks for a plot at
//! that size: the changed plot, or `--request-plot ID` once a later plot
//! exists. `--request-delay` waits before asking; `--request-every` keeps
//! asking (alternating with a slightly larger size) until the session ends.
//! With `--export-pdf`, it asks for the first plot as PDF once.
//! With `--exit-after N`, it exits after N messages (to test a viewer dying
//! mid-session).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::AtomicBool;
use std::time::Duration;

static EXPORT_PDF: AtomicBool = AtomicBool::new(false);

use rplot_protocol::*;
use std::io::Write;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn parse_size(s: &str) -> Size {
    let (w, h) = s.split_once('x').expect("WxH");
    Size {
        width: w.parse().expect("width"),
        height: h.parse().expect("height"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let log_path = args.first().expect("log file").clone();
    let opt = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let size = opt("--size").map_or(
        Size {
            width: 720.0,
            height: 576.0,
        },
        |s| parse_size(&s),
    );
    let request = opt("--request").map(|s| parse_size(&s));
    let exit_after: Option<usize> = opt("--exit-after").map(|s| s.parse().expect("N"));
    let ms = |name: &str| opt(name).map(|s| Duration::from_millis(s.parse().expect("MS")));
    EXPORT_PDF.store(args.iter().any(|a| a == "--export-pdf"), Ordering::SeqCst);
    let plan = request.map(|size| RequestPlan {
        size,
        plot: opt("--request-plot").map(|s| s.parse().expect("ID")),
        delay: ms("--request-delay").unwrap_or_default(),
        every: ms("--request-every"),
        zoom: opt("--request-zoom").map_or(1.0, |z| z.parse().expect("zoom")),
    });

    let path = socket_path().expect("socket path");
    ensure_private_dir(path.parent().expect("dir")).expect("private dir");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).expect("bind");
    let log = Arc::new(Mutex::new(
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .expect("log"),
    ));
    let count = Arc::new(AtomicUsize::new(0));
    // Tell the test we're listening.
    writeln!(log.lock().unwrap(), "Listening").unwrap();

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let log = log.clone();
        let count = count.clone();
        std::thread::spawn(move || serve(stream, size, plan, exit_after, log, count));
    }
}

#[derive(Clone, Copy)]
struct RequestPlan {
    size: Size,
    plot: Option<PlotId>,
    delay: Duration,
    every: Option<Duration>,
    zoom: f64,
}

/// Sends the planned request(s) for `plot` from its own thread.
fn start_requests(mut w: UnixStream, plan: RequestPlan, plot: PlotId) {
    std::thread::spawn(move || {
        std::thread::sleep(plan.delay);
        let mut id = 1;
        loop {
            let size = if id % 2 == 0 {
                Size {
                    width: plan.size.width + 20.0,
                    height: plan.size.height + 10.0,
                }
            } else {
                plan.size
            };
            let req = ToSession::RenderRequest {
                request_id: id,
                plot_id: plot,
                size,
                zoom: plan.zoom,
            };
            if write_frame(&mut w, &req).is_err() {
                return;
            }
            let Some(every) = plan.every else { return };
            std::thread::sleep(every);
            id += 1;
        }
    });
}

fn serve(
    mut s: UnixStream,
    size: Size,
    plan: Option<RequestPlan>,
    exit_after: Option<usize>,
    log: Arc<Mutex<std::fs::File>>,
    count: Arc<AtomicUsize>,
) {
    if accept_handshake(&mut s).is_err() {
        return;
    }
    let mut asked = false;
    let mut exported = false;
    loop {
        let msg: ToViewer = match read_frame(&mut s) {
            Ok(Some(m)) => m,
            _ => {
                writeln!(log.lock().unwrap(), "Disconnected").unwrap();
                return;
            }
        };
        let line = match &msg {
            ToViewer::Hello { pid, .. } => format!("Hello {pid}"),
            ToViewer::History { plots, .. } => format!("History {plots:?}"),
            ToViewer::PlotChanged { plot_id, size, .. } => {
                format!("PlotChanged {plot_id} {}x{}", size.width, size.height)
            }
            ToViewer::PlotRemoved { plot_id } => format!("PlotRemoved {plot_id}"),
            ToViewer::RenderResult {
                request_id,
                plot_id,
                size,
                zoom,
                svg,
                ..
            } => {
                let mut line = format!(
                    "RenderResult {request_id} {plot_id} {}x{}",
                    size.width, size.height
                );
                if *zoom != 1.0 {
                    // The page R laid the plot out on: the root viewBox.
                    let vb = svg
                        .split("viewBox=\"")
                        .nth(1)
                        .and_then(|r| r.split('"').next())
                        .map(|v| v.split_whitespace().skip(2).collect::<Vec<_>>().join("x"))
                        .unwrap_or_default();
                    line += &format!(" zoom {zoom} viewBox {vb}");
                }
                line
            }
            ToViewer::Busy { request_id } => format!("Busy {request_id}"),
            ToViewer::Exported { request_id, result } => match result {
                Ok(bytes) => format!(
                    "Exported {request_id} {} bytes, starts {:?}",
                    bytes.len(),
                    String::from_utf8_lossy(&bytes[..bytes.len().min(4)])
                ),
                Err(e) => format!("Exported {request_id} error {e}"),
            },
            ToViewer::DeviceActive(a) => format!("DeviceActive {a}"),
            ToViewer::SessionClosed => "SessionClosed".to_string(),
        };
        writeln!(log.lock().unwrap(), "{line}").unwrap();
        match msg {
            ToViewer::Hello { .. } => {
                write_frame(&mut s, &ToSession::HelloAck { window_size: size }).unwrap();
            }
            ToViewer::PlotChanged {
                plot_id,
                size,
                zoom,
                ..
            } if !asked => {
                if EXPORT_PDF.load(Ordering::SeqCst) && !exported {
                    exported = true;
                    let req = ToSession::Export {
                        request_id: 100,
                        plot_id,
                        size,
                        zoom,
                        format: ExportFormat::Pdf,
                    };
                    write_frame(&mut s, &req).unwrap();
                }
                if let Some(plan) = plan {
                    // With --request-plot, wait until a later plot exists.
                    if plan.plot.is_none_or(|p| p != plot_id) {
                        asked = true;
                        let target = plan.plot.unwrap_or(plot_id);
                        start_requests(s.try_clone().unwrap(), plan, target);
                    }
                }
            }
            _ => {}
        }
        if exit_after.is_some_and(|n| count.fetch_add(1, Ordering::SeqCst) + 1 >= n) {
            writeln!(log.lock().unwrap(), "Exiting").unwrap();
            std::process::exit(0);
        }
    }
}
