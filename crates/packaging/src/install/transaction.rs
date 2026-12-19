//! Preflight and recoverable publication of one installation prefix.
use super::LAUNCHER;
use easypp_core::generated::{
    FileLock, create_new_at, is_gpfs, needs_lock_file, open_subdirectory,
};
use rustix::fs::{
    AtFlags, FileType, Mode, OFlags, RenameFlags, Stat, chownat, fchown, fstat, linkat, mkdirat,
    open, openat, readlinkat, renameat, renameat_with, statat, symlinkat, unlinkat,
};
use rustix::io::Errno;
use rustix::process::{Gid, Uid, geteuid};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, FileTimes, TryLockError};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

mod manifest;
use manifest::{Installed, Manifest, Signature};

const JOURNAL: &str = ".easypp-install-transaction";
const DIR: OFlags = OFlags::DIRECTORY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const READ_FILE: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);
const PRIVATE_FILE: Mode = Mode::from_raw_mode(0o600);

#[derive(Clone, Copy)]
pub(super) enum Payload<'a> {
    File(&'a Path),
    Text(&'a str),
    Launcher,
    Manifest,
    Remove(Signature),
}

pub(super) fn recover_pending(project_lock: Option<&File>, prefix: &Path) -> io::Result<()> {
    match fs::symlink_metadata(prefix.join(JOURNAL)) {
        Ok(_) => recover(&lock_prefix(project_lock, prefix, &|| false)?.root),
        Err(e) if e.kind() == io::ErrorKind::NotFound || permission_blocked(&e) => Ok(()),
        Err(e) => Err(e),
    }
}

fn lock_prefix(
    project_lock: Option<&File>,
    prefix: &Path,
    cancelled: &impl Fn() -> bool,
) -> io::Result<LockedPrefix> {
    lock_directory(
        project_lock,
        open(prefix, DIR | OFlags::RDONLY, Mode::empty())?,
        cancelled,
    )
}

fn lock_directory(
    project_lock: Option<&File>,
    fd: OwnedFd,
    cancelled: &impl Fn() -> bool,
) -> io::Result<LockedPrefix> {
    let root = File::from(fd);
    if needs_lock_file(&root)? {
        return lock_distributed(root, cancelled);
    }
    // A second flock on our own project directory would wait forever.
    if let Some(project) = project_lock {
        let held = fstat(project)?;
        let prefix = fstat(&root)?;
        if (held.st_dev, held.st_ino) == (prefix.st_dev, prefix.st_ino) {
            return Ok(LockedPrefix {
                root: project.try_clone()?,
                sidecar: None,
            });
        }
    }
    let lock = FileLock::Local(root);
    wait_for_lock(&lock, cancelled)?;
    Ok(LockedPrefix {
        root: lock.into_file(),
        sidecar: None,
    })
}

// A staging prefix must contain only package files after installation.
// Keep the directory descriptor for all relative operations and the lock
// descriptor until we have removed our temporary lock name.
const PREFIX_LOCK: &str = ".easypp-install.lock";
const LOCK_MARKER: &[u8] = b"easypp installation lock v1\n";

struct LockedPrefix {
    root: File,
    sidecar: Option<File>,
}

impl Drop for LockedPrefix {
    fn drop(&mut self) {
        // A killed installer can leave its lock inside DESTDIR. Recognize it
        // on the next run without claiming unrelated files at the same path.
        let mut bytes = [0; LOCK_MARKER.len() + 1];
        if let Some(file) = &self.sidecar
            && let Ok(n) = file.read_at(&mut bytes, 0)
            && &bytes[..n] == LOCK_MARKER
            && matches!(still_named(&self.root, file), Ok(true))
        {
            let _ = unlinkat(&self.root, PREFIX_LOCK, AtFlags::empty());
        }
    }
}

fn still_named(root: &File, file: &File) -> io::Result<bool> {
    let held = fstat(file)?;
    Ok(file_stat(root, OsStr::new(PREFIX_LOCK))?
        .is_some_and(|s| (s.st_dev, s.st_ino) == (held.st_dev, held.st_ino)))
}

fn lock_distributed(root: File, cancelled: &impl Fn() -> bool) -> io::Result<LockedPrefix> {
    let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    loop {
        check_cancelled(cancelled)?;
        let create = flags | OFlags::CREATE | OFlags::EXCL;
        let (fd, created) = match openat(&root, PREFIX_LOCK, create, PRIVATE_FILE) {
            Ok(fd) => (fd, true),
            Err(Errno::EXIST) => {
                let Some(fd) = optional(openat(&root, PREFIX_LOCK, flags, Mode::empty()))? else {
                    continue;
                };
                if FileType::from_raw_mode(fstat(&fd)?.st_mode) != FileType::RegularFile {
                    return Err(io::Error::other("expected a regular installation lock"));
                }
                (fd, false)
            }
            Err(error) => return Err(error.into()),
        };
        let lock = FileLock::Distributed(fd.into());
        wait_for_lock(&lock, cancelled)?;
        let mut file = lock.into_file();
        // The previous writer may have unlinked its file while we waited.
        if still_named(&root, &file)? {
            if created {
                file.write_all(LOCK_MARKER)?;
            }
            return Ok(LockedPrefix {
                root,
                sidecar: Some(file),
            });
        }
    }
}

fn wait_for_lock(lock: &FileLock, cancelled: &impl Fn() -> bool) -> io::Result<()> {
    // The signal handler sets a flag. A blocking lock could outlive cancellation.
    let mut waiting = false;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::Error(e)) => return Err(e),
            Err(TryLockError::WouldBlock) => {
                check_cancelled(cancelled)?;
                if !waiting {
                    easypp_core::ui::status(
                        "Waiting",
                        "for another operation in this installation prefix",
                    );
                    waiting = true;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}

fn lock_staged(
    project_lock: Option<&File>,
    root: &Path,
    prefix: &Path,
    create: bool,
    cancelled: &impl Fn() -> bool,
) -> io::Result<LockedPrefix> {
    if create {
        fs::create_dir_all(root)?;
    }
    let staging = open(root, DIR | OFlags::PATH, Mode::empty())?;
    let directory = open_subdirectory(&staging, prefix, create)?;
    lock_directory(
        project_lock,
        openat(&directory, ".", DIR | OFlags::RDONLY, Mode::empty())?,
        cancelled,
    )
}

pub(super) fn recover_staged(
    project_lock: Option<&File>,
    root: &Path,
    prefix: &Path,
) -> io::Result<()> {
    match lock_staged(project_lock, root, prefix, false, &|| false) {
        Ok(prefix) => recover(&prefix.root),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub(super) enum Installation<'a> {
    Managed(&'a Path),
    Staged(&'a Path),
}

pub(super) fn install_into<'a>(
    project_lock: Option<&File>,
    prefix: &Path,
    installation: Installation<'_>,
    files: impl IntoIterator<Item = (&'a Path, Payload<'a>)>,
    owner: u32,
    overwrite: bool,
    cancelled: &impl Fn() -> bool,
) -> io::Result<PathBuf> {
    let (path, project, lock) = match installation {
        Installation::Managed(project) => {
            let lock = fs::create_dir_all(prefix)
                .and_then(|_| lock_prefix(project_lock, prefix, cancelled));
            (prefix.to_owned(), Some(project), lock)
        }
        Installation::Staged(root) => (
            root.join(prefix),
            None,
            lock_staged(project_lock, root, prefix, true, cancelled),
        ),
    };
    lock.and_then(|locked| {
        let root = &locked.root;
        recover(root)
            .map_err(|e| io::Error::other(format!("cannot recover prior installation: {e}")))?;
        check_cancelled(cancelled)?;

        let mut planned = preflight(root, files, owner, overwrite)?;
        if planned.is_empty() {
            return Ok(());
        }

        let registry = project
            .map(|project| prepare_manifest(root, &mut planned, project, owner, overwrite))
            .transpose()?;
        // Data and libraries must be visible before the executables that use them.
        planned.sort_by_key(|(record, payload)| match payload {
            Payload::Remove(_) => 3,
            Payload::Launcher => 2,
            _ => usize::from(record.path.starts_with(b"bin/")),
        });
        transact(root, &path, planned, registry, owner, cancelled)
    })
    .map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("cannot install in {}: {e}", path.display()),
        )
    })?;
    Ok(path)
}

fn prepare_manifest<'a>(
    root: &File,
    planned: &mut Vec<(Record, Payload<'_>)>,
    project: &'a Path,
    owner: u32,
    overwrite: bool,
) -> io::Result<(&'a [u8], Manifest)> {
    let project = project.as_os_str().as_bytes();
    let mut registry = Manifest::read(root, owner)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the installation manifest belongs to another user",
        )
    })?;
    // Drop superseded entries once, before appending the staged signatures.
    let replaced: BTreeSet<_> = planned
        .iter()
        .filter(|(_, payload)| matches!(payload, Payload::File(_) | Payload::Text(_)))
        .map(|(record, _)| &record.path)
        .collect();
    registry.files.retain(|file| !replaced.contains(&file.path));
    if overwrite {
        plan_removals(root, &mut registry, project, planned, owner)?;
    }
    Ok((project, registry))
}

