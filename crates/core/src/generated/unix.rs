use rustix::fs::{AtFlags, FileType, Mode, OFlags, mkdirat, open, openat, statat};
use rustix::io::Errno;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Component, Path};

#[cfg(target_os = "linux")]
pub(super) const GPFS_MAGIC: rustix::fs::FsWord = 0x47504653;

/// Persistent build stamps must agree across nodes even when Linux assigns
/// different device numbers to the same GPFS mount. Keep using st_dev for
/// live comparisons such as checking that two files are hard links.
pub fn cache_device(path: &Path, device: u64) -> u64 {
    #[cfg(target_os = "linux")]
    {
        use std::{cell::RefCell, collections::BTreeMap};
        thread_local! {
            static DEVICES: RefCell<BTreeMap<u64, u64>> = const { RefCell::new(BTreeMap::new()) };
        }
        // Query each filesystem once per thread, never once per object.
        DEVICES.with_borrow_mut(|devices| {
            *devices.entry(device).or_insert_with(|| {
                if rustix::fs::statfs(path).is_ok_and(|s| s.f_type == GPFS_MAGIC)
                    && let Ok(fs) = rustix::fs::statvfs(path)
                    && fs.f_fsid != 0
                {
                    return fs.f_fsid;
                }
                device
            })
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        device
    }
}

const DIRECTORY: OFlags = OFlags::DIRECTORY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

pub fn open_directory(path: &Path, create: bool) -> io::Result<OwnedFd> {
    let start = if path.is_absolute() { "/" } else { "." };
    let root = open(start, DIRECTORY | OFlags::RDONLY, Mode::empty())?;
    let relative = path.strip_prefix(start).unwrap_or(path);
    descend(root, relative, create, OFlags::RDONLY).map_err(|e| match e {
        Errno::INVAL if path.components().any(|c| c == Component::ParentDir) => {
            io::Error::new(io::ErrorKind::InvalidInput, "expected a path without '..'")
        }
        _ => e.into(),
    })
}

/// Walk a relative installation path without requiring read access to each directory.
#[cfg(target_os = "linux")]
pub fn open_subdirectory(
    root: &impl std::os::fd::AsFd,
    path: &Path,
    create: bool,
) -> rustix::io::Result<OwnedFd> {
    let dir = openat(root, ".", DIRECTORY | OFlags::PATH, Mode::empty())?;
    descend(dir, path, create, OFlags::PATH)
}

fn descend(
    mut directory: OwnedFd,
    path: &Path,
    create: bool,
    access: OFlags,
) -> rustix::io::Result<OwnedFd> {
    let flags = DIRECTORY | access;
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err(Errno::INVAL);
        };
        directory = match openat(&directory, name, flags, Mode::empty()) {
            Err(Errno::NOENT) if create => {
                match mkdirat(&directory, name, Mode::from_raw_mode(0o777)) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(error) => return Err(error),
                }
                openat(&directory, name, flags, Mode::empty())
            }
            result => result,
        }?;
    }
    Ok(directory)
}

fn open_parent(path: &Path, create: bool) -> io::Result<(OwnedFd, &OsStr)> {
    let directory = open_directory(path.parent().unwrap_or(Path::new(".")), create)?;
    Ok((directory, path.file_name().ok_or(Errno::INVAL)?))
}

pub fn publish_bytes(path: &Path, content: &[u8], replace: bool) -> io::Result<()> {
    let (directory, name) = open_parent(path, false)?;
    publish_at(&directory, name, content, replace)
}

pub fn write_if_changed(path: &Path, content: &str) -> io::Result<()> {
    let (directory, name) = open_parent(path, true)?;
    if let Ok(stat) = statat(&directory, name, AtFlags::SYMLINK_NOFOLLOW)
        && FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && let Ok(fd) = openat(
            &directory,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
    {
        let mut previous = Vec::new();
        if File::from(fd)
            .take(content.len() as u64 + 1)
            .read_to_end(&mut previous)
            .is_ok()
            && previous == content.as_bytes()
        {
            return Ok(());
        }
    }
    publish_at(&directory, name, content.as_bytes(), true)
}

/// Publish under an already opened parent, using a single filename.
pub fn publish_at(
    directory: &impl AsFd,
    destination: &OsStr,
    content: &[u8],
    replace: bool,
) -> io::Result<()> {
    use rustix::fs::{linkat, renameat, unlinkat};
    use std::sync::atomic::{AtomicU64, Ordering};

    if Path::new(destination).file_name() != Some(destination) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a filename",
        ));
    }

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let (temporary, mut file) = loop {
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!(".easypp-{}-{sequence}.tmp", std::process::id());
        match create_new_at(directory, name.as_str(), Mode::from_raw_mode(0o666)) {
            Ok(file) => break (name, file),
            Err(Errno::EXIST) => continue,
            Err(error) => return Err(error.into()),
        }
    };
    let temporary = temporary.as_str();
    let result = file.write_all(content).and_then(|()| {
        if replace {
            renameat(directory, temporary, directory, destination)?;
        } else {
            linkat(
                directory,
                temporary,
                directory,
                destination,
                AtFlags::empty(),
            )?;
        }
        Ok(())
    });
    if !replace || result.is_err() {
        let _ = unlinkat(directory, temporary, AtFlags::empty());
    }
    result
}

