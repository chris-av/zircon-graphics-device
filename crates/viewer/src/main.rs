//! rplot-viewer: one process serving every R session's plot window.
mod app;
mod plot_view;
mod render;
mod server;

use adw::prelude::*;
use gtk::glib;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Logs to stderr when `RPLOT_DEBUG` is set.
#[macro_export]
macro_rules! log {
    ($($t:tt)*) => {
        if std::env::var_os("RPLOT_DEBUG").is_some() {
            eprintln!("rplot-viewer: {}", format!($($t)*));
        }
    };
}

/// Quit after this long with no sessions and no windows.
const IDLE_QUIT: Duration = Duration::from_secs(300);

fn main() -> glib::ExitCode {
    let app = adw::Application::builder()
        .application_id(app::APP_ID)
        .flags(gtk::gio::ApplicationFlags::default())
        .build();

    // Only the primary instance gets `startup`. A second rplot-viewer started
    // at the same moment activates the primary over D-Bus and exits.
    type Running = (server::Server, Rc<app::App>);
    let state: Rc<RefCell<Option<Running>>> = Rc::new(RefCell::new(None));
    let st = state.clone();
    app.connect_startup(move |gapp| {
        let (ev_tx, ev_rx) = async_channel::unbounded();
        let server = match server::start(ev_tx) {
            Ok(s) => s,
            Err(server::BindError::AlreadyRunning) => {
                eprintln!("rplot-viewer: another viewer is already running");
                gapp.quit();
                return;
            }
            Err(e) => {
                eprintln!("rplot-viewer: {e}");
                gapp.quit();
                return;
            }
        };
        let (queue, raster_rx) = render::start(Box::new(render::ResvgRenderer::new()));
        let controller = app::App::new(gapp.clone(), queue);

        let c = controller.clone();
        glib::spawn_future_local(async move {
            while let Ok(ev) = ev_rx.recv().await {
                c.handle_event(ev);
            }
        });
        let c = controller.clone();
        glib::spawn_future_local(async move {
            while let Ok(r) = raster_rx.recv().await {
                match r {
                    Ok(r) => c.handle_raster(r),
                    Err((slot, e)) => crate::log!("session {slot}: render failed: {e}"),
                }
            }
        });

        // Stay alive without windows while sessions may connect; quit when
        // idle for a while so a stale viewer doesn't linger.
        let hold = gapp.hold();
        let c = controller.clone();
        let g = gapp.clone();
        let idle_since = RefCell::new(None::<Instant>);
        let mut hold = Some(hold);
        glib::timeout_add_seconds_local(10, move || {
            let idle = !c.has_sessions() && g.windows().is_empty();
            let mut since = idle_since.borrow_mut();
            match (idle, *since) {
                (false, _) => *since = None,
                (true, None) => *since = Some(Instant::now()),
                (true, Some(t)) if t.elapsed() >= IDLE_QUIT => {
                    hold.take();
                    g.quit();
                    return glib::ControlFlow::Break;
                }
                _ => {}
            }
            glib::ControlFlow::Continue
        });

        st.replace(Some((server, controller)));
    });
    // Activation (e.g. a second launch) needs no window of its own.
    app.connect_activate(|_| {});

    let code = app.run_with_args::<&str>(&[]);
    drop(state.take());
    code
}
