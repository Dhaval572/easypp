//! Immutable copies shared by a project's input snapshots and launch files.
use easypp_core::generated;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Seek};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub fn directory(history: &Path) -> PathBuf {
    history.join(format!("objects-{}", rustix::process::geteuid().as_raw()))
}

pub fn open(history: &Path) -> io::Result<PathBuf> {
    let path = directory(history);
    if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&path)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::other(format!(
            "expected a private experiment store at {}",
            path.display()
        )));
    }
    Ok(path)
}

// Hash before copying: an existing dataset should need no additional data
// blocks even when a project has almost exhausted its disk quota.
pub fn freeze(store: &Path, from: &Path, to: &Path) -> io::Result<(String, bool)> {
    let mut file = generated::open_regular(from)?;
    let executable = file.metadata()?.mode() & 0o111 != 0;
    let mode = if executable { 0o500 } else { 0o400 };
    let mut digest = Sha256::new();
    io::copy(&mut file, &mut digest)?;
    let hash = format!("{:x}", digest.finalize());
    let object = store.join(format!("{hash}.{mode:o}"));
    if !object.try_exists()? {
        file.rewind()?;
        let mut temp = tempfile::NamedTempFile::new_in(to.parent().unwrap())?;
        io::copy(&mut file, &mut temp)?;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
        if generated::digest(temp.path())? != hash {
            return Err(io::Error::other(format!(
                "{} changed during submission",
                from.display()
            )));
        }
        // Close the writable descriptor before publishing. Another process
        // may immediately execute the file through a new hard link.
        let temp = temp.into_temp_path();
        // Only publish complete objects. Racing submissions use the winner.
        match fs::hard_link(&temp, &object) {
            Ok(()) => {
                fs::hard_link(&object, to)?;
                return Ok((hash, executable));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
    }
    let meta = object.symlink_metadata()?;
    if !meta.is_file() || meta.mode() & 0o7777 != mode || generated::digest(&object)? != hash {
        return Err(io::Error::other(format!(
            "invalid experiment object {}",
            object.display()
        )));
    }
    fs::hard_link(&object, to)?;
    Ok((hash, executable))
}