pub fn check_directory(path: &Path, create: bool) -> io::Result<()> {
    open_directory(path, create).map(drop)
}

/// Open a new output file after unlinking any old directory entry.
pub fn create_output(path: &Path) -> io::Result<File> {
    let (directory, name) = open_parent(path, false)?;
    match rustix::fs::unlinkat(&directory, name, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => {}
        Err(error) => return Err(error.into()),
    }
    Ok(create_new_at(&directory, name, Mode::from_raw_mode(0o666))?)
}

/// Create a new file under an opened parent. The caller supplies a single filename.
pub fn create_new_at(
    dir: &impl AsFd,
    name: impl rustix::path::Arg,
    mode: Mode,
) -> rustix::io::Result<File> {
    let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC;
    openat(dir, name, flags, mode).map(File::from)
}

pub fn open_lockfile(path: &Path) -> io::Result<File> {
    let (directory, name) = open_parent(path, false)?;
    open_lockfile_at(&directory, name)
}

pub(super) fn open_lockfile_at(directory: &impl AsFd, name: &OsStr) -> io::Result<File> {
    let fd = openat(
        directory,
        name,
        OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o666),
    )?;
    regular_file(fd, "expected a regular lock file").map(|(file, _)| file)
}

pub fn create_directory(path: &Path) -> io::Result<()> {
    let (directory, name) = open_parent(path, true)?;
    mkdirat(&directory, name, Mode::from_raw_mode(0o777))?;
    Ok(())
}

pub fn remove_file(path: &Path) -> io::Result<()> {
    let (directory, name) = open_parent(path, false)?;
    rustix::fs::unlinkat(&directory, name, AtFlags::empty())?;
    Ok(())
}

pub fn open_regular(path: &Path) -> io::Result<File> {
    open_regular_with_metadata(path).map(|(file, _)| file)
}

pub fn open_regular_with_metadata(path: &Path) -> io::Result<(File, std::fs::Metadata)> {
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    regular_file(fd, "expected a regular file")
}

/// Read a generated record without following symlinks in any path component.
/// Keep large history scans to a single open per file on recent Linux kernels.
#[cfg(target_os = "linux")]
pub fn open_generated(path: &Path) -> io::Result<File> {
    open_generated_with_metadata(path).map(|(file, _)| file)
}

/// Return the metadata checked on the opened file so digest caches don't
/// need to look up the path a second time.
#[cfg(target_os = "linux")]
pub fn open_generated_with_metadata(path: &Path) -> io::Result<(File, std::fs::Metadata)> {
    use rustix::fs::{CWD, ResolveFlags, openat2};
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let fd = match openat2(CWD, path, flags, Mode::empty(), ResolveFlags::NO_SYMLINKS) {
        Err(Errno::NOSYS | Errno::PERM) => {
            let (dir, name) = open_parent(path, false)?;
            openat(dir, name, flags, Mode::empty())?
        }
        other => other?,
    };
    regular_file(fd, "expected a regular generated file")
}

fn regular_file(fd: OwnedFd, error: &'static str) -> io::Result<(File, std::fs::Metadata)> {
    let file = File::from(fd);
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, error));
    }
    Ok((file, meta))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn publication_requires_a_single_filename() {
        let dir = tempfile::tempdir().unwrap();
        let parent = File::open(dir.path()).unwrap();
        for name in ["../outside", "nested/file", ".", "/absolute", ""] {
            let err = publish_at(&parent, OsStr::new(name), b"", false).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn writing_generated_content_replaces_only_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original");
        let output = dir.path().join("generated");
        fs::write(&original, "keep").unwrap();
        symlink(&original, &output).unwrap();
        write_if_changed(&output, "generated").unwrap();
        assert_eq!(fs::read_to_string(original).unwrap(), "keep");
        assert_eq!(fs::read_to_string(&output).unwrap(), "generated");
        assert!(fs::symlink_metadata(output).unwrap().is_file());
    }
}
