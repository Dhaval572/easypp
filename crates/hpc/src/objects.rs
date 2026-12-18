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
type Digests = BTreeMap<PathBuf, ([u64; 6], String)>;

#[derive(Default)]
pub struct Verified<'a> {
    cache: Option<(&'a Path, &'a Path)>,
    large: Digests,
    writer: Option<fs::File>,
}

impl<'a> Verified<'a> {
    /// Keep the digest cache in `dir`, coordinating writers on the directory
    /// being verified so that task records and logs remain accessible.
    pub fn load(dir: &'a Path, tree: &'a Path) -> Self {
        Self {
            cache: Some((dir, tree)),
            large: Self::read(dir),
            writer: None,
        }
    }

    fn read(dir: &Path) -> Digests {
        generated::open_generated(&dir.join("verified.json"))
            .ok()
            .and_then(|f| serde_json::from_reader(io::BufReader::new(f)).ok())
            .unwrap_or_default()
    }

    pub fn save(self) -> io::Result<()> {
        if let Some((dir, _)) = self.cache
            && self.writer.is_some()
        {
            generated::publish_bytes(
                &dir.join("verified.json"),
                &serde_json::to_vec(&self.large)?,
                true,
            )?;
        }
        Ok(())
    }

    pub fn digest(&mut self, file: &Path, path: &Path) -> io::Result<(String, fs::Metadata)> {
        let mut guard = None;
        loop {
            let (opened, meta) = generated::open_generated_with_metadata(file)?;
            let Some((dir, tree)) = self.cache.filter(|_| meta.size() >= 1024 * 1024) else {
                return Ok((generated::digest_file(opened)?, meta));
            };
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
            // Only misses contend. A peer may have verified the whole tree
            // while we waited, or the file itself may have been replaced.
            if self.writer.is_none() && guard.is_none() {
                let lock = fs::File::from(generated::open_directory(tree, false)?);
                lock.lock()?;
                guard = Some(lock);
                self.large = Self::read(dir);
                continue;
            }
            let hash = generated::digest_file(opened)?;
            self.large.insert(path.to_owned(), (stamp, hash.clone()));
            // Hold the lock through publication only if we actually updated the cache.
            if let Some(lock) = guard {
                self.writer = Some(lock);
            }
            return Ok((hash, meta));
        }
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
fn concurrent_verifiers_share_one_hash_per_large_file() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    fs::write(&input, vec![7; 1024 * 1024]).unwrap();
    let start = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        let workers = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    let mut verified = Verified::load(dir.path(), dir.path());
                    start.wait();
                    let hash = verified.digest(&input, Path::new("input")).unwrap().0;
                    let computed = verified.writer.is_some();
                    verified.save().unwrap();
                    (hash, computed)
                })
            })
            .collect::<Vec<_>>();
        let expected = generated::digest(&input).unwrap();
        let mut count = 0;
        for worker in workers {
            let (hash, computed) = worker.join().unwrap();
            assert_eq!(hash, expected);
            count += usize::from(computed);
        }
        assert_eq!(count, 1);
    });
}

#[test]
fn unchanged_large_files_reuse_verified_hashes_and_replacements_do_not() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let path = Path::new("input");
    fs::write(&input, vec![0; 1024 * 1024]).unwrap();
    let mut verified = Verified::load(dir.path(), dir.path());
    let first = verified.digest(&input, path).unwrap().0;
    verified.save().unwrap();
    let mut verified = Verified::load(dir.path(), dir.path());
    assert_eq!(verified.digest(&input, path).unwrap().0, first);
    assert!(verified.writer.is_none());
    let replacement = dir.path().join("replacement");
    fs::write(&replacement, vec![1; 1024 * 1024]).unwrap();
    fs::rename(replacement, &input).unwrap();
    assert_ne!(verified.digest(&input, path).unwrap().0, first);
    assert!(verified.writer.is_some());
}
