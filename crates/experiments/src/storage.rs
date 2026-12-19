//! Storage accounting and cleanup for project-local experiments.
use super::*;
use easypp_hpc::objects;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

// Submissions and workers can overlap. Collection must never race publication
// or remove a workspace between preparation and launching a running task.
pub(super) fn lease(history: &Path) -> io::Result<fs::File> {
    let lock = fs::File::from(generated::open_directory(history, false)?);
    lock.lock_shared()?;
    Ok(lock)
}

const MARKER: &str = "build/.easypp-experiment-cache";
const PENDING: &str = ".pending-";
const RESTORE: &str = ".restore-";
const RESTORE_MARKER: &str = ".easypp-restore";
const NONCE_LEN: usize = 8;
const DAY: std::time::Duration = std::time::Duration::from_secs(86400);

fn recent(path: &Path, age: std::time::Duration) -> bool {
    path.symlink_metadata()
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().unwrap_or_default() < age)
}

pub(super) fn mark_build(root: &Path, key: &str) -> io::Result<()> {
    let marker = root.join(MARKER);
    if !recent(&marker, DAY) {
        generated::ensure_directory(&root.join("build"))?;
        generated::publish(&marker, key, true)?;
    }
    Ok(())
}

fn stage(parent: &Path, prefix: &str) -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(prefix)
        .rand_bytes(NONCE_LEN)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
}

// Always hold the history lease until publication. If the worker is killed,
// collection can then recognize the partial tree before it pins any inputs.
pub(super) fn stage_build(cache: &Path, key: &str) -> io::Result<tempfile::TempDir> {
    let temp = stage(cache, &format!("{key}{PENDING}"))?;
    mark_build(temp.path(), key)?;
    Ok(temp)
}

// Keep incomplete copies in the private store, separate from submissions
// retired after archive --remove. Only the former are safe to collect.
pub(super) fn stage_restore(history: &Path) -> io::Result<tempfile::TempDir> {
    let temp = stage(&objects::open(history)?, RESTORE)?;
    let name = temp.path().file_name().unwrap().to_str().unwrap();
    generated::publish(&temp.path().join(RESTORE_MARKER), name, false)?;
    Ok(temp)
}

// Snapshots seal input directories. Never chmod regular files, which may
// still be linked into other submissions and the shared object store.
pub(super) fn unseal(dir: &Path) -> io::Result<()> {
    let handle = fs::File::from(generated::open_directory(dir, false)?);
    if handle.metadata()?.permissions().readonly() {
        handle.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    for item in fs::read_dir(dir)? {
        let item = item?;
        if item.file_type()?.is_dir() {
            unseal(&item.path())?;
        }
    }
    Ok(())
}

fn marked(path: &Path, name: &str) -> io::Result<bool> {
    Ok(path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() == name.len() as u64)
        && generated::read_text(path)? == name)
}

fn nonce(s: &str) -> bool {
    s.len() == NONCE_LEN && s.bytes().all(|c| c.is_ascii_alphanumeric())
}

pub(super) fn hex_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit())
}

pub(super) fn exclusive(path: &Path) -> io::Result<Option<fs::File>> {
    let file = fs::File::from(generated::open_directory(path, false)?);
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

pub(super) fn collect_if_due(history: &Path) {
    if !recent(&objects::directory(history).join(".collected"), DAY)
        && let Err(error) = remove_unused(history, false, true)
    {
        easypp_core::ui::warn(&format!("experiment cache cleanup skipped: {error}"));
    }
}

pub fn clean(dry_run: bool) -> Result<ExitCode, String> {
    remove_unused(&project()?.join(HISTORY), dry_run, false)
        .map_err(|e| format!("cannot clean experiment cache: {e}"))?;
    Ok(ExitCode::SUCCESS)
}

// These containers can be created by any collaborator. Account for each
// workspace and archive by its own owner, regardless of the parent owner.
fn shared_container(parent: &Path, name: &std::ffi::OsStr) -> bool {
    parent.ends_with(HISTORY) && matches!(name.to_str(), Some("builds" | "archives"))
}

fn visit_files(
    dir: &Path,
    owner: Option<u32>,
    visit: &mut impl FnMut(fs::Metadata),
) -> io::Result<()> {
    // A worker can publish a temporary file or compact task state between
    // readdir and stat. Count the entries still present on this scan.
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    for entry in entries {
        let entry = entry?;
        let meta = match entry.metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other?,
        };
        if owner.is_some() && meta.is_dir() && shared_container(dir, &entry.file_name()) {
            visit_files(&entry.path(), owner, visit)?;
        } else if owner.is_some_and(|uid| meta.uid() != uid) {
            continue;
        } else if meta.is_dir() {
            visit_files(&entry.path(), None, visit)?;
        } else if meta.is_file() {
            visit(meta);
        }
    }
    Ok(())
}

