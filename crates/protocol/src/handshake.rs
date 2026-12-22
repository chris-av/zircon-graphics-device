use std::fmt;
use std::io::{self, Read, Write};

/// Identifies an rplot connection.
pub const MAGIC: [u8; 4] = *b"RPLT";

/// Bump on any incompatible change to the messages or framing.
pub const PROTOCOL_VERSION: u16 = 2;

const STATUS_OK: u8 = 0;
const STATUS_VERSION_MISMATCH: u8 = 1;

/// The raw bytes each side sends first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preamble {
    pub version: u16,
}

impl Preamble {
    pub fn current() -> Self {
        Preamble {
            version: PROTOCOL_VERSION,
        }
    }

    pub fn to_bytes(self) -> [u8; 6] {
        let v = self.version.to_le_bytes();
        [MAGIC[0], MAGIC[1], MAGIC[2], MAGIC[3], v[0], v[1]]
    }

    pub fn from_bytes(b: [u8; 6]) -> Result<Self, HandshakeError> {
        if b[..4] != MAGIC {
            return Err(HandshakeError::NotRplot);
        }
        Ok(Preamble {
            version: u16::from_le_bytes([b[4], b[5]]),
        })
    }
}

#[derive(Debug)]
pub enum HandshakeError {
    /// The peer is not speaking this protocol at all.
    NotRplot,
    /// Both sides speak it, in different versions.
    VersionMismatch {
        ours: u16,
        theirs: u16,
        we_are_viewer: bool,
    },
    Io(io::Error),
}

impl fmt::Display for HandshakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HandshakeError::NotRplot => {
                write!(
                    f,
                    "the other end of the socket is not an rplot viewer or session"
                )
            }
            HandshakeError::VersionMismatch {
                ours,
                theirs,
                we_are_viewer,
            } => {
                let (viewer, session) = if *we_are_viewer {
                    (ours, theirs)
                } else {
                    (theirs, ours)
                };
                let older = if viewer < session {
                    "rplot-viewer"
                } else {
                    "the rplot R package"
                };
                write!(
                    f,
                    "rplot-viewer speaks protocol version {viewer} but the rplot R package speaks \
                     version {session}. Update {older} so that both come from the same release."
                )
            }
            HandshakeError::Io(e) => write!(f, "handshake failed: {e}"),
        }
    }
}

impl std::error::Error for HandshakeError {}

impl From<io::Error> for HandshakeError {
    fn from(e: io::Error) -> Self {
        HandshakeError::Io(e)
    }
}

fn read_preamble<R: Read>(r: &mut R) -> Result<Preamble, HandshakeError> {
    let mut b = [0u8; 6];
    r.read_exact(&mut b)?;
    Preamble::from_bytes(b)
}

/// R side: send our preamble, read the viewer's preamble and status.
pub fn client_handshake<S: Read + Write>(s: &mut S) -> Result<(), HandshakeError> {
    s.write_all(&Preamble::current().to_bytes())?;
    s.flush()?;
    let theirs = read_preamble(s)?;
    let mut status = [0u8; 1];
    s.read_exact(&mut status)?;
    if status[0] != STATUS_OK || theirs.version != PROTOCOL_VERSION {
        return Err(HandshakeError::VersionMismatch {
            ours: PROTOCOL_VERSION,
            theirs: theirs.version,
            we_are_viewer: false,
        });
    }
    Ok(())
}

/// Viewer side: read the client's preamble, answer with ours and a status.
pub fn accept_handshake<S: Read + Write>(s: &mut S) -> Result<(), HandshakeError> {
    let theirs = read_preamble(s)?;
    let ok = theirs.version == PROTOCOL_VERSION;
    s.write_all(&Preamble::current().to_bytes())?;
    s.write_all(&[if ok {
        STATUS_OK
    } else {
        STATUS_VERSION_MISMATCH
    }])?;
    s.flush()?;
    if ok {
        Ok(())
    } else {
        Err(HandshakeError::VersionMismatch {
            ours: PROTOCOL_VERSION,
            theirs: theirs.version,
            we_are_viewer: true,
        })
    }
}
