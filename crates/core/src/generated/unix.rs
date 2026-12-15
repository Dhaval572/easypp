use rustix::fs::{AtFlags, FileType, Mode, OFlags, mkdirat, open, openat, statat};
use rustix::io::Errno;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Component, Path};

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

pub fn publish(path: &Path, content: &str, replace: bool) -> io::Result<()> {
    publish_bytes(path, content.as_bytes(), replace)
}

pub fn publish_bytes(path: &Path, content: &[u8], replace: bool) -> io::Result<()> {
    let directory = open_directory(path.parent().unwrap_or(Path::new(".")), false)?;
    publish_at(&directory, path, content, replace)
}

pub fn write_if_changed(path: &Path, content: &str) -> io::Result<()> {
    let directory = open_directory(path.parent().unwrap_or(Path::new(".")), true)?;
    let name = path.file_name().ok_or(Errno::INVAL)?;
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
    publish_at(&directory, path, content.as_bytes(), true)
}

fn publish_at(directory: &OwnedFd, path: &Path, content: &[u8], replace: bool) -> io::Result<()> {
    use rustix::fs::{linkat, renameat, unlinkat};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let destination = path.file_name().ok_or(Errno::INVAL)?;
    let (temporary, mut file) = loop {
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!(".easypp-{}-{sequence}.tmp", std::process::id());
        match openat(
            directory,
            name.as_str(),
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o666),
        ) {
            Ok(fd) => break (name, File::from(fd)),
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

pub fn ensure_directory(path: &Path) -> io::Result<()> {
    check_directory(path, true)
}

pub fn check_directory(path: &Path, create: bool) -> io::Result<()> {
    open_directory(path, create).map(drop)
}

/// Open a new output file after unlinking any old directory entry.
pub fn create_output(path: &Path) -> io::Result<File> {
    let directory = open_directory(path.parent().unwrap_or(Path::new(".")), false)?;
    let name = path.file_name().ok_or(Errno::INVAL)?;
    match rustix::fs::unlinkat(&directory, name, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => {}
        Err(error) => return Err(error.into()),
    }
    let file = openat(
        &directory,
        name,
        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o666),
    )?;
    Ok(file.into())
}

pub fn open_lockfile(path: &Path) -> io::Result<File> {
    let directory = open_directory(path.parent().unwrap_or(Path::new(".")), false)?;
    let name = path.file_name().ok_or(Errno::INVAL)?;
    let file = File::from(openat(
        &directory,
        name,
        OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o666),
    )?);
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular lock file",
        ))
    }
}

pub fn create_directory(path: &Path) -> io::Result<()> {
    let directory = open_directory(path.parent().unwrap_or(Path::new(".")), true)?;
    mkdirat(
        &directory,
        path.file_name().ok_or(Errno::INVAL)?,
        Mode::from_raw_mode(0o777),
    )?;
    Ok(())
}

pub fn remove_file(path: &Path) -> io::Result<()> {
    let directory = open_directory(path.parent().unwrap_or(Path::new(".")), false)?;
    rustix::fs::unlinkat(
        &directory,
        path.file_name().ok_or(Errno::INVAL)?,
        AtFlags::empty(),
    )?;
    Ok(())
}

pub fn open_regular(path: &Path) -> io::Result<File> {
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let file = File::from(fd);
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular file",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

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
