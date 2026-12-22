//! A stand-in viewer for testing the R package without a display.
//!
//! Usage: fake_viewer <log file> [--size WxH] [--request WxH] [--exit-after N]
//!
//! Binds the socket at `$XDG_RUNTIME_DIR/rplot/viewer.sock`, answers Hello with
//! the given window size, and appends one line per received message to the
//! log file, e.g. `PlotChanged 0 720x576`. With `--request`, it asks for the
//! first plot again at that size. With `--exit-after N`, it exits after N
//! messages (to test a viewer dying mid-session).
#![allow(clippy::unwrap_used, clippy::expect_used)]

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
        std::thread::spawn(move || serve(stream, size, request, exit_after, log, count));
    }
}

fn serve(
    mut s: UnixStream,
    size: Size,
    request: Option<Size>,
    exit_after: Option<usize>,
    log: Arc<Mutex<std::fs::File>>,
    count: Arc<AtomicUsize>,
) {
    if accept_handshake(&mut s).is_err() {
        return;
    }
    let mut asked = false;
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
                ..
            } => {
                format!(
                    "RenderResult {request_id} {plot_id} {}x{}",
                    size.width, size.height
                )
            }
            ToViewer::Busy { request_id } => format!("Busy {request_id}"),
            ToViewer::DeviceActive(a) => format!("DeviceActive {a}"),
            ToViewer::SessionClosed => "SessionClosed".to_string(),
        };
        writeln!(log.lock().unwrap(), "{line}").unwrap();
        match msg {
            ToViewer::Hello { .. } => {
                write_frame(&mut s, &ToSession::HelloAck { window_size: size }).unwrap();
            }
            ToViewer::PlotChanged { plot_id, .. } if !asked => {
                if let Some(r) = request {
                    asked = true;
                    let _ = write_frame(
                        &mut s,
                        &ToSession::RenderRequest {
                            request_id: 1,
                            plot_id,
                            size: r,
                            zoom: 1.0,
                        },
                    );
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
