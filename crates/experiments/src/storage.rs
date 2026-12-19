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

// Always hold the history lease until publication. If the worker is killed,
// collection can then recognize the partial tree before it pins any inputs.
pub(super) fn stage_build(cache: &Path, key: &str) -> io::Result<tempfile::TempDir> {
    let temp = tempfile::Builder::new()
        .prefix(&format!("{key}{PENDING}"))
        .rand_bytes(NONCE_LEN)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(cache)?;
    mark_build(temp.path(), key)?;
    Ok(temp)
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
        // The builds container may have been created by any collaborator.
        // Check ownership at its children and the top level of the history.
        if owner.is_some()
            && meta.is_dir()
            && dir.ends_with(HISTORY)
            && entry.file_name() == "builds"
        {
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
    for tree in ["builds/cache", "local-example", "objects-123"] {
        let path = history.join(tree);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("input"), "data").unwrap();
    }
    assert_eq!(measure(&history, user_id()).unwrap().files, 3);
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
    let mut pending = std::collections::HashMap::<_, u64>::new();
    if generated::directory_exists(&cache)? {
        for entry in fs::read_dir(cache)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let (key, staging) = match name.split_once(PENDING) {
                Some((key, suffix))
                    if suffix.len() == NONCE_LEN
                        && suffix.bytes().all(|c| c.is_ascii_alphanumeric()) =>
                {
                    (key, true)
                }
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
                || !marker
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.len() == 64)
                || fs::read_to_string(&marker)? != key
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
            let Some((hash, "400" | "500")) = name.to_str().and_then(|s| s.split_once('.')) else {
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
    if !automatic || builds + unused > 0 {
        let verb = if dry_run { "Would remove" } else { "Removed" };
        eprintln!(
            "{verb} {builds} build cache{} and {unused} unreferenced file{}",
            if builds == 1 { "" } else { "s" },
            if unused == 1 { "" } else { "s" }
        );
    }
    Ok(())
}
