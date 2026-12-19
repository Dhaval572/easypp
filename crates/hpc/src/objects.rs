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

const LARGE: u64 = 1024 * 1024;

pub fn freeze(store: &Path, from: &Path, to: &Path) -> io::Result<(String, bool)> {
    freeze_input(store, from, to, &mut Verified::default())
}

/// Only the running executable needs a magic link. Keep it open across upgrades.
pub fn freeze_worker(store: &Path, to: &Path) -> io::Result<(String, bool)> {
    let exe = Path::new("/proc/self/exe");
    freeze_open(
        store,
        exe,
        to,
        &mut Verified::default(),
        generated::open_regular_with_metadata(exe)?,
    )
}

/// Freeze into a private submission directory that is discarded on error.
/// Hash before copying so existing datasets need no additional data blocks.
pub fn freeze_input(
    store: &Path,
    from: &Path,
    to: &Path,
    verified: &mut Verified,
) -> io::Result<(String, bool)> {
    // An input or ancestor may have changed since directory enumeration.
    freeze_open(
        store,
        from,
        to,
        verified,
        generated::open_generated_with_metadata(from)?,
    )
}

fn freeze_open(
    store: &Path,
    from: &Path,
    to: &Path,
    verified: &mut Verified,
    (mut file, meta): (fs::File, fs::Metadata),
) -> io::Result<(String, bool)> {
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
    let invalid = || io::Error::other(format!("invalid experiment object {}", object.display()));
    if meta.mode() & 0o7777 != mode {
        return Err(invalid());
    }
    if let Some((_, tree)) = verified.cache
        && meta.size() >= LARGE
    {
        // Linking changes ctime. Verify the new, still-private snapshot link
        // so workers can reuse this read if the file stays unchanged.
        let relative = to.strip_prefix(tree).map_err(io::Error::other)?;
        fs::hard_link(&object, to)?;
        let (actual, linked) = verified.digest(to, relative)?;
        if actual != hash
            || (linked.dev(), linked.ino()) != (meta.dev(), meta.ino())
            || linked.mode() != meta.mode()
        {
            return Err(invalid());
        }
    } else {
        if generated::digest_file(stored)? != hash {
            return Err(invalid());
        }
        fs::hard_link(&object, to)?;
    }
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
            let Some((dir, tree)) = self.cache.filter(|_| meta.size() >= LARGE) else {
                return Ok((generated::digest_file(opened)?, meta));
            };
            let stamp = [
                generated::cache_device(file, meta.dev()),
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
                let lock = generated::FileLock::verification(tree, dir)?;
                lock.lock()?;
                guard = Some(lock.into_file());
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
fn resubmission_verifies_the_new_link_and_workers_notice_later_changes() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).unwrap();
    let input = dir.path().join("input");
    fs::write(&input, vec![1; LARGE as usize]).unwrap();
    let first = dir.path().join("first");
    let expected = freeze(&store, &input, &first).unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let link = source.join("data");
    let mut submission = Verified::load(dir.path(), &source);
    assert_eq!(
        freeze_input(&store, &input, &link, &mut submission).unwrap(),
        expected
    );
    submission.save().unwrap();

    let mut worker = Verified::load(dir.path(), &source);
    assert_eq!(
        worker.digest(&link, Path::new("data")).unwrap().0,
        expected.0
    );
    assert!(worker.writer.is_none());
    fs::set_permissions(&first, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&first, vec![2; LARGE as usize]).unwrap();
    fs::set_permissions(&first, fs::Permissions::from_mode(0o400)).unwrap();
    assert_ne!(
        worker.digest(&link, Path::new("data")).unwrap().0,
        expected.0
    );
    drop(worker);
    let mut retry = Verified::load(dir.path(), &source);
    assert!(freeze_input(&store, &input, &source.join("retry"), &mut retry).is_err());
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

#[test]
fn freezing_rejects_replaced_inputs_and_parent_directories() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).unwrap();
    let parent = dir.path().join("inputs");
    let input = parent.join("file");
    let dest = dir.path().join("copy");
    fs::create_dir(&parent).unwrap();
    fs::write(&input, "data").unwrap();
    assert!(input.symlink_metadata().unwrap().is_file());
    let saved = dir.path().join("saved");
    fs::rename(&parent, &saved).unwrap();
    symlink(&saved, &parent).unwrap();
    assert!(freeze_input(&store, &input, &dest, &mut Verified::default()).is_err());
    let alias = dir.path().join("alias");
    symlink(saved.join("file"), &alias).unwrap();
    assert!(freeze(&store, &alias, &dest).is_err());
    assert!(!dest.exists());
    assert_eq!(fs::read_dir(store).unwrap().count(), 0);
}
