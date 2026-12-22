//! Finding, starting and connecting to the viewer. No R API here, so it can
//! run on any thread.
use rplot_protocol::{
    client_handshake, read_frame, socket_path, write_frame, Size, ToSession, ToViewer,
};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Why we could not reach a viewer, in words for the user.
#[derive(Debug)]
pub enum ConnectError {
    /// No usable Wayland display: the viewer can't be started here.
    NoDisplay(String),
    /// The viewer binary is missing or failed to start.
    NoViewer(String),
    Failed(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectError::NoDisplay(s) | ConnectError::NoViewer(s) | ConnectError::Failed(s) => {
                f.write_str(s)
            }
        }
    }
}

pub struct Connection {
    pub stream: UnixStream,
    pub window_size: Size,
}

const IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Connects to a running viewer and introduces this session.
pub fn connect_existing(session_id: u64, label: &str) -> Result<Connection, ConnectError> {
    let path = socket_path().map_err(|e| ConnectError::Failed(e.to_string()))?;
    let mut stream = UnixStream::connect(&path)
        .map_err(|e| ConnectError::Failed(format!("{}: {e}", path.display())))?;
    stream.set_read_timeout(Some(IO_TIMEOUT)).map_err(io_err)?;
    stream.set_write_timeout(Some(IO_TIMEOUT)).map_err(io_err)?;
    client_handshake(&mut stream).map_err(|e| ConnectError::Failed(e.to_string()))?;
    write_frame(
        &mut stream,
        &ToViewer::Hello {
            session_id,
            pid: std::process::id(),
            label: label.to_string(),
        },
    )
    .map_err(|e| ConnectError::Failed(e.to_string()))?;
    let window_size = match read_frame::<_, ToSession>(&mut stream) {
        Ok(Some(ToSession::HelloAck { window_size })) => window_size,
        Ok(_) => {
            return Err(ConnectError::Failed(
                "the viewer did not answer Hello".into(),
            ))
        }
        Err(e) => return Err(ConnectError::Failed(e.to_string())),
    };
    stream.set_read_timeout(None).map_err(io_err)?;
    Ok(Connection {
        stream,
        window_size,
    })
}

fn io_err(e: std::io::Error) -> ConnectError {
    ConnectError::Failed(e.to_string())
}

/// Checks that `WAYLAND_DISPLAY` names a compositor socket that accepts
/// connections. A long-lived tmux server can hold a value from an old login.
pub fn check_wayland() -> Result<(), ConnectError> {
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    if display.is_empty() {
        return Err(ConnectError::NoDisplay(
            "WAYLAND_DISPLAY is not set, so there is no Wayland display to open a window on".into(),
        ));
    }
    let path = if display.starts_with('/') {
        Path::new(&display).to_path_buf()
    } else {
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
        Path::new(&runtime).join(&display)
    };
    if UnixStream::connect(&path).is_err() {
        let tmux = if std::env::var_os("TMUX").is_some() {
            " You are inside tmux, whose server may hold an outdated value. In a fresh \
              terminal run `tmux set-environment -g WAYLAND_DISPLAY \"$WAYLAND_DISPLAY\"`, \
              then restart R (or add WAYLAND_DISPLAY to tmux's update-environment option)."
        } else {
            ""
        };
        return Err(ConnectError::NoDisplay(format!(
            "WAYLAND_DISPLAY={display}, but no compositor answers at {}.{tmux}",
            path.display()
        )));
    }
    Ok(())
}

/// Starts the viewer detached from R: its own process group, so Ctrl-C in R
/// doesn't reach it, and no shared stdio. A thread reaps it when it exits.
pub fn spawn_viewer(binary: &Path) -> Result<(), ConnectError> {
    let mut cmd = Command::new(binary);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if std::env::var_os("RPLOT_DEBUG").is_some() {
        cmd.stderr(Stdio::inherit());
    }
    let mut child = cmd.spawn().map_err(|e| {
        ConnectError::NoViewer(format!("could not start {}: {e}", binary.display()))
    })?;
    let _ = std::thread::Builder::new()
        .name("rplot-reap".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

/// Connects, starting the viewer first if none is running.
pub fn connect_or_spawn(
    binary: Option<&Path>,
    session_id: u64,
    label: &str,
) -> Result<Connection, ConnectError> {
    let first = match connect_existing(session_id, label) {
        Ok(c) => return Ok(c),
        Err(e) => e,
    };
    let Some(binary) = binary else {
        return Err(ConnectError::NoViewer(format!(
            "no running viewer ({first}) and the rplot-viewer program was not found. Install it, or \
             point options(rplot.viewer = \"/path/to/rplot-viewer\") at it."
        )));
    };
    check_wayland()?;
    spawn_viewer(binary)?;
    // A cold GTK start takes a few hundred ms. Two sessions may race to
    // spawn; the loser's viewer exits and both connect to the winner.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut delay = Duration::from_millis(20);
    loop {
        std::thread::sleep(delay);
        match connect_existing(session_id, label) {
            Ok(c) => return Ok(c),
            Err(e) if Instant::now() >= deadline => {
                return Err(ConnectError::Failed(format!(
                    "started {} but could not connect: {e}",
                    binary.display()
                )))
            }
            Err(_) => delay = (delay * 2).min(Duration::from_millis(200)),
        }
    }
}