#[test]
fn interrupted_builds_release_their_links_only_after_workers_exit() {
    let dir = tempfile::tempdir().unwrap();
    let history = dir.path();
    let cache = history.join("builds");
    fs::create_dir(&cache).unwrap();
    let guard = lease(history).unwrap();
    let key = "a".repeat(64);
    let temp = stage_build(&cache, &key).unwrap().keep();
    let object = objects::open(history).unwrap().join(format!("{key}.400"));
    fs::write(&object, "input").unwrap();
    fs::hard_link(&object, temp.join("input")).unwrap();
    let unmarked = cache.join(format!("{key}.pending-12345678"));
    fs::create_dir(&unmarked).unwrap();
    let published = cache.join(&key);
    mark_build(&published, &key).unwrap();

    remove_unused(history, false, false).unwrap();
    assert!(temp.exists() && object.exists());
    drop(guard);
    remove_unused(history, true, false).unwrap();
    assert!(temp.exists() && object.exists());
    remove_unused(history, false, true).unwrap();
    assert!(!temp.exists() && !object.exists());
    assert!(published.exists() && unmarked.exists());
}

#[test]
fn cleanup_reclaims_only_abandoned_restore_copies() {
    let dir = tempfile::tempdir().unwrap();
    let history = dir.path();
    let guard = lease(history).unwrap();
    let stage = stage_restore(history).unwrap().keep();
    let source = stage.join("local-test/source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("input"), "large dataset").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o500)).unwrap();
    let unrelated = objects::directory(history).join(".restore-12345678");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join(RESTORE_MARKER), "mismatch").unwrap();
    std::os::unix::fs::symlink(&unrelated, stage.join("link")).unwrap();

    remove_unused(history, false, false).unwrap();
    assert!(source.exists());
    drop(guard);
    remove_unused(history, true, false).unwrap();
    assert!(source.metadata().unwrap().permissions().readonly());
    remove_unused(history, false, false).unwrap();
    assert!(!stage.exists());
    assert!(unrelated.join(RESTORE_MARKER).exists());
}

#[test]
fn storage_scan_tolerates_disappearing_task_files() {
    let dir = tempfile::tempdir().unwrap();
    let files = ["0.json", "1.json"].map(|name| dir.path().join(name));
    for path in &files {
        fs::write(path, "{}").unwrap();
    }
    let mut count = 0;
    visit_files(dir.path(), None, &mut |_| {
        count += 1;
        for path in &files {
            fs::remove_file(path).unwrap();
        }
    })
    .unwrap();
    assert_eq!(count, 1);
}

#[derive(Default, Serialize)]
struct Usage {
    schema_version: u32,
    files: u64,
    unique_files: u64,
    logical_bytes: u64,
    unique_bytes: u64,
    allocated_bytes: u64,
}

fn measure(history: &Path, uid: u32) -> io::Result<Usage> {
    let mut usage = Usage {
        schema_version: 1,
        ..Usage::default()
    };
    if generated::directory_exists(history)? {
        let _lease = lease(history)?;
        let mut linked = std::collections::HashSet::new();
        visit_files(history, Some(uid), &mut |meta| {
            usage.files += 1;
            usage.logical_bytes += meta.len();
            if meta.nlink() == 1 || linked.insert((meta.dev(), meta.ino())) {
                usage.unique_files += 1;
                usage.unique_bytes += meta.len();
                usage.allocated_bytes += meta.blocks() * 512;
            }
        })?;
    }
    Ok(usage)
}

#[test]
fn usage_only_counts_private_trees_owned_by_the_requesting_user() {
    let dir = tempfile::tempdir().unwrap();
    let history = dir.path().join(HISTORY);
    assert!(shared_container(&history, "archives".as_ref()));
    assert!(!shared_container(
        &history.join("local-example"),
        "archives".as_ref()
    ));
    fs::create_dir_all(history.join("archives")).unwrap();
    fs::write(history.join("archives/job.tar.zst"), "archive").unwrap();
    for tree in ["builds/cache", "local-example", "objects-123"] {
        let path = history.join(tree);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("input"), "data").unwrap();
    }
    assert_eq!(measure(&history, user_id()).unwrap().files, 4);
    assert_eq!(measure(&history, user_id() ^ 1).unwrap().files, 0);
}

fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if value < 1024.0 {
            return format!("{value:.1} {unit}");
        }
        value /= 1024.0;
    }
    format!("{value:.1} PiB")
}

pub fn usage(json: bool) -> Result<ExitCode, String> {
    let usage = measure(&project()?.join(HISTORY), user_id())
        .map_err(|e| format!("cannot measure experiment storage: {e}"))?;
    if json {
        println!("{}", json!(usage));
    } else {
        println!("Experiment storage in {HISTORY}/");
        println!("  Allocated       {}", size(usage.allocated_bytes));
        println!(
            "  Unique data     {} in {} files",
            size(usage.unique_bytes),
            usage.unique_files
        );
        println!(
            "  Logical size    {} across {} paths",
            size(usage.logical_bytes),
            usage.files
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn remove_unused(history: &Path, dry_run: bool, automatic: bool) -> io::Result<()> {
    if !generated::directory_exists(history)? {
        return Ok(());
    }
    let Some(_guard) = exclusive(history)? else {
        if !automatic {
            println!("Experiment history is busy. No files removed.");
        }
        return Ok(());
    };
    let cache = history.join("builds");
    let mut builds = 0;
    let mut unused = 0;
    let mut restores = 0;
    let mut pending = std::collections::HashMap::<_, u64>::new();
    if generated::directory_exists(&cache)? {
        for entry in fs::read_dir(cache)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let (key, staging) = match name.split_once(PENDING) {
                Some((key, suffix)) if nonce(suffix) => (key, true),
                _ => (name, false),
            };
            if !hex_key(key) {
                continue;
            }
            let root = entry.path();
            let marker = root.join(MARKER);
            if !entry.file_type()?.is_dir()
                || entry.metadata()?.uid() != user_id()
                || !generated::directory_exists(&root.join("build"))?
                || !marked(&marker, key)?
                || (automatic && !staging && recent(&marker, 30 * DAY))
            {
                continue;
            }
            // An orphaned compiler may still hold the regular project lock.
            let Some(_writer) = exclusive(&root)? else {
                continue;
            };
            if dry_run {
                // Preview the link counts after all selected caches are gone.
                visit_files(&root, None, &mut |meta| {
                    if meta.nlink() > 1 {
                        *pending.entry((meta.dev(), meta.ino())).or_default() += 1;
                    }
                })?;
            } else {
                fs::remove_dir_all(&root)?;
            }
            builds += 1;
        }
    }
    if generated::directory_exists(&objects::directory(history))? {
        for entry in fs::read_dir(objects::open(history)?)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.strip_prefix(RESTORE).is_some_and(nonce) {
                let root = entry.path();
                if entry.file_type()?.is_dir()
                    && entry.metadata()?.uid() == user_id()
                    && marked(&root.join(RESTORE_MARKER), name)?
                {
                    if !dry_run {
                        unseal(&root)?;
                        fs::remove_dir_all(&root)?;
                    }
                    restores += 1;
                }
                continue;
            }
            let Some((hash, "400" | "500")) = name.split_once('.') else {
                continue;
            };
            let meta = entry.metadata()?;
            let links = pending
                .get(&(meta.dev(), meta.ino()))
                .copied()
                .unwrap_or_default();
            if !hex_key(hash) || !meta.is_file() || meta.nlink() != 1 + links {
                continue;
            }
            if !dry_run {
                fs::remove_file(entry.path())?;
            }
            unused += 1;
        }
    }
    if !dry_run {
        generated::publish(&objects::open(history)?.join(".collected"), "", true)?;
    }
    let verb = if dry_run { "Would remove" } else { "Removed" };
    if restores > 0 {
        eprintln!(
            "{verb} {restores} interrupted restore{}",
            if restores == 1 { "" } else { "s" }
        );
    }
    if !automatic || builds + unused > 0 {
        eprintln!(
            "{verb} {builds} build cache{} and {unused} unreferenced file{}",
            if builds == 1 { "" } else { "s" },
            if unused == 1 { "" } else { "s" }
        );
    }
    Ok(())
}
