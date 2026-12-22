//! Socket server: accepts R sessions on background threads and forwards their
//! messages to the UI thread. Nothing here touches GTK.
use rplot_protocol::{
    accept_handshake, ensure_private_dir, read_frame, socket_path, write_frame, ToSession, ToViewer,
};
use std::fs::File;
use std::io;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

pub type ConnId = u64;

/// Events delivered to the UI thread.
pub enum Event {
    Connected {
        conn: ConnId,
        session_id: u64,
        label: String,
        tx: mpsc::Sender<ToSession>,
    },
    Message {
        conn: ConnId,
        msg: ToViewer,
    },
    Disconnected {
        conn: ConnId,
        reason: Option<String>,
    },
}

/// Owns the socket and its lock for the life of the process.
pub struct Server {
    _lock: File,
    path: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[derive(Debug)]
pub enum BindError {
    /// Another viewer owns the socket.
    AlreadyRunning,
    Other(String),
}

impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BindError::AlreadyRunning => write!(f, "another rplot-viewer is already running"),
            BindError::Other(s) => f.write_str(s),
        }
    }
}

/// Binds the socket and starts the acceptor thread.
///
/// A lock file next to the socket decides which process owns it, so two
/// viewers starting at the same moment can't both bind, and a socket left by
/// a crashed viewer is replaced safely.
pub fn start(events: async_channel::Sender<Event>) -> Result<Server, BindError> {
    let path = socket_path().map_err(|e| BindError::Other(e.to_string()))?;
    let dir = path
        .parent()
        .ok_or_else(|| BindError::Other("socket path has no parent".into()))?
        .to_path_buf();
    ensure_private_dir(&dir).map_err(|e| BindError::Other(e.to_string()))?;

    let lock = File::create(dir.join("viewer.lock"))
        .map_err(|e| BindError::Other(format!("lock file: {e}")))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(BindError::AlreadyRunning),
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(BindError::Other(format!("lock file: {e}")))
        }
    }
    // We hold the lock, so any existing socket file is stale.
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(BindError::Other(format!("removing stale socket: {e}"))),
    }
    let listener = UnixListener::bind(&path)
        .map_err(|e| BindError::Other(format!("binding {}: {e}", path.display())))?;

    std::thread::Builder::new()
        .name("rplot-accept".into())
        .spawn(move || accept_loop(listener, events))
        .map_err(|e| BindError::Other(format!("spawning acceptor: {e}")))?;

    Ok(Server { _lock: lock, path })
}

fn accept_loop(listener: UnixListener, events: async_channel::Sender<Event>) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let conn = NEXT.fetch_add(1, Ordering::Relaxed);
        let events = events.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("rplot-conn-{conn}"))
            .spawn(move || serve(conn, stream, events));
        if let Err(e) = spawned {
            crate::log!("could not spawn connection thread: {e}");
        }
    }
}

fn serve(conn: ConnId, mut stream: UnixStream, events: async_channel::Sender<Event>) {
    // A client that connects and says nothing must not hold a thread forever.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    if let Err(e) = accept_handshake(&mut stream) {
        crate::log!("connection {conn}: {e}");
        return;
    }
    let first: Result<Option<ToViewer>, _> = read_frame(&mut stream);
    let (session_id, label) = match first {
        Ok(Some(ToViewer::Hello {
            session_id,
            pid,
            label,
        })) => {
            crate::log!("connection {conn}: session {session_id:x}, pid {pid}, {label}");
            (session_id, label)
        }
        Ok(_) => {
            crate::log!("connection {conn}: first message was not Hello");
            return;
        }
        Err(e) => {
            crate::log!("connection {conn}: {e}");
            return;
        }
    };
    let _ = stream.set_read_timeout(None);

    let (tx, rx) = mpsc::channel::<ToSession>();
    match stream.try_clone() {
        Ok(mut w) => {
            let spawned = std::thread::Builder::new()
                .name(format!("rplot-write-{conn}"))
                .spawn(move || {
                    while let Ok(msg) = rx.recv() {
                        if write_frame(&mut w, &msg).is_err() {
                            break;
                        }
                    }
                    let _ = w.shutdown(std::net::Shutdown::Write);
                });
            if spawned.is_err() {
                return;
            }
        }
        Err(e) => {
            crate::log!("connection {conn}: {e}");
            return;
        }
    }

    if events
        .send_blocking(Event::Connected {
            conn,
            session_id,
            label,
            tx,
        })
        .is_err()
    {
        return;
    }
    let reason = loop {
        match read_frame::<_, ToViewer>(&mut stream) {
            Ok(Some(msg)) => {
                let closed = matches!(msg, ToViewer::SessionClosed);
                if events.send_blocking(Event::Message { conn, msg }).is_err() {
                    return;
                }
                if closed {
                    break None;
                }
            }
            Ok(None) => break None,
            Err(e) => break Some(e.to_string()),
        }
    };
    let _ = events.send_blocking(Event::Disconnected { conn, reason });
}
