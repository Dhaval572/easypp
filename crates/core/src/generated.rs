//! Publish generated project files in one rename so readers see a whole file.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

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
