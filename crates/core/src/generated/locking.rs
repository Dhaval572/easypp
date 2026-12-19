//! Directory flock can be node-local on GPFS and Lustre. Linux OFD locks
//! on regular files cross nodes and survive dup, fork and exec.
use super::{open_directory, open_lockfile, open_lockfile_at};
use std::fs::{File, TryLockError};
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

pub fn is_gpfs(file: &File) -> io::Result<bool> {
    Ok(rustix::fs::fstatfs(file)?.f_type == super::GPFS_MAGIC)
}

pub fn needs_lock_file(dir: &File) -> io::Result<bool> {
    const LUSTRE_MAGIC: rustix::fs::FsWord = 0x0bd00bd0;
    Ok(matches!(
        rustix::fs::fstatfs(dir)?.f_type,
        super::GPFS_MAGIC | LUSTRE_MAGIC
    ))
}

pub enum FileLock {
    Local(File),
    Distributed(File),
}

impl FileLock {
    pub fn directory(path: &Path) -> io::Result<Self> {
        Self::for_directory(open_directory(path, false)?.into())
    }

    pub fn for_directory(dir: File) -> io::Result<Self> {
        if needs_lock_file(&dir)? {
            return Ok(Self::Distributed(open_lockfile_at(
                &dir,
                ".easypp.lock".as_ref(),
            )?));
        }
        Ok(Self::Local(dir))
    }

    // The verified tree can be read-only. Keep its lock with the digest cache.
    pub fn verification(tree: &Path, cache: &Path) -> io::Result<Self> {
        let dir = File::from(open_directory(tree, false)?);
        if needs_lock_file(&dir)? {
            return Ok(Self::Distributed(open_lockfile(
                &cache.join(".easypp-verified.lock"),
            )?));
        }
        Ok(Self::Local(dir))
    }

    pub fn regular(file: File) -> io::Result<Self> {
        Ok(if is_gpfs(&file)? {
            Self::Distributed(file)
        } else {
            Self::Local(file)
        })
    }

    pub fn into_file(self) -> File {
        match self {
            Self::Local(f) | Self::Distributed(f) => f,
        }
    }

    pub fn lock(&self) -> io::Result<()> {
        match self {
            Self::Local(f) => f.lock(),
            Self::Distributed(f) => ofd(f, libc::F_WRLCK, libc::F_OFD_SETLKW),
        }
    }

    pub fn lock_shared(&self) -> io::Result<()> {
        match self {
            Self::Local(f) => f.lock_shared(),
            Self::Distributed(f) => ofd(f, libc::F_RDLCK, libc::F_OFD_SETLKW),
        }
    }

    pub fn try_lock(&self) -> Result<(), TryLockError> {
        match self {
            Self::Local(f) => f.try_lock(),
            Self::Distributed(f) => ofd(f, libc::F_WRLCK, libc::F_OFD_SETLK).map_err(try_error),
        }
    }

    pub fn try_lock_shared(&self) -> Result<(), TryLockError> {
        match self {
            Self::Local(f) => f.try_lock_shared(),
            Self::Distributed(f) => ofd(f, libc::F_RDLCK, libc::F_OFD_SETLK).map_err(try_error),
        }
    }
}

fn try_error(err: io::Error) -> TryLockError {
    match err.raw_os_error() {
        Some(libc::EAGAIN | libc::EACCES) => TryLockError::WouldBlock,
        _ => TryLockError::Error(err),
    }
}

fn ofd(file: &File, kind: libc::c_int, command: libc::c_int) -> io::Result<()> {
    // SAFETY: flock consists of integer fields. Zero means offset 0 from
    // SEEK_SET through EOF and the zero PID required by F_OFD_SETLK.
    let mut range: libc::flock = unsafe { std::mem::zeroed() };
    range.l_type = kind as _;
    loop {
        // SAFETY: both commands take a pointer to a live flock structure.
        if unsafe { libc::fcntl(file.as_raw_fd(), command, &range) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires Linux file locks")]
fn distributed_lock_lives_until_the_last_duplicate_closes() {
    let dir = tempfile::tempdir().unwrap();
    let open = || FileLock::Distributed(open_lockfile(&dir.path().join("lock")).unwrap());
    let first = open();
    first.lock_shared().unwrap();
    let duplicate = first.into_file().try_clone().unwrap();
    let second = open();
    assert!(matches!(second.try_lock(), Err(TryLockError::WouldBlock)));
    second.try_lock_shared().unwrap();
    drop(duplicate);
    second.try_lock().unwrap();
    assert!(matches!(
        open().try_lock_shared(),
        Err(TryLockError::WouldBlock)
    ));
}
