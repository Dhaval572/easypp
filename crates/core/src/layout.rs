//! Project directories, root discovery, and the shared project lock.

use crate::ui;
use std::collections::HashSet;
use std::fs::{self, File, Metadata, TryLockError};
use std::hash::{Hash, Hasher};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const BUILD_DIR: &str = "build";
pub const LIBS_DIR: &str = "src/libs";
pub const BIN_DIR: &str = "src/bin";
pub const TESTS_DIR: &str = "src/tests";
pub const THIRDPARTY_DIR: &str = "src/thirdparty";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutableSelection {
    pub binaries: bool,
    pub tests: bool,
    pub name: Option<String>,
}

impl ExecutableSelection {
    pub const ALL: Self = Self {
        binaries: true,
        tests: true,
        name: None,
    };

    pub fn directories(&self) -> impl Iterator<Item = &'static str> {
        [(self.binaries, BIN_DIR), (self.tests, TESTS_DIR)]
            .into_iter()
            .filter_map(|(selected, dir)| selected.then_some(dir))
    }
}

/// Keep generated state consistent across commands. The root directory lock
/// survives `easypp clean` and covers the compilation database shared by profiles.
pub fn lock(root: &Path) -> Result<File, String> {
    let error = |e| format!("cannot lock project {}: {e}", root.display());
    #[cfg(unix)]
    let file = File::open(root).map_err(error)?;
    #[cfg(windows)]
    let file = crate::generated::open_lockfile(&root.join(".easypp.lock")).map_err(error)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            ui::status("Waiting", "for another easypp operation in this project");
            file.lock().map_err(error)?;
        }
        Err(TryLockError::Error(e)) => return Err(error(e)),
    }
    Ok(file)
}

/// Walks up from `start` to the first folder that looks like a project.
pub fn find_root(start: &Path) -> Result<PathBuf, String> {
    for dir in start.ancestors() {
        let src = dir.join("src");
        if ["libs", "bin", "tests", "kernel-module", "firmware"]
            .iter()
            .any(|d| src.join(d).is_dir())
        {
            return Ok(dir.to_path_buf());
        }
    }
    Err("no project found here or in any parent folder (expected src/bin, src/libs, src/tests, src/kernel-module or src/firmware).\n       \
         Create one with `easypp new <name>`."
        .into())
}

/// Direct children of `dir`, sorted, skipping hidden entries. Empty if `dir` is missing.
pub fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    entries(dir, false)
}

fn entries(dir: &Path, include_hidden: bool) -> Vec<PathBuf> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .filter(|e| include_hidden || !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .collect();
    entries.sort();
    entries
}

/// Visible files under `dir`, recursively, sorted.
pub fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk_files(dir, false, &mut |path, _| out.push(path));
    out
}

/// Visit files under `dir`, including hidden entries, in sorted order.
pub fn walk_all(dir: &Path, mut visit: impl FnMut(PathBuf, Metadata)) {
    walk_files(dir, true, &mut visit);
}

/// Include directory additions and removals in a search-path fingerprint.
pub fn hash_directory_tree(root: &Path, key: &mut impl Hasher) {
    let mut pending = vec![root.to_path_buf()];
    let mut seen = HashSet::new();
    while let Some(path) = pending.pop() {
        let Ok(resolved) = path.canonicalize() else {
            continue;
        };
        resolved.hash(key);
        if !seen.insert(resolved) {
            continue;
        }
        crate::process::file_stamp(Some(&path)).hash(key);
        let mut subdirs: Vec<_> = fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                entry
                    .file_type()
                    .is_ok_and(|kind| kind.is_dir() || (kind.is_symlink() && entry.path().is_dir()))
            })
            .map(|entry| entry.path())
            .collect();
        subdirs.sort_unstable();
        pending.extend(subdirs);
    }
}

fn walk_files(dir: &Path, include_hidden: bool, visit: &mut impl FnMut(PathBuf, Metadata)) {
    if let Ok(metadata) = fs::metadata(dir)
        && metadata.is_dir()
    {
        collect_files(dir, &metadata, include_hidden, &mut Vec::new(), visit);
    }
}

#[cfg(unix)]
type DirectoryIdentity = (u64, u64);
#[cfg(windows)]
type DirectoryIdentity = PathBuf;

#[cfg(unix)]
fn directory_identity(_: &Path, metadata: &Metadata) -> Option<DirectoryIdentity> {
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn directory_identity(path: &Path, _: &Metadata) -> Option<DirectoryIdentity> {
    fs::canonicalize(path).ok()
}

fn collect_files(
    dir: &Path,
    metadata: &Metadata,
    include_hidden: bool,
    ancestors: &mut Vec<DirectoryIdentity>,
    visit: &mut impl FnMut(PathBuf, Metadata),
) {
    // Detect a cycle on this branch while allowing two aliases to the same
    // directory to keep their distinct paths.
    let Some(identity) = directory_identity(dir, metadata) else {
        return;
    };
    if ancestors.contains(&identity) {
        return;
    }
    ancestors.push(identity);
    for entry in entries(dir, include_hidden) {
        if let Ok(metadata) = fs::metadata(&entry) {
            if metadata.is_dir() {
                collect_files(&entry, &metadata, include_hidden, ancestors, visit);
            } else if metadata.is_file() {
                visit(entry, metadata);
            }
        }
    }
    ancestors.pop();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn skips_directory_cycles_and_keeps_noncyclic_aliases() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("project");
        let sources = root.join("sources");
        let external = fixture.path().join("external");
        fs::create_dir_all(&sources).unwrap();
        fs::create_dir(&external).unwrap();
        fs::write(sources.join("test.cpp"), "").unwrap();
        fs::write(external.join("test.hpp"), "").unwrap();
        symlink(&root, sources.join("parent")).unwrap();
        symlink(&external, root.join("alias")).unwrap();

        assert_eq!(
            walk(&root),
            [root.join("alias/test.hpp"), sources.join("test.cpp")]
        );
    }
}