#[derive(Default)]
pub(super) struct RemovalCount {
    pub removed: usize,
    pub preserved: usize,
}

pub(super) fn uninstall_from(
    project_lock: Option<&File>,
    prefix: &Path,
    project: &Path,
    owner: u32,
    cancelled: &impl Fn() -> bool,
) -> io::Result<Option<RemovalCount>> {
    let locked = match lock_prefix(project_lock, prefix, cancelled) {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let root = &locked.root;
    recover(root)?;
    check_cancelled(cancelled)?;
    let Some(mut registry) = Manifest::read(root, owner)? else {
        return Ok(None);
    };
    let project = project.as_os_str().as_bytes();
    let mut planned = Vec::new();
    let Some(count) = plan_removals(root, &mut registry, project, &mut planned, owner)? else {
        return Ok(None);
    };
    transact(
        root,
        prefix,
        planned,
        Some((project, registry)),
        owner,
        cancelled,
    )?;
    Ok(Some(count))
}

fn plan_removals(
    root: &File,
    registry: &mut Manifest,
    project: &[u8],
    planned: &mut Vec<(Record, Payload<'_>)>,
    owner: u32,
) -> io::Result<Option<RemovalCount>> {
    let mut removals = None;
    for file in std::mem::take(&mut registry.files) {
        if file.project != project {
            registry.files.push(file);
            continue;
        }
        let count = removals.get_or_insert_with(RemovalCount::default);
        let mut record = Record {
            path: file.path,
            original: None,
        };
        let path = record.path()?;
        if path == Path::new(manifest::NAME) || path == Path::new("launch.sh") {
            return Err(io::Error::other(
                "reserved destination in installation manifest",
            ));
        }
        let dir = match destination_dir(root, path, false) {
            Ok(dir) => dir,
            Err(Errno::NOENT) => continue,
            Err(Errno::LOOP | Errno::NOTDIR) => {
                count.preserved += 1;
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        let name = path.file_name().unwrap();
        let Some(stat) = file_stat(&dir, name)? else {
            continue;
        };
        if fstat(&dir)?.st_uid != owner || !file.signature.matches(&dir, name, stat)? {
            count.preserved += 1;
            continue;
        }
        record.original = Some(stat.into());
        planned.push((record, Payload::Remove(file.signature)));
        count.removed += 1;
    }
    Ok(removals)
}

fn transact(
    root: &File,
    prefix: &Path,
    mut planned: Vec<(Record, Payload<'_>)>,
    registry: Option<(&[u8], Manifest)>,
    owner: u32,
    cancelled: &impl Fn() -> bool,
) -> io::Result<()> {
    // Publish the manifest last, after all file signatures and removals are final.
    if let Some((_, manifest)) = &registry {
        let record = Record {
            path: manifest::NAME.as_bytes().to_vec(),
            original: manifest.original,
        };
        planned.push((record, Payload::Manifest));
    }
    let records: Vec<_> = planned.iter().map(|(record, _)| record).collect();
    mkdirat(root, JOURNAL, Mode::from_raw_mode(0o700))?;
    let result = (|| {
        let journal = open_journal(root)?
            .ok_or_else(|| io::Error::other("installation journal disappeared"))?;
        let id = fstat(&journal)?.st_ino;
        check_staging_names(root, id, &records)?;
        if is_gpfs(root)? {
            save(&journal, "mount", &Mount::read(root)?)?;
        }
        save(&journal, "plan", &records)?;
        publish(root, &journal, id, &planned, registry, owner, cancelled)
    })();
    // The same recovery path handles errors, signals, and an interrupted prior run.
    if let Err(e) = recover(root) {
        let cause = result.err().map_or_else(
            || "installation committed".to_owned(),
            |cause| cause.to_string(),
        );
        return Err(io::Error::other(format!(
            "{cause}; cannot finish transaction cleanup in {}: {e}",
            prefix.display()
        )));
    }
    result
}

// GPFS can assign different Linux device numbers to the same filesystem
// on different nodes. Translate only identities from the prefix's own mount.
#[derive(Deserialize, Serialize)]
struct Mount {
    device: u64,
    fsid: u64,
}

impl Mount {
    fn read(root: &File) -> io::Result<Self> {
        Ok(Self {
            device: fstat(root)?.st_dev,
            fsid: rustix::fs::fstatvfs(root)?.f_fsid,
        })
    }

    fn recovery_devices(self, root: &File) -> io::Result<(u64, u64)> {
        let current = Self::read(root)?;
        if self.fsid != current.fsid || (self.fsid == 0 && self.device != current.device) {
            return Err(io::Error::other("installation journal filesystem mismatch"));
        }
        Ok((self.device, current.device))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Identity {
    device: u64,
    inode: u64,
    #[serde(default)]
    version: Option<FileVersion>,
    // Rename changes ctime. Only check it before publication.
    #[serde(skip)]
    changed: (i64, u32),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct FileVersion {
    size: i64,
    modified: (i64, u32),
    mode: u32,
    uid: u32,
    gid: u32,
}

impl Identity {
    fn matches_published(self, current: Self, devices: Option<(u64, u64)>) -> bool {
        // Older journals recorded only device and inode.
        let same_mount = match devices {
            Some((saved, local)) if self.device == saved || current.device == local => {
                self.device == saved && current.device == local
            }
            _ => self.device == current.device,
        };
        same_mount
            && self.inode == current.inode
            && (self.version.is_none() || self.version == current.version)
    }
}

impl From<Stat> for Identity {
    fn from(stat: Stat) -> Self {
        Self {
            device: stat.st_dev,
            inode: stat.st_ino,
            version: Some(FileVersion {
                size: stat.st_size,
                modified: (stat.st_mtime, stat.st_mtime_nsec as u32),
                mode: stat.st_mode,
                uid: stat.st_uid,
                gid: stat.st_gid,
            }),
            changed: (stat.st_ctime, stat.st_ctime_nsec as u32),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Record {
    path: Vec<u8>,
    original: Option<Identity>,
}

impl Record {
    fn path(&self) -> io::Result<&Path> {
        let path = Path::new(OsStr::from_bytes(&self.path));
        let mut parts = path.components();
        let allowed = match (parts.next(), parts.next()) {
            (Some(Component::Normal(first)), Some(Component::Normal(_))) => {
                matches!(first.as_bytes(), b"bin" | b"lib" | b"include" | b"share")
                    && parts.all(|part| matches!(part, Component::Normal(_)))
            }
            (Some(Component::Normal(file)), None) => file == "launch.sh" || file == manifest::NAME,
            _ => false,
        };
        if !allowed || self.path.contains(&0) {
            return Err(io::Error::other(
                "invalid installation destination in journal",
            ));
        }
        Ok(path)
    }

    fn destination(
        &self,
        root: &File,
        owner: u32,
        create: bool,
    ) -> io::Result<(&Path, OwnedFd, &OsStr)> {
        let path = self.path()?;
        let dir = destination_dir(root, path, create)?;
        let name = path.file_name().unwrap();
        let current = file_stat(&dir, name)?.map(Identity::from);
        if current != self.original {
            return Err(io::Error::other(format!(
                "{} changed during installation",
                path.display()
            )));
        }
        if current.is_some() {
            authorize_replacement(&dir, path, owner, true)?;
        }
        Ok((path, dir, name))
    }
}

pub(super) fn permission_blocked(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
    )
}

fn preflight<'a>(
    root: &File,
    files: impl IntoIterator<Item = (&'a Path, Payload<'a>)>,
    owner: u32,
    overwrite: bool,
) -> io::Result<Vec<(Record, Payload<'a>)>> {
    let mut planned = Vec::new();
    let mut blocked = None;
    for (path, payload) in files {
        let mut record = Record {
            path: path.as_os_str().as_bytes().to_vec(),
            original: None,
        };
        match inspect_destination(root, &mut record, payload, owner, overwrite) {
            Ok(true) => planned.push((record, payload)),
            Ok(false) => {}
            // Look for protected collisions in the other directories before
            // deciding whether a permission error can trigger prefix fallback.
            Err(e) if permission_blocked(&e) => {
                blocked.get_or_insert(e);
            }
            Err(e) => return Err(e),
        }
    }
    blocked.map_or(Ok(planned), Err)
}

fn inspect_destination(
    root: &File,
    record: &mut Record,
    payload: Payload<'_>,
    owner: u32,
    overwrite: bool,
) -> io::Result<bool> {
    let path = record.path()?;
    let Some(dir) = optional(destination_dir(root, path, false))? else {
        return Ok(true);
    };
    let name = path.file_name().unwrap();
    let Some(stat) = file_stat(&dir, name)? else {
        return Ok(true);
    };
    let kind = FileType::from_raw_mode(stat.st_mode);
    if kind == FileType::RegularFile
        && matches!(payload, Payload::Launcher)
        && launcher_matches(&dir, name, &stat)?
    {
        return Ok(false);
    }
    authorize_replacement(&dir, path, owner, overwrite)?;
    if !matches!(kind, FileType::RegularFile | FileType::Symlink) {
        return Err(conflict(
            path,
            "the existing entry is not a file or symbolic link",
        ));
    }
    record.original = Some(stat.into());
    Ok(true)
}

fn launcher_matches(dir: &OwnedFd, name: &OsStr, stat: &Stat) -> io::Result<bool> {
    if stat.st_size as usize != LAUNCHER.len() || stat.st_mode & 0o111 == 0 {
        return Ok(false);
    }
    let mut contents = Vec::new();
    File::from(openat(dir, name, READ_FILE, Mode::empty())?)
        .take(LAUNCHER.len() as u64 + 1)
        .read_to_end(&mut contents)?;
    Ok(contents == LAUNCHER.as_bytes())
}

fn authorize_replacement(
    dir: &OwnedFd,
    path: &Path,
    owner: u32,
    overwrite: bool,
) -> io::Result<()> {
    if fstat(dir)?.st_uid != owner {
        return Err(conflict(
            path,
            "the destination directory is not owned by the invoking user",
        ));
    }
    if !overwrite {
        return Err(conflict(path, "pass --override to replace it"));
    }
    Ok(())
}

fn conflict(path: &Path, reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("{} already exists; {reason}", path.display()),
    )
}

fn publish(
    root: &File,
    journal: &OwnedFd,
    id: u64,
    planned: &[(Record, Payload<'_>)],
    mut registry: Option<(&[u8], Manifest)>,
    owner: u32,
    cancelled: &impl Fn() -> bool,
) -> io::Result<()> {
    let mut staged = Vec::with_capacity(planned.len());
    for (index, (record, payload)) in planned.iter().enumerate() {
        check_cancelled(cancelled)?;
        let (path, dir, name) = record.destination(root, owner, true)?;
        let (new, backup) = staging_names(id, index);
        if matches!(payload, Payload::Remove(_)) {
            staged.push(None);
            continue;
        }
        if let Some(original) = record.original {
            copy_backup(&dir, name, &backup, original, cancelled)?;
        }
        let mut file = create_new_at(&dir, &new, PRIVATE_FILE)?;
        match payload {
            Payload::File(src) => {
                let mut input = File::from(open(*src, READ_FILE, Mode::empty()).map_err(|e| {
                    io::Error::other(format!("cannot read {}: {e}", src.display()))
                })?);
                if FileType::from_raw_mode(fstat(&input)?.st_mode) != FileType::RegularFile {
                    return Err(io::Error::other(format!(
                        "{} is not a regular file",
                        src.display()
                    )));
                }
                copy_file(&mut input, &mut file, cancelled)?;
            }
            Payload::Text(content) => file.write_all(content.as_bytes())?,
            Payload::Launcher => file.write_all(LAUNCHER.as_bytes())?,
            Payload::Manifest => {
                let (_, manifest) = registry.as_ref().expect("manifest payload has a registry");
                serde_json::to_writer(&mut file, manifest)?;
            }
            Payload::Remove(_) => unreachable!(),
        }
        let mode = if path.starts_with("bin") || matches!(payload, Payload::Launcher) {
            0o755
        } else if matches!(payload, Payload::Manifest) {
            0o600
        } else {
            0o644
        };
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        let stat = fstat(&file)?;
        if let (Payload::File(_) | Payload::Text(_), Some((project, manifest))) =
            (payload, &mut registry)
        {
            let signature = Signature::read(&dir, &new, stat)?.ok_or_else(|| {
                io::Error::other("staged file changed while recording its contents")
            })?;
            manifest.files.push(Installed {
                project: project.to_vec(),
                path: record.path.clone(),
                signature,
            });
        }
        staged.push(Some(stat.into()));
    }
    save(journal, "ready", &staged)?;

    for (index, ((record, payload), identity)) in planned.iter().zip(staged).enumerate() {
        check_cancelled(cancelled)?;
        let (path, dir, name) = record.destination(root, owner, false)?;
        let (new, backup) = staging_names(id, index);
        if let Payload::Remove(signature) = payload {
            let current = file_stat(&dir, name)?.ok_or_else(|| {
                io::Error::other(format!("{} disappeared before removal", path.display()))
            })?;
            if Some(Identity::from(current)) != record.original
                || !signature.matches(&dir, name, current)?
            {
                return Err(io::Error::other(format!(
                    "{} changed before removal",
                    path.display()
                )));
            }
            move_new(&dir, name, &backup)?;
            continue;
        }
        if file_stat(&dir, &new)?.map(Identity::from) != identity {
            return Err(io::Error::other(format!(
                "staged copy of {} changed before publication",
                path.display()
            )));
        }
        if record.original.is_some() {
            renameat(&dir, &new, &dir, name)?;
        } else {
            move_new(&dir, &new, name)?;
        }
    }
    check_cancelled(cancelled)?;
    // This rename is the commit point. Recovery only discards backups afterward.
    renameat(journal, "ready", journal, "committed")?;
    Ok(())
}

// GPFS can reject RENAME_NOREPLACE. Both names are in the same directory,
// so linkat can publish the complete file without clobbering a competing entry.
fn move_new(dir: &OwnedFd, from: &OsStr, to: &OsStr) -> rustix::io::Result<()> {
    match renameat_with(dir, from, dir, to, RenameFlags::NOREPLACE) {
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {
            linkat(dir, from, dir, to, AtFlags::empty())?;
            unlinkat(dir, from, AtFlags::empty())
        }
        result => result,
    }
}

fn copy_backup(
    dir: &OwnedFd,
    name: &OsStr,
    backup: &OsStr,
    original: Identity,
    cancelled: &impl Fn() -> bool,
) -> io::Result<()> {
    let changed = || io::Error::other(format!("{name:?} changed before it could be backed up"));
    let previous = file_stat(dir, name)?.ok_or_else(changed)?;
    if Identity::from(previous) != original {
        return Err(changed());
    }
    if FileType::from_raw_mode(previous.st_mode) == FileType::Symlink {
        let link = readlinkat(dir, name, Vec::new())?;
        if file_stat(dir, name)?.map(Identity::from) != Some(original) {
            return Err(changed());
        }
        symlinkat(&link, dir, backup)?;
        let stored = file_stat(dir, backup)?.ok_or_else(changed)?;
        if stored.st_uid != previous.st_uid || stored.st_gid != previous.st_gid {
            chownat(
                dir,
                backup,
                Some(Uid::from_raw(previous.st_uid)),
                Some(Gid::from_raw(previous.st_gid)),
                AtFlags::SYMLINK_NOFOLLOW,
            )?;
        }
        return Ok(());
    }
    let mut source = File::from(openat(dir, name, READ_FILE, Mode::empty())?);
    let stat = fstat(&source)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || Identity::from(stat) != original
    {
        return Err(changed());
    }
    let metadata = source.metadata()?;
    let mut target = create_new_at(dir, backup, PRIVATE_FILE)?;
    copy_file(&mut source, &mut target, cancelled)?;
    let stored = fstat(&target)?;
    if stored.st_uid != stat.st_uid || stored.st_gid != stat.st_gid {
        fchown(
            &target,
            Some(Uid::from_raw(stat.st_uid)),
            Some(Gid::from_raw(stat.st_gid)),
        )?;
    }
    target.set_permissions(metadata.permissions())?;
    target.set_times(
        FileTimes::new()
            .set_accessed(metadata.accessed()?)
            .set_modified(metadata.modified()?),
    )?;
    Ok(())
}

fn copy_file(
    source: &mut File,
    target: &mut File,
    cancelled: &impl Fn() -> bool,
) -> io::Result<()> {
    loop {
        check_cancelled(cancelled)?;
        if io::copy(&mut Read::by_ref(source).take(1024 * 1024), target)? == 0 {
            return Ok(());
        }
    }
}

fn recover(root: &File) -> io::Result<()> {
    let Some(journal) = open_journal(root)? else {
        return Ok(());
    };
    let id = fstat(&journal)?.st_ino;
    if let Some(records) = load::<Vec<Record>>(&journal, "plan")? {
        let ready = load::<Vec<Option<Identity>>>(&journal, "ready")?;
        let devices = load::<Mount>(&journal, "mount")?
            .map(|mount| mount.recovery_devices(root))
            .transpose()?;
        if ready
            .as_ref()
            .is_some_and(|staged| staged.len() != records.len())
        {
            return Err(io::Error::other("invalid installation journal"));
        }
        for (index, record) in records.iter().enumerate().rev() {
            let path = record.path()?;
            let dir = match destination_dir(root, path, false) {
                Ok(dir) => dir,
                Err(Errno::NOENT) if ready.is_none() => continue,
                Err(e) => return Err(e.into()),
            };
            let (new, backup) = staging_names(id, index);
            if let Some(ready) = &ready {
                let name = path.file_name().unwrap();
                let current = file_stat(&dir, name)?.map(Identity::from);
                let matches = |saved: Identity| {
                    current.is_some_and(|now| saved.matches_published(now, devices))
                };
                if ready[index].is_none() {
                    if let Some(saved) = file_stat(&dir, &backup)? {
                        // An interrupted link/unlink can leave both names for the
                        // same file, either during removal or during rollback.
                        if current.is_none() {
                            move_new(&dir, &backup, name)?;
                        } else if current != Some(Identity::from(saved)) {
                            return Err(io::Error::other(format!(
                                "{} reappeared during removal; its backup remains at {}",
                                path.display(),
                                path.with_file_name(&backup).display()
                            )));
                        }
                    }
                } else if ready[index].is_some_and(matches) {
                    if record.original.is_some() {
                        renameat(&dir, &backup, &dir, name)?;
                    } else {
                        unlinkat(&dir, name, AtFlags::empty())?;
                    }
                } else if record.original.is_some_and(|original| !matches(original))
                    && file_stat(&dir, &backup)?.is_some()
                    && file_stat(&dir, &new)?.is_none()
                {
                    return Err(io::Error::other(format!(
                        "{} changed after publication; its backup remains at {}",
                        path.display(),
                        path.with_file_name(&backup).display()
                    )));
                }
            }
            remove_file(&dir, &new)?;
            remove_file(&dir, &backup)?;
        }
    }
    for filename in ["plan", "ready", "committed", "draft", "mount"] {
        remove_file(&journal, filename)?;
    }
    unlinkat(root, JOURNAL, AtFlags::REMOVEDIR)?;
    Ok(())
}

fn open_journal(root: &File) -> io::Result<Option<OwnedFd>> {
    let Some(dir) = optional(openat(root, JOURNAL, DIR | OFlags::PATH, Mode::empty()))? else {
        return Ok(None);
    };
    let stat = fstat(&dir)?;
    if stat.st_uid != geteuid().as_raw() || stat.st_mode & 0o077 != 0 {
        return Err(io::Error::other(
            "installation journal belongs to a different user or is not private",
        ));
    }
    Ok(Some(dir))
}

fn optional<T>(result: rustix::io::Result<T>) -> rustix::io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(Errno::NOENT) => Ok(None),
        Err(e) => Err(e),
    }
}

fn destination_dir(root: &File, path: &Path, create: bool) -> rustix::io::Result<OwnedFd> {
    open_subdirectory(root, path.parent().unwrap(), create)
}

fn staging_names(id: u64, index: usize) -> (OsString, OsString) {
    let stem = format!(".easypp-install-{id}-{index}");
    (
        format!("{stem}.new").into(),
        format!("{stem}.backup").into(),
    )
}

fn check_staging_names(root: &File, id: u64, records: &[&Record]) -> io::Result<()> {
    for (index, record) in records.iter().enumerate() {
        let path = record.path()?;
        let Some(dir) = optional(destination_dir(root, path, false))? else {
            continue;
        };
        let (new, backup) = staging_names(id, index);
        if file_stat(&dir, &new)?.is_some() || file_stat(&dir, &backup)?.is_some() {
            return Err(io::Error::other(format!(
                "temporary installation files already exist beside {}",
                path.display()
            )));
        }
    }
    Ok(())
}
fn file_stat(dir: &impl AsFd, name: &OsStr) -> rustix::io::Result<Option<Stat>> {
    optional(statat(dir, name, AtFlags::SYMLINK_NOFOLLOW))
}

fn remove_file(dir: &impl AsFd, name: impl rustix::path::Arg) -> io::Result<()> {
    optional(unlinkat(dir, name, AtFlags::empty()))?;
    Ok(())
}

fn save(dir: &OwnedFd, name: &str, value: &impl Serialize) -> io::Result<()> {
    serde_json::to_writer(create_new_at(dir, "draft", PRIVATE_FILE)?, value)?;
    renameat(dir, "draft", dir, name)?;
    Ok(())
}

fn load<T: DeserializeOwned>(dir: &impl AsFd, name: &str) -> io::Result<Option<T>> {
    let Some(fd) = optional(openat(dir, name, READ_FILE, Mode::empty()))? else {
        return Ok(None);
    };
    if FileType::from_raw_mode(fstat(&fd)?.st_mode) != FileType::RegularFile {
        return Err(io::Error::other(
            "installation journal entry is not a regular file",
        ));
    }
    Ok(Some(serde_json::from_reader(File::from(fd))?))
}

fn check_cancelled(cancelled: &impl Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "installation interrupted",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
