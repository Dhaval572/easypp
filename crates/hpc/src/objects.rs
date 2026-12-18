//! Immutable copies shared by a project's input snapshots and launch files.
use easypp_core::generated;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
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
    let (mut file, meta) = generated::open_regular_with_metadata(from)?;
    let executable = meta.mode() & 0o111 != 0;
    let mode = if executable { 0o500 } else { 0o400 };
    let mut digest = Sha256::new();
    io::copy(&mut file, &mut digest)?;
    let hash = format!("{:x}", digest.finalize());
    let object = store.join(format!("{hash}.{mode:o}"));
    let (stored, meta) = match generated::open_generated_with_metadata(&object) {
        Ok(saved) => saved,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            file.rewind()?;
            let mut temp = tempfile::NamedTempFile::new_in(to.parent().unwrap())?;
            io::copy(&mut file, &mut temp)?;
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(mode))?;
            // Hash through the same descriptor, closing it before another
            // process can execute the published file through a hard link.
            let (mut copy, temp) = temp.into_parts();
            copy.rewind()?;
            if generated::digest_file(copy)? != hash {
                return Err(io::Error::other(format!(
                    "{} changed during submission",
                    from.display()
                )));
            }
            // Only publish complete objects. Racing submissions use the winner.
            match fs::hard_link(&temp, &object) {
                Ok(()) => {
                    fs::hard_link(&object, to)?;
                    return Ok((hash, executable));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    generated::open_generated_with_metadata(&object)?
                }
                Err(e) => return Err(e),
            }
        }
        Err(e) => return Err(e),
    };
    if meta.mode() & 0o7777 != mode || generated::digest_file(stored)? != hash {
        return Err(io::Error::other(format!(
            "invalid experiment object {}",
            object.display()
        )));
    }
    fs::hard_link(&object, to)?;
    Ok((hash, executable))
}

// Avoid rereading a multi-GB dataset on every array task. The first
// verification hashes the bytes. A metadata change (including chmod,
// replacement or restoring an old mtime) invalidates the remembered digest.
#[derive(Default)]
pub struct Verified {
    large: BTreeMap<PathBuf, ([u64; 6], String)>,
    changed: bool,
}

impl Verified {
    pub fn load(dir: &Path) -> Self {
        let large = generated::open_generated(&dir.join("verified.json"))
            .ok()
            .and_then(|f| serde_json::from_reader(io::BufReader::new(f)).ok())
            .unwrap_or_default();
        Self {
            large,
            changed: false,
        }
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        if self.changed {
            generated::publish_bytes(
                &dir.join("verified.json"),
                &serde_json::to_vec(&self.large)?,
                true,
            )?;
        }
        Ok(())
    }

    pub fn digest(&mut self, file: &Path, path: &Path) -> io::Result<(String, fs::Metadata)> {
        let (file, meta) = generated::open_generated_with_metadata(file)?;
        if meta.size() < 1024 * 1024 {
            return Ok((generated::digest_file(file)?, meta));
        }
        let stamp = [
            meta.dev(),
            meta.ino(),
            meta.size(),
            meta.ctime() as u64,
            meta.ctime_nsec() as u64,
            meta.mode() as u64,
        ];
        if let Some((saved, hash)) = self.large.get(path)
            && saved == &stamp
        {
            return Ok((hash.clone(), meta));
        }
        let hash = generated::digest_file(file)?;
        self.large.insert(path.to_owned(), (stamp, hash.clone()));
        self.changed = true;
        Ok((hash, meta))
    }
}

#[test]
fn reuse_checks_the_stored_file_and_rejects_redirected_stores() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).unwrap();
    let input = dir.path().join("input");
    let dest = dir.path().join("dest");
    fs::write(&input, "data").unwrap();
    let (hash, _) = freeze(&store, &input, &dir.path().join("first")).unwrap();
    let alias = dir.path().join("redirect");
    std::os::unix::fs::symlink(&store, &alias).unwrap();
    assert!(freeze(&alias, &input, &dest).is_err());
    let object = store.join(format!("{hash}.400"));
    fs::set_permissions(&object, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(freeze(&store, &input, &dest).is_err());
    fs::write(&object, "edit").unwrap();
    fs::set_permissions(&object, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(freeze(&store, &input, &dest).is_err());
    assert!(!dest.try_exists().unwrap());
}

#[test]
fn unchanged_large_files_reuse_verified_hashes_and_replacements_do_not() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let path = Path::new("input");
    fs::write(&input, vec![0; 1024 * 1024]).unwrap();
    let mut verified = Verified::default();
    let first = verified.digest(&input, path).unwrap().0;
    verified.save(dir.path()).unwrap();
    let mut verified = Verified::load(dir.path());
    assert_eq!(verified.digest(&input, path).unwrap().0, first);
    assert!(!verified.changed);
    let replacement = dir.path().join("replacement");
    fs::write(&replacement, vec![1; 1024 * 1024]).unwrap();
    fs::rename(replacement, &input).unwrap();
    assert_ne!(verified.digest(&input, path).unwrap().0, first);
    assert!(verified.changed);
}
