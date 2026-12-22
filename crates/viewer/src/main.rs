//! rplot-viewer: one process serving every R session's plot window.
mod app;
mod plot_view;
mod server;

use rplot_viewer::{config, log, render};

use adw::prelude::*;
use gtk::glib;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Quit after this long with no sessions and no windows.
const IDLE_QUIT: Duration = Duration::from_secs(300);

fn main() -> glib::ExitCode {
    // RPLOT_VIEWER_ISOLATED (for tests): skip the D-Bus single-instance
    // check, so a viewer with its own XDG_RUNTIME_DIR can run beside the
    // user's. The socket lock still allows one viewer per runtime dir.
    let flags = if std::env::var_os("RPLOT_VIEWER_ISOLATED").is_some() {
        gtk::gio::ApplicationFlags::NON_UNIQUE
    } else {
        gtk::gio::ApplicationFlags::default()
    };
    let app = adw::Application::builder()
        .application_id(app::APP_ID)
        .flags(flags)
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
        load_css();
        let (queue, raster_rx) = render::start(Box::new(render::ResvgRenderer::new()));
        let (cfg, problem) = match config::path() {
            Some(p) => config::load_from(&p),
            None => (config::Config::default(), None),
        };
        if let Some(problem) = problem {
            eprintln!("rplot-viewer: {problem}");
        }
        let controller = app::App::new(gapp.clone(), queue, cfg);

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
                    Err((slot, e)) => log!("session {slot}: render failed: {e}"),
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

/// Styling for the viewer's own (transient) controls; the plot is untouched.
fn load_css() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let css = gtk::CssProvider::new();
    css.load_from_string(
        // Controls follow the light/dark theme (libadwaita's colours); the
        // plot itself is never recoloured.
        ".rplot-pill, .rplot-controls { \
           background-color: alpha(@window_bg_color, 0.92); color: @window_fg_color; \
           border-radius: 999px; box-shadow: 0 1px 4px alpha(black, 0.25); } \
         .rplot-pill { padding: 4px 10px; font-size: smaller; } \
         .rplot-controls { padding: 3px; } \
         .rplot-count { padding: 0 6px; min-width: 4em; }",
    );
    gtk::style_context_add_provider_for_display(
        &display,
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}
