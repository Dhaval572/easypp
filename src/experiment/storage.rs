//! Private per-user files within a project's experiment history.
use super::*;
use sha2::{Digest, Sha256};
use std::io::Seek;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};

pub(super) fn objects(history: &Path) -> PathBuf {
    history.join(format!("objects-{}", rustix::process::geteuid().as_raw()))
}

pub(super) fn store(history: &Path) -> io::Result<PathBuf> {
    let path = objects(history);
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
pub(super) fn freeze_file(store: &Path, from: &Path, to: &Path) -> io::Result<(String, bool)> {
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
        if crate::report::digest(temp.path())? != hash {
            return Err(io::Error::other(format!(
                "{} changed during submission",
                from.display()
            )));
        }
        // Only publish complete objects. Racing submissions use the winner.
        match fs::hard_link(temp.path(), &object) {
            Ok(()) => {
                fs::hard_link(&object, to)?;
                return Ok((hash, executable));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
    }
    let meta = object.symlink_metadata()?;
    if !meta.is_file() || meta.mode() & 0o7777 != mode || crate::report::digest(&object)? != hash {
        return Err(io::Error::other(format!(
            "invalid experiment object {}",
            object.display()
        )));
    }
    fs::hard_link(&object, to)?;
    Ok((hash, executable))
}

// Submissions and workers can overlap. Collection must never race publication
// or remove a workspace between preparation and launching a running task.
pub(super) fn lease(history: &Path) -> io::Result<fs::File> {
    let lock = fs::File::from(generated::open_directory(history, false)?);
    lock.lock_shared()?;
    Ok(lock)
}

const MARKER: &str = "build/.easypp-experiment-cache";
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

fn hex_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit())
}

fn exclusive(path: &Path) -> io::Result<Option<fs::File>> {
    let file = fs::File::from(generated::open_directory(path, false)?);
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

pub(super) fn collect_if_due(history: &Path) {
    if !recent(&objects(history).join(".collected"), DAY)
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

fn visit_files(dir: &Path, visit: &mut impl FnMut(fs::Metadata)) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        if meta.is_dir() {
            visit_files(&entry.path(), visit)?;
        } else if meta.is_file() {
            visit(meta);
        }
    }
    Ok(())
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

fn measure(history: &Path) -> io::Result<Usage> {
    let mut usage = Usage {
        schema_version: 1,
        ..Usage::default()
    };
    if generated::directory_exists(history)? {
        let _lease = lease(history)?;
        let mut linked = std::collections::HashSet::new();
        visit_files(history, &mut |meta| {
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
    let usage = measure(&project()?.join(HISTORY))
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
            let key = entry.file_name();
            let Some(key) = key.to_str().filter(|s| hex_key(s)) else {
                continue;
            };
            let root = entry.path();
            let marker = root.join(MARKER);
            if !entry.file_type()?.is_dir()
                || entry.metadata()?.uid() != rustix::process::geteuid().as_raw()
                || !generated::directory_exists(&root.join("build"))?
                || !marker
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.len() == 64)
                || fs::read_to_string(&marker)? != key
                || (automatic && recent(&marker, 30 * DAY))
            {
                continue;
            }
            // An orphaned compiler may still hold the regular project lock.
            let Some(_writer) = exclusive(&root)? else {
                continue;
            };
            if dry_run {
                // Preview the link counts after all selected caches are gone.
                visit_files(&root, &mut |meta| {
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
    if generated::directory_exists(&objects(history))? {
        for entry in fs::read_dir(store(history)?)? {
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
        generated::publish(&store(history)?.join(".collected"), "", true)?;
    }
    if !automatic || builds + unused > 0 {
        let verb = if dry_run { "Would remove" } else { "Removed" };
        eprintln!(
            "{verb} {builds} build cache{} and {unused} unreferenced input{}",
            if builds == 1 { "" } else { "s" },
            if unused == 1 { "" } else { "s" }
        );
    }
    Ok(())
}
