//! Publish generated project files in one rename so readers see a whole file.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

use sha2::{Digest, Sha256};
use std::io;
use std::path::Path;

/// Check every directory in the path. Only an absent directory is optional.
pub fn directory_exists(path: &Path) -> io::Result<bool> {
    match check_directory(path, false) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn ensure_directory(path: &Path) -> io::Result<()> {
    check_directory(path, true)
}

/// Read build metadata without blocking on a substituted FIFO.
pub fn read_text(path: &Path) -> io::Result<String> {
    #[cfg(target_os = "linux")]
    let file = open_generated(path)?;
    #[cfg(not(target_os = "linux"))]
    let file = open_regular(path)?;
    io::read_to_string(file)
}

pub fn publish(path: &Path, content: &str, replace: bool) -> io::Result<()> {
    publish_bytes(path, content.as_bytes(), replace)
}

/// SHA-256 of a regular file, streamed without loading it into memory.
pub fn digest(path: &Path) -> io::Result<String> {
    digest_file(open_regular(path)?)
}

pub fn digest_file(mut file: std::fs::File) -> io::Result<String> {
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}
