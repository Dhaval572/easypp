//! Project directories, root discovery, and the shared project lock.

use crate::ui;
use std::collections::HashSet;
use std::fs::{self, File, Metadata, TryLockError};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use walkdir::{DirEntry, WalkDir};

pub const BUILD_DIR: &str = "build";
pub const FIRMWARE_DIR: &str = "src/firmware";
pub const KERNEL_DIR: &str = "src/kernel-module";
pub const LIBS_DIR: &str = "src/libs";
pub const BIN_DIR: &str = "src/bin";
pub const TESTS_DIR: &str = "src/tests";
pub const THIRDPARTY_DIR: &str = "src/thirdparty";

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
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

    fn choices(&self) -> [(bool, &'static str); 2] {
        [(self.binaries, BIN_DIR), (self.tests, TESTS_DIR)]
    }

    /// Libraries are always in scope. For executables, match the top-level
    /// source file or directory even when given a source deep inside it.
    pub fn includes(&self, root: &Path, source: &Path) -> bool {
        for (enabled, dir) in self.choices() {
            let Ok(path) = source.strip_prefix(dir) else {
                continue;
            };
            if !enabled {
                return false;
            }
            if let Some(name) = &self.name
                && let Some(entry) = path.iter().next()
            {
                return crate::source::executable_name(&root.join(dir).join(entry))
                    .is_none_or(|found| found == *name);
            }
        }
        true
    }

    pub fn directories(&self) -> impl Iterator<Item = &'static str> {
        self.choices()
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
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .filter(|e| !e.file_name().as_encoded_bytes().starts_with(b"."))
        .map(|e| e.path())
        .collect();
    entries.sort();
    entries
}

// Follow source aliases, skipping cycles only on the current ancestry chain.
fn files(dir: &Path, hidden: bool) -> impl Iterator<Item = DirEntry> + use<> {
    WalkDir::new(dir)
        .min_depth(1)
        .follow_links(true)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(move |e| hidden || !e.file_name().as_encoded_bytes().starts_with(b"."))
        .flatten()
        .filter(|e| e.file_type().is_file())
}

/// Visible files under `dir`, recursively, sorted.
pub fn walk(dir: &Path) -> Vec<PathBuf> {
    files(dir, false).map(DirEntry::into_path).collect()
}

/// Visit files under `dir`, including hidden entries, in sorted order.
pub fn walk_all(dir: &Path, mut visit: impl FnMut(PathBuf, Metadata)) {
    for entry in files(dir, true) {
        if let Ok(metadata) = entry.metadata() {
            visit(entry.into_path(), metadata);
        }
    }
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
        fs::write(sources.join(".hidden"), "").unwrap();
        symlink(&root, sources.join("parent")).unwrap();
        symlink(&external, root.join("alias")).unwrap();

        let mut watched = Vec::new();
        walk_all(&root, |file, _| watched.push(file));
        assert_eq!(
            watched,
            [
                root.join("alias/test.hpp"),
                sources.join(".hidden"),
                sources.join("test.cpp")
            ]
        );
        assert_eq!(
            walk(&root),
            [root.join("alias/test.hpp"), sources.join("test.cpp")]
        );
    }
}
