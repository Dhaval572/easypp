//! Publish generated project files in one rename so readers see a whole file.

#[cfg(target_os = "linux")]
mod locking;
#[cfg(target_os = "linux")]
pub use locking::{FileLock, is_gpfs, needs_lock_file};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

use sha2::{Digest, Sha256};
use std::hash::{DefaultHasher, Hash, Hasher};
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

/// Keep generated trees out of Git without editing a project's ignore rules.
pub fn ensure_ignored_directory(path: &Path) -> io::Result<()> {
    ensure_directory(path)?;
    let ignore = path.join(".gitignore");
    if ignore.symlink_metadata().is_err()
        && let Err(e) = publish(&ignore, "*\n", false)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    Ok(())
}

/// Keep staged programs and firmware outside the build tree so a concurrent
/// clean cannot remove the inputs of a running command.
pub fn runtime_stage(root: &Path) -> Result<tempfile::TempDir, String> {
    let base = root.join(crate::layout::RUNTIME_DIR);
    ensure_ignored_directory(&base)
        .and_then(|()| tempfile::tempdir_in(base))
        .map_err(|error| format!("cannot prepare runtime directory: {error}"))
}

/// Read build metadata without blocking on a substituted FIFO.
pub fn read_text(path: &Path) -> io::Result<String> {
    #[cfg(target_os = "linux")]
    let file = open_generated(path)?;
    #[cfg(not(target_os = "linux"))]
    let file = open_regular(path)?;
    io::read_to_string(file)
}

// Hash the serialized bytes so map iteration order never affects validation.
// This detects accidental damage, not deliberate changes by another writer.
fn checksum(key: impl Hash, json: &str) -> u64 {
    let mut hash = DefaultHasher::new();
    (key, json).hash(&mut hash);
    hash.finish()
}

/// Internal caches use a compact JSON pair of checksum and payload.
pub fn encode_cache(key: impl Hash, value: &impl serde::Serialize) -> serde_json::Result<String> {
    let json = serde_json::to_string(value)?;
    Ok(format!("[{},{json}]", checksum(key, &json)))
}

pub fn decode_cache<T: serde::de::DeserializeOwned>(key: impl Hash, record: &str) -> Option<T> {
    let (saved, json) = record
        .strip_prefix('[')?
        .strip_suffix(']')?
        .split_once(',')?;
    if saved.parse::<u64>().ok()? != checksum(key, json) {
        return None;
    }
    serde_json::from_str(json).ok()
}

pub fn read_cache<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    decode_cache(path, &read_text(path).ok()?)
}

pub fn publish(path: &Path, content: &str, replace: bool) -> io::Result<()> {
    publish_bytes(path, content.as_bytes(), replace)
}

/// SHA-256 of a regular file, streamed without loading it into memory.
pub fn digest(path: &Path) -> io::Result<String> {
    digest_file(open_regular(path)?)
}

pub fn digest_file(mut file: impl io::Read) -> io::Result<String> {
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}
