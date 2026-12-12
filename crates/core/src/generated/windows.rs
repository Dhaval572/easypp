use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

const REPARSE_POINT: u32 = 0x400;

pub fn is_reparse_point(metadata: &Metadata) -> bool {
    metadata.file_attributes() & REPARSE_POINT != 0
}

pub fn check_directory(path: &Path, create: bool) -> io::Result<()> {
    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => current.push(component),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "expected a path without '..'",
                ));
            }
            Component::Normal(name) => {
                current.push(name);
                let metadata = match fs::symlink_metadata(&current) {
                    Err(error) if create && error.kind() == ErrorKind::NotFound => {
                        match fs::create_dir(&current) {
                            Ok(()) => continue,
                            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                            Err(error) => return Err(error),
                        }
                        fs::symlink_metadata(&current)?
                    }
                    result => result?,
                };
                if !metadata.is_dir() || is_reparse_point(&metadata) {
                    return Err(io::Error::new(
                        ErrorKind::NotADirectory,
                        format!("{} is not a real directory", current.display()),
                    ));
                }
            }
        }
    }
    Ok(())
}

pub fn ensure_directory(path: &Path) -> io::Result<()> {
    check_directory(path, true)
}

pub fn create_directory(path: &Path) -> io::Result<()> {
    ensure_directory(parent(path))?;
    fs::create_dir(path)
}

pub fn remove_file(path: &Path) -> io::Result<()> {
    check_directory(parent(path), false)?;
    fs::remove_file(path)
}

pub fn open_regular(path: &Path) -> io::Result<File> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "expected a regular file",
        ));
    }
    File::open(path)
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub fn publish(path: &Path, content: &str, replace: bool) -> io::Result<()> {
    publish_bytes(path, content.as_bytes(), replace)
}

pub fn publish_bytes(path: &Path, content: &[u8], replace: bool) -> io::Result<()> {
    let parent = parent(path);
    check_directory(parent, false)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(content)?;
    if replace {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}

pub fn open_lockfile(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    check_directory(parent(path), false)?;
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(0x00200000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.is_file() && !is_reparse_point(&metadata) {
        Ok(file)
    } else {
        Err(io::Error::new(
            ErrorKind::InvalidData,
            "expected a regular lock file",
        ))
    }
}

pub fn write_if_changed(path: &Path, content: &str) -> io::Result<()> {
    ensure_directory(parent(path))?;
    if fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && !is_reparse_point(&metadata))
        && fs::read_to_string(path).is_ok_and(|previous| previous == content)
    {
        return Ok(());
    }
    publish(path, content, true)
}
