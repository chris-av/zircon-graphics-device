//! Wire protocol between the `rplot` R package (one client per R session) and
//! the `rplot-viewer` process.
//!
//! Connection layout, over a Unix domain socket:
//!
//! 1. Handshake: each side writes a [`Preamble`] (`MAGIC` and its protocol
//!    version, raw bytes, no serde). The viewer answers the client's preamble
//!    with its own plus a status byte. A version mismatch is reported to both
//!    sides in plain words, without decoding any message.
//! 2. Frames: a `u32` little-endian length, then that many bytes of a
//!    `postcard`-encoded message. Frames above [`MAX_FRAME`] are rejected.
//!
//! The R side sends [`ToViewer`] messages and the viewer sends [`ToSession`]
//! messages. No function here panics on malformed input.

mod frame;
mod handshake;
mod messages;
mod paths;

pub use frame::{decode, encode, read_frame, write_frame, FrameError, MAX_FRAME};
pub use handshake::{
    accept_handshake, client_handshake, HandshakeError, Preamble, MAGIC, PROTOCOL_VERSION,
};
pub use messages::{ExportFormat, PlotId, Size, ToSession, ToViewer};
pub use paths::{ensure_private_dir, runtime_dir, socket_path, PathError, APP_DIR, SOCKET_NAME};
