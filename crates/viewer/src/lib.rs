//! Library part of rplot-viewer: the pieces that don't need a window, so
//! tests and benchmarks can use them.

/// Logs to stderr, with a timestamp, when `RPLOT_DEBUG` is set.
#[macro_export]
macro_rules! log {
    ($($t:tt)*) => {
        if std::env::var_os("RPLOT_DEBUG").is_some() {
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() % 100_000);
            eprintln!("{ms:>5} rplot-viewer: {}", format!($($t)*));
        }
    };
}

pub mod config;
pub mod render;
