use std::fmt;
use std::fs::DirBuilder;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Directory under `$XDG_RUNTIME_DIR` holding the socket.
pub const APP_DIR: &str = "rplot";
/// The viewer's socket file name.
pub const SOCKET_NAME: &str = "viewer.sock";

#[derive(Debug)]
pub enum PathError {
    NoRuntimeDir,
    /// The directory exists but another user owns it, or others can access it.
    Insecure(PathBuf, String),
    Io(PathBuf, std::io::Error),
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathError::NoRuntimeDir => write!(
                f,
                "XDG_RUNTIME_DIR is not set, so there is no private place for the viewer socket"
            ),
            PathError::Insecure(p, why) => write!(f, "{} is not private: {why}", p.display()),
            PathError::Io(p, e) => write!(f, "{}: {e}", p.display()),
        }
    }
}

impl std::error::Error for PathError {}

/// `$XDG_RUNTIME_DIR`, which must be set and absolute. There is deliberately
/// no fallback to /tmp.
pub fn runtime_dir() -> Result<PathBuf, PathError> {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) if Path::new(&d).is_absolute() => Ok(PathBuf::from(d)),
        _ => Err(PathError::NoRuntimeDir),
    }
}

/// `$XDG_RUNTIME_DIR/rplot/viewer.sock`.
pub fn socket_path() -> Result<PathBuf, PathError> {
    Ok(runtime_dir()?.join(APP_DIR).join(SOCKET_NAME))
}

/// Creates `dir` with mode 0700 if needed, then checks that it has the same
/// owner as its parent (the runtime dir, owned by the user) and that no one
/// else can access it.
pub fn ensure_private_dir(dir: &Path) -> Result<(), PathError> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(PathError::Io(dir.to_path_buf(), e)),
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|e| PathError::Io(dir.to_path_buf(), e))?;
    if !meta.is_dir() {
        return Err(PathError::Insecure(
            dir.to_path_buf(),
            "not a directory".into(),
        ));
    }
    if let Some(parent) = dir.parent() {
        let pmeta =
            std::fs::metadata(parent).map_err(|e| PathError::Io(parent.to_path_buf(), e))?;
        if pmeta.uid() != meta.uid() {
            return Err(PathError::Insecure(
                dir.to_path_buf(),
                format!("owned by uid {}, expected {}", meta.uid(), pmeta.uid()),
            ));
        }
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(PathError::Insecure(
            dir.to_path_buf(),
            format!(
                "mode {:o} lets other users in",
                meta.permissions().mode() & 0o777
            ),
        ));
    }
    Ok(())
}
