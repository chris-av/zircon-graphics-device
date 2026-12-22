use serde::{Deserialize, Serialize};

/// unigd's stable plot identifier within one R session.
pub type PlotId = u32;

/// A plot size in logical pixels (R device units at 72 dpi; unigd's units).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

/// Messages from an R session to the viewer.
///
/// `rev` is unigd's update ID (`upid`) when the SVG was rendered. It only grows
/// within a session, so the viewer keeps the highest one per plot and discards
/// anything older.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToViewer {
    /// First message after the handshake.
    Hello {
        session_id: u64,
        pid: u32,
        /// Short human-readable label, such as "R 4.6.2 (pid 1234)".
        label: String,
    },
    /// The plot history (oldest first). Sent whenever it changes.
    History { rev: u32, plots: Vec<PlotId> },
    /// A finished frame of a plot, rendered after R drew it, at the
    /// window's size and zoom.
    PlotChanged {
        plot_id: PlotId,
        rev: u32,
        size: Size,
        zoom: f64,
        svg: String,
    },
    /// A plot left the history.
    PlotRemoved { plot_id: PlotId },
    /// Answer to a [`ToSession::RenderRequest`].
    RenderResult {
        request_id: u64,
        plot_id: PlotId,
        rev: u32,
        size: Size,
        zoom: f64,
        svg: String,
    },
    /// Answer to a [`ToSession::Export`]: the file's bytes, or why not.
    Exported {
        request_id: u64,
        result: Result<Vec<u8>, String>,
    },
    /// R could not run a [`ToSession::RenderRequest`] in time. The session
    /// retries by itself and sends a `RenderResult` later.
    Busy { request_id: u64 },
    /// Whether this session's device is R's active device (false when, for
    /// example, RStudio has made its own device current).
    DeviceActive(bool),
    /// The device was closed. No further messages follow.
    SessionClosed,
}

/// Messages from the viewer to an R session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToSession {
    /// Answer to `Hello`: the logical size the plot area of the session's
    /// window has (or will have).
    HelloAck { window_size: Size },
    /// Render `plot_id` at `size` (logical pixels). `zoom` > 1 makes text and
    /// symbols larger. Newer requests supersede older ones.
    RenderRequest {
        request_id: u64,
        plot_id: PlotId,
        size: Size,
        zoom: f64,
    },
    /// The user deleted this plot in the viewer and did not undo it.
    RemovePlot { plot_id: PlotId },
    /// Render `plot_id` with one of unigd's file renderers, for saving.
    Export {
        request_id: u64,
        plot_id: PlotId,
        size: Size,
        zoom: f64,
        format: ExportFormat,
    },
}

/// File formats only R can produce. (PNG and SVG come from the viewer.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExportFormat {
    /// unigd's Cairo PDF renderer.
    Pdf,
}
